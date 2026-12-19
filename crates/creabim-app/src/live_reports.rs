//! Compact read-only reports. Never serialize full elements or their meshes.
use creabim_core::{levels, library, Element, ElementId, ElementKind, Model};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) fn handles(command: &str) -> bool {
    matches!(
        command,
        "get_summary" | "get_properties" | "get_relationships" | "aggregate"
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Properties {
    element_ids: Vec<ElementId>,
    fields: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Relationships {
    element_id: ElementId,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Aggregate {
    kind: Option<String>,
    level_id: Option<ElementId>,
    type_id: Option<ElementId>,
    group_by: Option<String>,
    field: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}

const GROUPS: &[&str] = &["kind", "level_id", "type_id", "material_id"];
const METRICS: &[&str] = &[
    "length_m",
    "width_m",
    "height_m",
    "depth_m",
    "thickness_m",
    "elevation_m",
];

fn level(model: &Model, e: &Element) -> Option<ElementId> {
    match &e.kind {
        ElementKind::Opening(o) => levels::level_of(&model.get(o.host)?.kind),
        ElementKind::Shaft(s) => Some(s.level),
        kind => levels::level_of(kind),
    }
}

// Group by the native ID or static kind, without allocating a string per element.
#[derive(Serialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(untagged)]
enum Group {
    Kind(&'static str),
    Id(ElementId),
}

fn key(model: &Model, e: &Element, field: &str) -> Option<Group> {
    match field {
        "kind" => return Some(Group::Kind(e.kind.name())),
        "level_id" => level(model, e),
        "type_id" => e.of_type.as_ref().map(|t| t.id),
        "material_id" => library::material_slot(e).flatten(),
        _ => None,
    }
    .map(Group::Id)
}

fn metric(model: &Model, e: &Element, field: &str) -> Option<f64> {
    use ElementKind::*;
    Some(match (field, &e.kind) {
        ("length_m", Wall(w)) => w.length(),
        ("length_m", Beam(b)) => b.length(),
        ("height_m", Wall(w)) => w.height,
        ("height_m", Level(l)) => l.height,
        ("height_m", Opening(o)) => o.height,
        ("height_m", Ceiling(c)) => c.height,
        ("height_m", Column(c)) if c.height.is_some() || c.constrained_top(model).is_some() => {
            c.height_in(model)
        }
        ("height_m", Stair(s)) => s.height?,
        ("height_m", Room(r)) => r.height?,
        ("height_m", Railing(r)) => r.height,
        ("width_m", Opening(o)) => o.width,
        ("width_m", Beam(b)) => b.width,
        ("width_m", Stair(s)) => s.width,
        ("depth_m", Beam(b)) => b.depth,
        ("thickness_m", Wall(w)) => w.thickness,
        ("thickness_m", Slab(s)) => s.thickness,
        ("thickness_m", Roof(r)) => r.thickness,
        ("thickness_m", Ceiling(c)) => c.thickness,
        ("elevation_m", Level(l)) => l.elevation,
        _ => return None,
    })
}

fn page(offset: Option<usize>, limit: Option<usize>) -> Result<(usize, usize), String> {
    let limit = limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err("limit must be between 1 and 200".into());
    }
    Ok((offset.unwrap_or(0), limit))
}

fn properties(model: &Model, a: Properties) -> Result<Value, String> {
    if !(1..=200).contains(&a.element_ids.len()) || !(1..=13).contains(&a.fields.len()) {
        return Err("Provide 1 to 200 element IDs and 1 to 13 fields".into());
    }
    let mut elements = Vec::with_capacity(a.element_ids.len());
    // Names and marks are user text. Budget for the envelope and separators too.
    let mut remaining: usize = 1024 * 1024 - 512;
    let mut bytes = Vec::new();
    for id in a.element_ids {
        let e = model.get(id).ok_or("Element not found")?;
        let mut row = json!({"id":id});
        for field in &a.fields {
            row[field] = match field.as_str() {
                "name" => json!(e.name),
                "mark" => json!(e.mark),
                "ifc_class" => json!(e.ifc_class()),
                k if GROUPS.contains(&k) => json!(key(model, e, k)),
                k if METRICS.contains(&k) => json!(metric(model, e, k)),
                _ => return Err("Unknown property".into()),
            };
        }
        bytes.clear();
        serde_json::to_writer(&mut bytes, &row).map_err(|e| e.to_string())?;
        remaining = remaining
            .checked_sub(bytes.len() + 1)
            .ok_or("Response too large. Request fewer IDs or fields.")?;
        elements.push(row);
    }
    let mut result = json!({});
    result["elements"] = Value::Array(elements);
    Ok(result)
}

#[derive(Default)]
struct Totals {
    count: usize,
    value_count: usize,
    sum: f64,
}

fn aggregate(model: &Model, a: Aggregate) -> Result<Value, String> {
    let (offset, limit) = page(a.offset, a.limit)?;
    if a.group_by.as_deref().is_some_and(|k| !GROUPS.contains(&k))
        || a.field.as_deref().is_some_and(|k| !METRICS.contains(&k))
    {
        return Err("Invalid group_by or numeric field".into());
    }
    let mut groups = BTreeMap::<_, Totals>::new();
    if a.group_by.is_none() {
        groups.entry(None).or_default();
    }
    let mut matched_count = 0usize;
    for e in model.iter() {
        if a.kind
            .as_ref()
            .is_some_and(|k| !e.kind.name().eq_ignore_ascii_case(k))
            || a.level_id.is_some_and(|id| level(model, e) != Some(id))
            || a.type_id
                .is_some_and(|id| e.of_type.as_ref().map(|t| t.id) != Some(id))
        {
            continue;
        }
        matched_count += 1;
        let k = a.group_by.as_deref().and_then(|k| key(model, e, k));
        let totals = groups.entry(k).or_default();
        totals.count += 1;
        if let Some(value) = a.field.as_deref().and_then(|k| metric(model, e, k)) {
            totals.sum += value;
            if !totals.sum.is_finite() {
                return Err("Non-finite total".into());
            }
            totals.value_count += 1;
        }
    }
    let group_count = groups.len();
    let rows: Vec<_> = groups
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|(key, t)| {
            let mut row = json!({"key":key, "count":t.count});
            if a.field.is_some() {
                let sum = (t.value_count > 0).then_some(t.sum);
                row["value_count"] = json!(t.value_count);
                row["sum"] = json!(sum);
                row["avg"] = json!(sum.map(|s| s / t.value_count as f64));
            }
            row
        })
        .collect();
    Ok(json!({"matched_count":matched_count, "group_count":group_count, "groups":rows}))
}

pub(super) fn execute(model: &Model, command: &str, args: Value) -> Result<Value, String> {
    match command {
        "get_summary" if args == json!({}) => {
            let mut counts = BTreeMap::new();
            for e in model.iter() {
                *counts.entry(e.kind.name()).or_insert(0usize) += 1;
            }
            Ok(json!({"element_count":model.len(),"by_kind":counts}))
        }
        "get_properties" => properties(
            model,
            serde_json::from_value(args).map_err(|e| e.to_string())?,
        ),
        "aggregate" => aggregate(
            model,
            serde_json::from_value(args).map_err(|e| e.to_string())?,
        ),
        "get_relationships" => {
            let a: Relationships = serde_json::from_value(args).map_err(|e| e.to_string())?;
            let (offset, limit) = page(a.offset, a.limit)?;
            let e = model.get(a.element_id).ok_or("Element not found")?;
            let mut references = e.references();
            references.sort_unstable();
            references.dedup();
            let dependents = model.dependents(e.id);
            let start = offset.min(dependents.len());
            let end = (start + limit).min(dependents.len());
            Ok(json!({"element_id":e.id,"references":references,
                "dependent_count":dependents.len(),"dependents":&dependents[start..end]}))
        }
        _ => Err("Invalid report or arguments".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use creabim_core::{sample::sample_house, Transaction};

    #[test]
    fn projections_follow_opening_hosts_and_relationships_page_direct_dependents() {
        let model = sample_house();
        let id = |name| model.iter().find(|e| e.name == name).unwrap().id;
        let (door, wall, ground) = (id("Front Door"), id("GF Wall 1"), id("Ground Floor"));
        let projected = execute(
            &model,
            "get_properties",
            json!({
                "element_ids":[door,wall], "fields":["kind","level_id","width_m"]
            }),
        )
        .unwrap();
        assert_eq!(
            projected["elements"],
            json!([
                {"id":door,"kind":"Opening","level_id":ground,"width_m":1.0},
                {"id":wall,"kind":"Wall","level_id":ground,"width_m":null}
            ])
        );
        let links = execute(&model, "get_relationships", json!({"element_id":door})).unwrap();
        assert_eq!(links["references"], json!([wall]));
        let page = execute(
            &model,
            "get_relationships",
            json!({"element_id":wall,"offset":1,"limit":1}),
        )
        .unwrap();
        assert_eq!(page["dependent_count"], model.dependents(wall).len());
        assert_eq!(page["dependents"], json!([model.dependents(wall)[1]]));
    }

    #[test]
    fn wall_height_uses_the_last_valid_height_when_the_top_is_too_low() {
        let model = sample_house();
        let mut wall = model
            .iter()
            .find(|e| e.name == "GF Wall 1")
            .unwrap()
            .clone();
        let ElementKind::Wall(w) = &mut wall.kind else {
            unreachable!()
        };
        w.top = creabim_core::WallTop::UpToLevel {
            level: w.level,
            offset: -1.0,
        };
        let expected = w.height;
        assert_eq!(metric(&model, &wall, "height_m"), Some(expected));
    }

    #[test]
    fn summary_and_groups_count_all_matches_but_only_average_numeric_values() {
        let model = sample_house();
        let summary = execute(&model, "get_summary", json!({})).unwrap();
        assert_eq!(summary["element_count"], model.len());
        assert_eq!(summary["by_kind"]["Wall"], 9);
        let upper = model
            .levels()
            .find(|(_, l)| l.elevation == 3.0)
            .unwrap()
            .0
            .id;
        let report = execute(
            &model,
            "aggregate",
            json!({
                "kind":"wall","level_id":upper,"field":"length_m","group_by":"level_id"
            }),
        )
        .unwrap();
        assert_eq!(
            report["groups"],
            json!([
                {"key":upper,"count":4,"value_count":4,"sum":32.0,"avg":8.0}
            ])
        );
        let all = execute(&model, "aggregate", json!({"field":"elevation_m"})).unwrap();
        assert_eq!(all["matched_count"], model.len());
        assert_eq!(all["groups"][0]["value_count"], 2);
        assert_eq!(all["groups"][0]["avg"], 1.5);
        let empty = execute(
            &model,
            "aggregate",
            json!({"kind":"wall","field":"elevation_m"}),
        )
        .unwrap();
        assert_eq!(empty["groups"][0]["value_count"], 0);
        assert!(empty["groups"][0]["sum"].is_null() && empty["groups"][0]["avg"].is_null());
    }

    #[test]
    fn reports_reject_unknown_fields_and_oversized_requests() {
        let model = sample_house();
        let id = model.iter().next().unwrap().id;
        let read = |ids: Vec<_>, field: &str| {
            execute(
                &model,
                "get_properties",
                json!({"element_ids":ids,"fields":[field]}),
            )
        };
        assert!(read(vec![id; 200], "name").is_ok());
        assert!(read(vec![id; 201], "name").is_err());
        assert!(read(vec![id], "not_a_field").is_err());
        assert!(read(vec![ElementId::NIL], "name").is_err());
        for bad in [
            json!({"field":"name"}),
            json!({"group_by":"width_m"}),
            json!({"limit":0}),
            json!({"limit":201}),
        ] {
            assert!(execute(&model, "aggregate", bad).is_err());
        }
    }

    #[test]
    fn reports_reject_overflow_and_oversized_text() {
        use creabim_core::{Document, Level};
        let mut doc = Document::new();
        let level = ElementKind::Level(Level {
            elevation: 0.0,
            height: f64::MAX,
        });
        let long = Element::new("X".repeat(6000), level.clone());
        let id = long.id;
        doc.commit(
            Transaction::new("Levels")
                .insert(long)
                .insert(Element::new("B", level)),
        )
        .unwrap();
        assert!(execute(doc.model(), "aggregate", json!({"field":"height_m"})).is_err());
        let args = json!({"element_ids":vec![id;200],"fields":["name"]});
        assert!(execute(doc.model(), "get_properties", args).is_err());
    }

    #[test]
    fn only_summary_can_start_a_new_document_read() {
        let mut app = crate::app::test_app();
        let info = app
            .live_command("get_summary", json!({}), None, None)
            .unwrap();
        let doc = info["document_id"].as_str();
        let rev = info["revision"].as_u64();
        assert!(app.live_command("aggregate", json!({}), doc, rev).is_ok());
        assert!(app
            .live_command("aggregate", json!({}), Some("wrong"), rev)
            .is_err());
        assert!(app
            .live_command("aggregate", json!({}), doc, Some(u64::MAX))
            .is_err());
        assert!(!app.doc.can_undo());
    }
}
