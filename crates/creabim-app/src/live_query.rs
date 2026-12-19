//! Read the focused pane and query the open model without changing the editing context.
use super::{live_edit::element_page, CreaBimApp, PhaseOf, PlanPlacement, Shows};
use crate::browser::ViewGroup;
use creabim_core::{
    assembly, levels, library, objects, phases, transform, Element, ElementId, ElementKind, Model,
};
use glam::DVec3;
use serde::Deserialize;
use serde_json::{json, Value};

// Count encoded bytes without allocating a response-sized scratch buffer.
struct Remaining(usize);

impl std::io::Write for Remaining {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(std::io::ErrorKind::WriteZero)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn handles(command: &str) -> bool {
    matches!(
        command,
        "get_context" | "get_selection" | "query_elements" | "get_elements"
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    element_ids: Vec<ElementId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    offset: Option<usize>,
    limit: Option<usize>,
    kind: Option<String>,
    search: Option<String>,
    level_id: Option<ElementId>,
    type_id: Option<ElementId>,
    material_id: Option<ElementId>,
    bounds: Option<[DVec3; 2]>,
    near: Option<DVec3>,
    radius: Option<f64>,
}

fn level_of(model: &Model, e: &Element) -> Option<ElementId> {
    match &e.kind {
        ElementKind::Opening(o) => levels::level_of(&model.get(o.host)?.kind),
        ElementKind::Shaft(s) => Some(s.level),
        kind => levels::level_of(kind),
    }
}

impl Query {
    fn matches(&self, model: &Model, e: &Element) -> bool {
        if self
            .kind
            .as_ref()
            .is_some_and(|k| !e.kind.name().eq_ignore_ascii_case(k))
            || self
                .search
                .as_ref()
                .is_some_and(|s| !e.name.to_lowercase().contains(s))
            || self
                .level_id
                .is_some_and(|id| level_of(model, e) != Some(id))
            || self
                .type_id
                .is_some_and(|id| e.of_type.as_ref().map(|t| t.id) != Some(id))
        {
            return false;
        }
        if let Some(m) = self.material_id {
            // The model includes definitions as well as placed instances.
            let layers = |a: &assembly::Assembly| a.layers.iter().any(|l| l.material == Some(m));
            let parts = |t: &objects::ObjectType| t.parts.iter().any(|p| p.material == Some(m));
            let uses = match &e.kind {
                ElementKind::Assembly(a) => layers(a),
                ElementKind::ElementType(t) => match &t.params {
                    creabim_core::TypeParams::Object(o) => parts(o),
                    _ => {
                        t.material() == Some(m)
                            || t.assembly().and_then(|id| model.get(id)).is_some_and(
                                |e| matches!(&e.kind, ElementKind::Assembly(a) if layers(a)),
                            )
                    }
                },
                _ => {
                    library::material_slot(e) == Some(Some(m))
                        || assembly::assembly_of(model, e).is_some_and(|(_, a)| layers(a))
                        || objects::type_of(model, e).is_some_and(parts)
                }
            };
            if !uses {
                return false;
            }
        }
        if self.bounds.is_none() && self.near.is_none() {
            return true;
        }
        // Use the native transform point, independent of visible or cached scene geometry.
        let Some(p) = transform::pivot(model, e.id) else {
            return false;
        };
        self.bounds
            .is_none_or(|[lo, hi]| p.cmpge(lo).all() && p.cmple(hi).all())
            && self
                .near
                .zip(self.radius)
                .is_none_or(|(centre, radius)| p.distance(centre) <= radius)
    }
}

impl CreaBimApp {
    fn live_context(&self) -> Value {
        let model = self.doc.model();
        let pane = self.live_pane();
        let phases = phases::list(model);
        let (view, level, phase) = match pane {
            Some(Shows::Model) => (
                None,
                self.work_level().map(|(id, _)| id),
                self.phase_at(PhaseOf::Window3d),
            ),
            Some(Shows::View(id)) => {
                let view = model.get(id);
                let phase = self.view(id).and_then(|v| {
                    let area = (self.placement == PlanPlacement::Docked)
                        .then(|| self.area_phase(self.areas.focus))
                        .flatten();
                    phases::stands_at_id(phases, area.or(v.phase))
                });
                (view, view.and_then(|e| levels::level_of(&e.kind)), phase)
            }
            _ => (None, None, None),
        };
        json!({
            "project_path": self.path, "unsaved": self.unsaved(), "pane": pane,
            "active_view": view.map(|e| json!({"id": e.id, "name": e.name,
                "kind": self.view(e.id).map_or(e.kind.name(), |v| ViewGroup::of_view(v).key())})),
            "active_level": level.and_then(|id| model.get(id)).map(|e| json!({"id": e.id, "name": e.name})),
            "active_phase": phases.iter().find(|p| Some(p.id) == phase),
            "selection_count": self.selection.len(), "active_element_id": self.selection.active,
        })
    }

    pub(super) fn live_query(&self, command: &str, args: Value) -> Result<Value, String> {
        let model = self.doc.model();
        let mut result = match command {
            "get_context" => self.live_context(),
            "get_elements" => {
                let batch: Batch = serde_json::from_value(args).map_err(|e| e.to_string())?;
                if !(1..=200).contains(&batch.element_ids.len()) {
                    return Err("Provide 1 to 200 element IDs".into());
                }
                // Charge each element against the wire limit as we go. Leave room for
                // array separators, document ID, revision and the bridge envelope.
                let mut remaining = Remaining(1024 * 1024 - 512);
                let mut elements = Vec::with_capacity(batch.element_ids.len());
                for id in batch.element_ids {
                    let e = model
                        .get(id)
                        .ok_or_else(|| format!("Element {} not found", id.0))?;
                    let value = serde_json::to_value(e).map_err(|e| e.to_string())?;
                    serde_json::to_writer(&mut remaining, &value)
                        .map_err(|_| "Batch exceeds the live response limit. Request fewer IDs.")?;
                    elements.push(value);
                }
                let mut result = json!({});
                result["elements"] = Value::Array(elements);
                result
            }
            "query_elements" | "get_selection" => {
                let mut q: Query = serde_json::from_value(args).map_err(|e| e.to_string())?;
                if q.near.is_some() != q.radius.is_some() || q.radius.is_some_and(|r| r < 0.) {
                    return Err("Provide near and a non-negative radius together".into());
                }
                if q.bounds.is_some_and(|[lo, hi]| !lo.cmple(hi).all()) {
                    return Err("bounds must be ordered from minimum to maximum XYZ".into());
                }
                q.search = q.search.map(|s| s.to_lowercase());
                let (offset, limit) = (q.offset.unwrap_or(0), q.limit.unwrap_or(50));
                let keep = |e: &&Element| q.matches(model, e);
                if command == "get_selection" {
                    let selected = self
                        .selection
                        .others
                        .iter()
                        .copied()
                        .chain(self.selection.active)
                        .filter_map(|id| model.get(id));
                    let mut page = element_page(&self.doc, selected.filter(keep), offset, limit)?;
                    page.insert("active_element_id".into(), json!(self.selection.active));
                    Value::Object(page)
                } else {
                    Value::Object(element_page(
                        &self.doc,
                        model.iter().filter(keep),
                        offset,
                        limit,
                    )?)
                }
            }
            _ => return Err("Unknown live query".into()),
        };
        result["document_id"] = json!(self.live_document_id);
        result["revision"] = json!(model.revision());
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::test_app, areas::Node};

    #[test]
    fn context_follows_focus_without_changing_the_selection_or_phase() {
        let mut app = test_app();
        app.doc
            .commit(phases::start(app.doc.model(), true).unwrap())
            .unwrap();
        let plan = app.active_view.unwrap();
        app.set_phase(PhaseOf::View(plan), 2);
        app.placement = PlanPlacement::Docked;
        app.areas.root = Node::split(
            true,
            0.5,
            Node::Area(Shows::View(plan)),
            Node::Area(Shows::View(plan)),
        );
        app.areas.phases = vec![(Shows::View(plan), 0, 3)];
        let ids: Vec<_> = app.doc.model().iter().take(2).map(|e| e.id).collect();
        app.selection.only(ids[0]);
        app.selection.toggle(ids[1]);
        let before = (
            app.doc.model().revision(),
            app.doc.undo_steps().len(),
            app.unsaved(),
        );
        for (focus, phase) in [(0, 3), (1, 2)] {
            app.areas.focus = focus;
            let context = app
                .live_command("get_context", json!({}), None, None)
                .unwrap();
            assert_eq!(context["active_view"]["id"], json!(plan));
            assert_eq!(context["active_phase"]["id"], phase);
            assert_eq!(context["selection_count"], 2);
            assert_eq!(context["active_element_id"], json!(ids[1]));
            let page = app
                .live_command(
                    "get_selection",
                    json!({"offset": focus, "limit": 1}),
                    context["document_id"].as_str(),
                    context["revision"].as_u64(),
                )
                .unwrap();
            assert_eq!(page["matched_count"], 2);
            assert_eq!(page["elements"][0]["id"], json!(ids[focus]));
        }
        app.areas.root = Node::Area(Shows::Notes);
        app.areas.focus = 0;
        assert!(app.live_context()["active_phase"].is_null());
        assert!(app.live_context()["active_view"].is_null());
        app.placement = PlanPlacement::Hidden;
        assert_eq!(app.live_context()["pane"], "Model");
        assert_eq!(
            app.live_context()["active_level"]["id"],
            json!(app.work_level().unwrap().0)
        );
        assert_eq!(app.view_phase(plan), Some(2));
        assert_eq!(app.selection.all(), ids);
        assert_eq!(
            before,
            (
                app.doc.model().revision(),
                app.doc.undo_steps().len(),
                app.unsaved()
            )
        );
    }

    #[test]
    fn queries_combine_filters_and_preserve_batch_order_and_values() {
        let mut app = test_app();
        app.load_model(creabim_core::sample::typed_house());
        let model = app.doc.model();
        let named = |name| model.iter().find(|e| e.name == name).unwrap();
        let door = named("Front Door");
        let pivot = transform::pivot(model, door.id).unwrap();
        let args = json!({
            "kind": "opening", "search": "FrOnT", "level_id": named("Ground Floor").id,
            "type_id": door.of_type.as_ref().unwrap().id, "near": pivot, "radius": 0,
            "bounds": [pivot, pivot]
        });
        let page = app.live_query("query_elements", args.clone()).unwrap();
        assert_eq!(page["matched_count"], 1);
        assert_eq!(page["elements"][0]["id"], json!(door.id));
        for (field, value) in [
            ("level_id", json!(named("First Floor").id)),
            ("type_id", json!(ElementId::new())),
            ("search", json!("garden")),
            ("near", json!(pivot + DVec3::Z)),
            ("bounds", json!([pivot + DVec3::X, pivot + DVec3::ONE])),
        ] {
            let mut miss = args.clone();
            miss[field] = value;
            let page = app.live_query("query_elements", miss).unwrap();
            assert_eq!(page["matched_count"], 0, "{field}");
        }
        let brick = named("Brick");
        let batch = app
            .live_query("get_elements", json!({"element_ids": [brick.id, door.id]}))
            .unwrap();
        assert_eq!(batch["elements"], json!([brick, door]));

        app.load_model(creabim_core::sample::layered_house());
        let model = app.doc.model();
        let wall = model.iter().find(|e| e.name == "GF Wall 1").unwrap();
        let (definition, assembly) = assembly::assembly_of(model, wall).unwrap();
        let material = assembly.layers.iter().find_map(|l| l.material).unwrap();
        let page = app
            .live_query(
                "query_elements",
                json!({"material_id": material, "search": wall.name}),
            )
            .unwrap();
        assert_eq!(page["elements"][0]["id"], json!(wall.id));
        let page = app
            .live_query(
                "query_elements",
                json!({"material_id":material, "kind":"Assembly"}),
            )
            .unwrap();
        assert!(page["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == json!(definition.id)));
    }

    #[test]
    fn material_search_finds_object_parts_on_the_type_and_its_instances() {
        let mut app = test_app();
        let level = app.doc.model().levels().next().unwrap().0.id;
        let item = creabim_core::catalogue::starter("starter/desk").unwrap();
        let (tx, id) = objects::place(app.doc.model(), &item, level, glam::DVec2::ZERO, 0.);
        app.doc.commit(tx).unwrap();
        let model = app.doc.model();
        let ty = model.get(id).unwrap().of_type.as_ref().unwrap().id;
        let material = objects::type_of_id(model, ty)
            .unwrap()
            .parts
            .last()
            .unwrap()
            .material
            .unwrap();
        let result = app
            .live_query("query_elements", json!({"material_id":material}))
            .unwrap();
        for expected in [ty, id] {
            assert!(result["elements"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["id"] == json!(expected)));
        }
    }

    #[test]
    fn queries_reject_invalid_inputs_and_stale_documents() {
        let mut app = test_app();
        let doc = app.live_document_id.clone();
        let rev = app.doc.model().revision();
        for cmd in ["get_selection", "query_elements", "get_elements"] {
            let bad = app
                .live_command(cmd, json!({}), Some("other"), Some(rev))
                .unwrap_err();
            assert!(bad.contains("document changed"));
            let stale = app
                .live_command(cmd, json!({}), Some(&doc), Some(rev + 1))
                .unwrap_err();
            assert!(stale.contains("revision changed"));
        }
        for args in [
            json!({"near":[1,2,3]}),
            json!({"radius":2}),
            json!({"radius":-1,"near":[0,0,0]}),
            json!({"bounds":[[0,1,0],[1,0,1]]}),
            json!({"limit":201}),
            json!({"limit":0}),
            json!({"typo": true}),
        ] {
            assert!(app.live_query("query_elements", args).is_err());
        }
        let id = app.doc.model().iter().next().unwrap().id;
        for ids in [
            json!([]),
            json!([id, ElementId::new()]),
            json!(vec![id; 201]),
        ] {
            assert!(app
                .live_query("get_elements", json!({"element_ids": ids}))
                .is_err());
        }
        assert_eq!(app.doc.model().revision(), rev);
        app.doc
            .edit(id, "Long name", |e| e.name = "a".repeat(6000))
            .unwrap();
        let too_large = app
            .live_query("get_elements", json!({"element_ids": vec![id; 200]}))
            .unwrap_err();
        assert!(too_large.contains("response limit"));
    }
}
