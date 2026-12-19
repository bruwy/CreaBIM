//! Read the editor's schedules and unrounded material quantities from the open model.

use creabim_core::{takeoff, ElementId, ElementKind, Model, ScheduleCategory};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleArgs {
    category: ScheduleCategory,
    #[serde(default)]
    by_type: bool,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuantityArgs {
    level_id: Option<ElementId>,
    material_id: Option<ElementId>,
    offset: Option<usize>,
    limit: Option<usize>,
}

fn page(offset: Option<usize>, limit: Option<usize>) -> Result<(usize, usize), String> {
    let limit = limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err("limit must be between 1 and 200".into());
    }
    Ok((offset.unwrap_or(0), limit))
}

pub(super) fn handles(command: &str) -> bool {
    matches!(command, "get_schedule" | "get_quantities")
}

pub(super) fn read(model: &Model, command: &str, args: Value) -> Result<Value, String> {
    match command {
        "get_schedule" => {
            let a: ScheduleArgs = serde_json::from_value(args).map_err(|e| e.to_string())?;
            let (offset, limit) = page(a.offset, a.limit)?;
            let table = creabim_geom::schedule::schedule_by(model, a.category, a.by_type);
            let columns: Vec<_> = table.columns.iter().map(|c| c.title).collect();
            let rows: Vec<_> = table.rows.iter().skip(offset).take(limit).map(|row| {
                // Some headings have a transient ID or no backing element.
                json!({"id": model.get(row.id).map(|e| e.id), "group": row.group, "cells": row.cells})
            }).collect();
            Ok(json!({
                "category": table.category, "columns": columns, "rows": rows,
                "listed": table.listed, "totals": table.totals,
                "matched_count": table.rows.len(), "offset": offset, "limit": limit,
            }))
        }
        "get_quantities" => {
            let a: QuantityArgs = serde_json::from_value(args).map_err(|e| e.to_string())?;
            let (offset, limit) = page(a.offset, a.limit)?;
            if a.level_id.is_some_and(|id| model.level(id).is_none()) {
                return Err("level_id must refer to an existing level".into());
            }
            if a.material_id.is_some_and(|id| {
                !matches!(
                    model.get(id).map(|e| &e.kind),
                    Some(ElementKind::Material(_))
                )
            }) {
                return Err("material_id must refer to an existing material".into());
            }
            let mut lines = takeoff::lines(model);
            lines.retain(|l| {
                a.level_id.is_none_or(|id| l.level == Some(id))
                    && a.material_id.is_none_or(|id| l.material == Some(id))
            });
            let totals = takeoff::by_material(model, &lines);
            let unpriced = totals.iter().filter(|t| t.cost.is_none()).count();
            let priced_cost = totals.iter().filter_map(|t| t.cost).reduce(|a, b| a + b);
            let materials: Vec<_> = totals.iter().skip(offset).take(limit).map(|t| {
                let q = t.quantity;
                json!({
                    "material_id": t.key, "name": t.key.and_then(|id| model.get(id)).map(|e| &e.name),
                    "area_m2": q.area, "volume_m3": q.volume, "length_m": q.length,
                    "count": q.count, "rate": t.rate, "cost": t.cost,
                })
            }).collect();
            Ok(json!({
                "materials": materials, "priced_cost": priced_cost, "unpriced_count": unpriced,
                "matched_count": totals.len(), "offset": offset, "limit": limit,
            }))
        }
        _ => Err("Unknown schedule command".into()),
    }
}

#[cfg(test)]
mod tests {
    use crate::app::test_app;
    use creabim_core::{
        takeoff::{self, Rate, RateUnit},
        ElementKind, ScheduleCategory,
    };
    use serde_json::json;

    #[test]
    fn live_schedule_pages_keep_native_totals_and_reject_stale_reads() {
        let mut app = test_app();
        let doc = app.live_document_id.clone();
        let rev = app.doc.model().revision();
        let table = creabim_geom::schedule::schedule(app.doc.model(), ScheduleCategory::Walls);
        let args = json!({"category": "Walls", "offset": 1, "limit": 1});
        let page = app
            .live_command("get_schedule", args.clone(), Some(&doc), Some(rev))
            .unwrap();
        assert_eq!(page["matched_count"], table.rows.len());
        assert_eq!(page["listed"], table.listed);
        assert_eq!(page["totals"], json!(table.totals));
        assert_eq!(
            page["rows"],
            json!([{"id": table.rows[1].id, "group": false, "cells": table.rows[1].cells}])
        );
        assert!(app
            .live_command("get_schedule", args, Some(&doc), Some(rev - 1))
            .is_err());
        assert!(app
            .live_command("get_quantities", json!({}), Some("other"), Some(rev))
            .is_err());
        assert_eq!(app.doc.model().revision(), rev);
    }

    #[test]
    fn live_quantities_distinguish_unpriced_and_zero_across_pages() {
        let mut app = test_app();
        let doc = app.live_document_id.clone();
        let lines = takeoff::lines(app.doc.model());
        let wall = lines.iter().find(|l| l.category == "Walls").unwrap();
        let id = wall.material.unwrap();
        let args = json!({"material_id": id, "level_id": wall.level});
        let rev = app.doc.model().revision();
        let missing = app
            .live_command("get_quantities", args.clone(), Some(&doc), Some(rev))
            .unwrap();
        assert_eq!(missing["unpriced_count"], 1);
        assert_eq!(missing.get("priced_cost"), Some(&json!(null)));
        assert_eq!(missing["materials"][0].get("rate"), Some(&json!(null)));
        assert_eq!(missing["materials"][0].get("cost"), Some(&json!(null)));
        let area: f64 = lines
            .iter()
            .filter(|l| l.level == wall.level && l.material == Some(id))
            .map(|l| l.quantity.area)
            .sum();
        assert!(area > 0.0);
        for amount in [0.0, 45.0] {
            app.doc
                .edit(id, "Set rate", |e| {
                    if let ElementKind::Material(m) = &mut e.kind {
                        m.rate = Some(Rate {
                            amount,
                            per: RateUnit::Area,
                        });
                    }
                })
                .unwrap();
            let rev = app.doc.model().revision();
            let mut read = |args| {
                app.live_command("get_quantities", args, Some(&doc), Some(rev))
                    .unwrap()
            };
            let filtered = read(args.clone());
            let row = &filtered["materials"][0];
            assert_eq!(row["area_m2"], area);
            assert_eq!(row["rate"], json!({"amount": amount, "per": "Area"}));
            assert_eq!(row["cost"], area * amount);
            assert_eq!(filtered["priced_cost"], area * amount);
            assert_eq!(filtered["unpriced_count"], 0);
            let past_end = read(json!({"offset": lines.len(), "limit": 1}));
            assert_eq!(past_end["materials"], json!([]));
            assert_eq!(
                past_end["priced_cost"],
                takeoff::total_cost(app.doc.model(), &lines)
            );
            assert!(past_end["unpriced_count"].as_u64().unwrap() > 0);
            assert_eq!(app.doc.model().revision(), rev);
        }
    }
}
