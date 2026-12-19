//! Live MCP element discovery and undoable edits.

use creabim_core::{
    phases, walls, Document, Element, ElementId, ElementKind, Op, Opening, Profile, Transaction,
    WallTop, Xform,
};
use glam::{DVec2, DVec3};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

#[path = "live_transforms.rs"]
mod live_transforms;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ElementArgs {
    element_id: ElementId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveArgs {
    element_id: ElementId,
    delta: [f64; 3],
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct InspectArgs {
    offset: usize,
    limit: usize,
    kind: Option<String>,
}

impl Default for InspectArgs {
    fn default() -> Self {
        Self {
            offset: 0,
            limit: 50,
            kind: None,
        }
    }
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|e| format!("Invalid arguments: {e}"))
}

fn finite(values: &[f64]) -> Result<(), String> {
    if values.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err("Numbers must be finite".into())
    }
}

fn check_frame(points: &[DVec2], radius: f64) -> Result<(), String> {
    finite(&[radius])?;
    for p in points {
        finite(&[
            p.x,
            p.y,
            p.x - radius,
            p.x + radius,
            p.y - radius,
            p.y + radius,
        ])?;
    }
    Ok(())
}

fn check_rigid_outline(before: &[DVec2], after: &[DVec2]) -> Result<(), String> {
    if before.len() != after.len() {
        return Err("Move would change the slab boundary".into());
    }
    for i in 0..before.len() {
        let j = (i + 1) % before.len();
        let edge_before = before[j] - before[i];
        let edge_after = after[j] - after[i];
        let difference = (edge_before - edge_after).length();
        if !difference.is_finite() || difference > (edge_before.length() * 1e-9).max(1e-9) {
            return Err("Move would deform the slab boundary due to precision loss".into());
        }
    }
    Ok(())
}

pub(super) fn openings_overlap(a: &Opening, b: &Opening) -> bool {
    a.host == b.host
        && a.offset < b.offset + b.width - 1e-9
        && a.offset + a.width > b.offset + 1e-9
        && a.sill < b.sill + b.height - 1e-9
        && a.sill + a.height > b.sill + 1e-9
}

fn check_geometry(doc: &Document, element: &Element) -> Result<(), String> {
    element.validate()?;
    let elevation = |id| {
        doc.model()
            .level(id)
            .map(|l| l.elevation)
            .ok_or_else(|| "Element level not found".to_string())
    };
    match &element.kind {
        ElementKind::Wall(w) => {
            check_frame(&[w.start, w.end], w.thickness / 2.0)?;
            let base = elevation(w.level)? + w.base_offset;
            finite(&[base, base + w.height])?;
        }
        ElementKind::Slab(s) => {
            let top = elevation(s.level)? + s.top_offset;
            finite(&[top, top - s.thickness])?;
        }
        ElementKind::Column(c) => {
            let radius = match c.profile {
                Profile::Rectangle { width, depth } => width.hypot(depth) / 2.0,
                Profile::Round { diameter } => diameter / 2.0,
            };
            check_frame(&[c.position], radius)?;
            let base = elevation(c.level)? + c.base_offset;
            finite(&[base, base + c.height_in(doc.model())])?;
        }
        ElementKind::Beam(b) => {
            check_frame(&[b.start, b.end], b.width / 2.0)?;
            let top = b.top(doc.model());
            finite(&[top, top - b.depth])?;
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn inspect_page(doc: &Document, args: Value) -> Result<Map<String, Value>, String> {
    let a: InspectArgs = if args.is_null() {
        InspectArgs::default()
    } else {
        parse(args)?
    };
    let filtered = doc.model().iter().filter(|e| {
        a.kind
            .as_deref()
            .is_none_or(|k| e.kind.name().eq_ignore_ascii_case(k))
    });
    element_page(doc, filtered, a.offset, a.limit)
}

pub(super) fn element_page<'a>(
    doc: &Document,
    filtered: impl Iterator<Item = &'a Element>,
    offset: usize,
    limit: usize,
) -> Result<Map<String, Value>, String> {
    if !(1..=200).contains(&limit) {
        return Err("limit must be between 1 and 200".into());
    }
    let mut matched = 0;
    let mut elements = Vec::new();
    for e in filtered {
        if matched >= offset && elements.len() < limit {
            elements.push(json!({"id": e.id, "name": e.name, "kind": e.kind.name()}));
        }
        matched += 1;
    }
    Ok(Map::from_iter([
        ("element_count".into(), json!(doc.model().len())),
        ("matched_count".into(), json!(matched)),
        ("offset".into(), json!(offset)),
        ("limit".into(), json!(limit)),
        ("elements".into(), json!(elements)),
    ]))
}

pub(super) fn execute(doc: &mut Document, command: &str, args: Value) -> Result<Value, String> {
    match command {
        "get_element" => {
            let a: ElementArgs = parse(args)?;
            let e = doc.model().get(a.element_id).ok_or("Element not found")?;
            serde_json::to_value(e).map_err(|e| e.to_string())
        }
        "move_element" => {
            let a: MoveArgs = parse(args)?;
            finite(&a.delta)?;
            if a.delta == [0.0, 0.0, 0.0] {
                return Err("Move delta must not be zero".into());
            }
            let before = doc.model().get(a.element_id).ok_or("Element not found")?;
            if !matches!(
                before.kind,
                ElementKind::Wall(_)
                    | ElementKind::Slab(_)
                    | ElementKind::Column(_)
                    | ElementKind::Beam(_)
            ) {
                return Err("Moving this element type is not supported yet".into());
            }
            let by = Xform::Move(DVec3::from_array(a.delta));
            let after = creabim_core::transform::transformed(doc.model(), before, &by)
                .ok_or("This element cannot be moved by that displacement")?;
            if after == *before {
                return Err("Move would not change the element".into());
            }
            match &after.kind {
                ElementKind::Wall(w) => {
                    finite(&[w.start.x, w.start.y, w.end.x, w.end.y, w.base_offset])?;
                    if let creabim_core::WallTop::UpToLevel { offset, .. } = w.top {
                        finite(&[offset])?;
                    }
                }
                ElementKind::Slab(s) => {
                    finite(&[s.top_offset])?;
                    if s.boundary
                        .iter()
                        .chain(s.holes.iter().flatten())
                        .any(|p| !p.is_finite())
                    {
                        return Err("Move would produce non-finite coordinates".into());
                    }
                }
                ElementKind::Column(c) => finite(&[c.position.x, c.position.y, c.base_offset])?,
                ElementKind::Beam(b) => {
                    finite(&[b.start.x, b.start.y, b.end.x, b.end.y, b.top_offset])?
                }
                _ => unreachable!(),
            }
            if let (ElementKind::Slab(old), ElementKind::Slab(new)) = (&before.kind, &after.kind) {
                check_rigid_outline(&old.boundary, &new.boundary)?;
                if old.holes.len() != new.holes.len() {
                    return Err("Move would change the slab holes".into());
                }
                for (old_hole, new_hole) in old.holes.iter().zip(&new.holes) {
                    check_rigid_outline(old_hole, new_hole)?;
                }
            }
            let mut changed = vec![after];
            let model = doc.model();
            let present = in_working_phase(doc);
            let along = creabim_core::transform::carried_along(model, &[before.id]);
            changed.extend(along.into_iter().filter_map(move |id| {
                let e = model.get(id).filter(|e| present(e))?;
                creabim_core::transform::transformed(model, e, &by)
            }));
            commit_geometry(doc, changed, GeometryEdit::Move("Move element (MCP)"))?;
            let e = doc
                .model()
                .get(a.element_id)
                .ok_or("Moved element was not found")?;
            Ok(json!({"id": e.id, "element": e}))
        }
        "delete_element" => {
            let a: ElementArgs = parse(args)?;
            let e = doc.model().get(a.element_id).ok_or("Element not found")?;
            if !matches!(
                e.kind,
                ElementKind::Wall(_)
                    | ElementKind::Opening(_)
                    | ElementKind::Column(_)
                    | ElementKind::Beam(_)
            ) {
                return Err("Deleting this element type is not supported yet".into());
            }
            let dependents = doc.model().dependents(a.element_id);
            if !dependents.is_empty() {
                return Err(format!(
                    "Cannot delete element: {} dependent element(s) exist",
                    dependents.len()
                ));
            }
            let phase = doc.working_phase();
            let option = doc.working_option();
            let list = phases::list(doc.model());
            let at = phases::stands_at(list, phase);
            if !matches!(
                phases::reads(list, e.phase, at, option.as_slice()),
                phases::Status::Existing | phases::Status::New
            ) {
                return Err("The element is not standing in the working phase and option".into());
            }
            let (mut tx, taken) = phases::remove_from_option(doc.model(), &[e.id], phase, option);
            if tx.ops.is_empty() {
                return Err("The element is already marked for removal".into());
            }
            let (label, key) = if taken > 0 {
                ("Take down element (MCP)", "taken_down_id")
            } else {
                ("Delete element (MCP)", "deleted_id")
            };
            tx.label = label.into();
            doc.commit(tx).map_err(|e| e.to_string())?;
            Ok(json!({(key): a.element_id}))
        }
        "undo" => {
            let label = doc.undo_label().ok_or("Nothing to undo")?.to_owned();
            if !doc.undo() {
                return Err("The last edit could not be undone".into());
            }
            Ok(json!({"undone": label}))
        }
        _ => live_transforms::execute(doc, command, args),
    }
}

fn in_working_phase(doc: &Document) -> impl Fn(&Element) -> bool + '_ {
    use creabim_core::phases::{self, Status};
    let list = phases::list(doc.model());
    let at = phases::stands_at(list, doc.working_phase());
    let options = phases::chosen(doc.model(), doc.working_option().as_slice());
    move |e| {
        matches!(
            phases::reads(list, e.phase, at, &options),
            Status::Existing | Status::New
        )
    }
}

enum GeometryEdit<'a> {
    Move(&'a str),
    Wall { endpoints: bool },
}

// Follow joins and check the affected walls and openings before committing one undo step.
fn commit_geometry(
    doc: &mut Document,
    mut changed: Vec<Element>,
    edit: GeometryEdit<'_>,
) -> Result<(), String> {
    let (label, follow) = match edit {
        GeometryEdit::Move(label) => (label, true),
        GeometryEdit::Wall { endpoints } => ("Edit wall", endpoints),
    };
    let following = if follow {
        creabim_core::joins::follow(doc.model(), &mut changed)
    } else {
        Vec::new()
    };
    let mut tx = Transaction::new(label);
    for after in changed {
        let before = doc.model().get(after.id).ok_or("Element not found")?;
        if *before != after {
            tx = tx.replace(before.clone(), after);
        }
    }
    if !following
        .iter()
        .map(|(old, _)| old)
        .all(in_working_phase(doc))
    {
        return Err("A joined element is outside the working phase or option".into());
    }
    for (old, new) in following {
        tx = tx.replace(old, new);
    }
    if tx.ops.is_empty() {
        return Err(match edit {
            GeometryEdit::Move(_) => "Move would not change the element",
            GeometryEdit::Wall { .. } => "Edit would not change the element",
        }
        .into());
    }
    let mut replacements = HashMap::new();
    for op in &tx.ops {
        if let Op::Replace { after, .. } = op {
            check_geometry(doc, after)?;
            replacements.insert(after.id, after);
        }
    }
    let mut openings: HashMap<ElementId, Vec<(&Opening, &Opening)>> = HashMap::new();
    for original in doc.model().iter() {
        let ElementKind::Opening(previous) = &original.kind else {
            continue;
        };
        let current = replacements.get(&original.id).copied().unwrap_or(original);
        let ElementKind::Opening(opening) = &current.kind else {
            continue;
        };
        let Some(host) = replacements.get(&opening.host) else {
            continue;
        };
        let ElementKind::Wall(wall) = &host.kind else {
            continue;
        };
        if opening.offset + opening.width > wall.length() + 1e-9
            || opening.sill + opening.height
                > creabim_core::walls::constrained_height(doc.model(), wall).unwrap_or(wall.height)
                    + 1e-9
        {
            return Err(match edit {
                GeometryEdit::Move(_) => {
                    "Move would place an existing opening outside its host wall"
                }
                GeometryEdit::Wall { .. } => {
                    "Edit would place an existing opening outside its host wall"
                }
            }
            .into());
        }
        openings
            .entry(opening.host)
            .or_default()
            .push((previous, opening));
    }
    for group in openings.values() {
        for i in 0..group.len() {
            for j in i + 1..group.len() {
                if !openings_overlap(group[i].0, group[j].0)
                    && openings_overlap(group[i].1, group[j].1)
                {
                    return Err(match edit {
                        GeometryEdit::Move(_) => "Move would cause existing openings to overlap",
                        GeometryEdit::Wall { .. } => {
                            "Edit would cause existing openings to overlap"
                        }
                    }
                    .into());
                }
            }
        }
    }
    doc.commit(tx).map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WallEdit {
    element_id: ElementId,
    start: Option<DVec2>,
    end: Option<DVec2>,
    height: Option<f64>,
    base_offset: Option<f64>,
    thickness: Option<f64>,
}

pub(super) fn update_wall(doc: &mut Document, args: Value) -> Result<ElementId, String> {
    let edit: WallEdit = parse(args)?;
    let model = doc.model();
    let before = model.get(edit.element_id).ok_or("Wall not found")?;
    let mut after = before.clone();
    let ElementKind::Wall(w) = &mut after.kind else {
        return Err("Choose an existing wall".into());
    };
    if w.is_arc() || w.curtain.is_some() || !w.attach_top.is_empty() {
        return Err("Choose a straight, non-curtain wall without a top attachment".into());
    }
    let line = walls::location_line(model, w);
    if let Some(thickness) = edit.thickness {
        if w.assembly.is_some() {
            return Err("A layered wall's thickness is set by its assembly".into());
        }
        if !(0.0 < thickness && thickness <= 1e9) {
            return Err("Wall thickness must be positive and within 1e9 m".into());
        }
        w.thickness = thickness;
    }
    let endpoints = edit.start.is_some() || edit.end.is_some();
    if endpoints {
        let (a, b) = (edit.start.unwrap_or(line.0), edit.end.unwrap_or(line.1));
        if !a.is_finite()
            || !b.is_finite()
            || a.abs().max(b.abs()).max_element() > 1e9
            || a.distance(b) <= 0.05
        {
            return Err("Wall endpoints must be within ±1e9 m and more than 0.05 m apart".into());
        }
        let axis = (w.start, w.end);
        walls::set_location_line(model, w, a, b);
        // With an unchanged axis the document keeps the old location line on a thickness edit.
        if (w.start, w.end) == axis && walls::location_line(model, w) != line {
            return Err("Change thickness and move the location line in separate edits".into());
        }
    }
    if let Some(base) = edit.base_offset {
        if !(-1e9..=1e9).contains(&base) {
            return Err("Wall base offset must be within ±1e9 m".into());
        }
        w.base_offset = base;
    }
    let valid_height = |h: f64| {
        if (walls::MIN_HEIGHT..=1e9).contains(&h) {
            Ok(())
        } else {
            Err("The wall must be at least 0.05 m high and at most 1e9 m high")
        }
    };
    if let Some(height) = edit.height {
        valid_height(height)?;
        // As with the top grip, keep the level constraint and change its offset.
        let top = walls::base_z(model, w) + height;
        if let WallTop::UpToLevel { level, offset } = &mut w.top {
            *offset = top
                - model
                    .level(*level)
                    .ok_or("Wall top level not found")?
                    .elevation;
        }
        w.height = height;
    }
    let height = walls::constrained_height(model, w).unwrap_or(w.height);
    valid_height(height)?;
    commit_geometry(doc, vec![after], GeometryEdit::Wall { endpoints })?;
    Ok(edit.element_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_app;

    #[test]
    fn live_element_commands_are_guarded_and_undoable() {
        let mut app = test_app();
        let snapshot = app
            .live_command("inspect_document", json!({}), None, None)
            .unwrap();
        let document = snapshot["document_id"].as_str();
        let wall = app
            .live_command(
                "create_wall",
                json!({"level_id": snapshot["levels"][0]["id"], "start": [80, 0], "end": [84, 0]}),
                document,
                snapshot["revision"].as_u64(),
            )
            .unwrap();
        let id = wall["id"].clone();
        let page = app
            .live_command(
                "inspect_document",
                json!({"kind": "wall", "limit": 10}),
                None,
                None,
            )
            .unwrap();
        assert!(page["elements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == id));
        let read = json!({"element_id": id});
        assert!(app
            .live_command("get_element", read.clone(), Some("other document"), None)
            .is_err());
        let element = app
            .live_command("get_element", read.clone(), document, None)
            .unwrap();
        assert_eq!(element["id"], id);

        let delta = json!({"element_id": id, "delta": [2, 3, 0]});
        assert!(app
            .live_command(
                "move_element",
                delta.clone(),
                document,
                snapshot["revision"].as_u64()
            )
            .is_err());
        let moved = app
            .live_command("move_element", delta, document, wall["revision"].as_u64())
            .unwrap();
        let moved_wall: Element = serde_json::from_value(moved["element"].clone()).unwrap();
        let ElementKind::Wall(moved_wall) = moved_wall.kind else {
            panic!("expected a wall");
        };
        assert_eq!(moved_wall.start, DVec2::new(82.0, 3.0));

        let deleted = app
            .live_command(
                "delete_element",
                read.clone(),
                document,
                moved["revision"].as_u64(),
            )
            .unwrap();
        assert_eq!(deleted["deleted_id"], id);
        assert!(app
            .live_command("get_element", read.clone(), document, None)
            .is_err());
        let undo = app
            .live_command("undo", json!({}), document, deleted["revision"].as_u64())
            .unwrap();
        assert_eq!(undo["undone"], "Delete element (MCP)");
        let restored = app
            .live_command("get_element", read, document, None)
            .unwrap();
        assert_eq!(restored["id"], id);
    }
}
