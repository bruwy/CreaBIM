use super::live_openings::{distinct_corners, in_bounds, valid_name};
use crate::roomtool;
use creabim_core::{polygon, room, Document, ElementId, ElementKind, Model, Room};
use glam::DVec2;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoomEdit {
    element_id: Option<ElementId>,
    level_id: Option<ElementId>,
    at: Option<DVec2>,
    boundary: Option<Vec<DVec2>>,
    name: Option<String>,
    number: Option<String>,
    floor_finish: Option<String>,
    wall_finish: Option<String>,
    ceiling_finish: Option<String>,
    occupancy: Option<String>,
    department: Option<String>,
    height: Option<f64>,
    #[serde(default)]
    auto_height: bool,
}

fn existing(model: &Model, id: ElementId) -> Result<(&str, &Room), String> {
    let e = model.get(id).ok_or("Room not found")?;
    let ElementKind::Room(r) = &e.kind else {
        return Err("Choose a room from live_inspect".into());
    };
    Ok((&e.name, r))
}

fn check_point(model: &Model, level: ElementId, at: DVec2) -> Result<(), String> {
    if model.level(level).is_none() {
        return Err("Choose a level from live_inspect".into());
    }
    if !in_bounds(&at) {
        return Err("Give a finite room point within ±1e9 m".into());
    }
    Ok(())
}

pub(super) fn edit(doc: &mut Document, args: Value, create: bool) -> Result<ElementId, String> {
    let a: RoomEdit = serde_json::from_value(args).map_err(|e| e.to_string())?;
    let model = doc.model();
    let new_room;
    let (old_name, old_room) = match (create, a.level_id, a.element_id) {
        (true, Some(level), None) => {
            new_room = Room::new(level, DVec2::ZERO);
            ("Room", &new_room)
        }
        (false, None, Some(id)) => existing(model, id)?,
        _ => return Err("Supply level_id to create or element_id to update a room".into()),
    };
    let mut r = old_room.clone();
    if let Some(name) = &a.name {
        valid_name(name)?;
    }
    let name = a.name.unwrap_or_else(|| old_name.to_owned());
    if create || a.at.is_some() || a.boundary.is_some() {
        match (a.at, a.boundary) {
            (Some(at), None) => {
                r.at = at;
                r.boundary.clear();
            }
            (None, Some(mut boundary)) => {
                if !(3..=1000).contains(&boundary.len()) {
                    return Err("An outline needs 3 through 1000 corners".into());
                }
                let area = polygon::signed_area2(&boundary);
                if !boundary.iter().all(in_bounds)
                    || !distinct_corners(&boundary)
                    || area.abs() < 1e-8
                    || polygon::self_intersects(&boundary, true)
                {
                    return Err(
                        "Give a simple polygon with distinct finite corners within ±1e9 m".into(),
                    );
                }
                if area < 0.0 {
                    boundary.reverse();
                }
                r.at = roomtool::inside_point(&boundary);
                r.boundary = boundary;
            }
            _ => return Err("Choose either an interior point (at) or a boundary".into()),
        }
        check_point(model, r.level, r.at)?;
        let shape =
            room::shape_of(model, &r).ok_or("Walls and separators do not enclose this point")?;
        if model.iter().any(|e| {
            matches!(&e.kind, ElementKind::Room(other) if Some(e.id) != a.element_id
                && other.level == r.level && (polygon::contains(&shape.outline, other.at)
                || room::shape_of(model, other).is_some_and(|s| polygon::contains(&s.outline, r.at))))
        }) {
            return Err("There is already a room here".into());
        }
    }
    if let Some(number) = a.number {
        if number.trim().is_empty() {
            return Err("Room number must not be empty".into());
        }
        r.number = number;
    }
    for (field, value) in [
        (&mut r.floor_finish, a.floor_finish),
        (&mut r.wall_finish, a.wall_finish),
        (&mut r.ceiling_finish, a.ceiling_finish),
        (&mut r.occupancy, a.occupancy),
        (&mut r.department, a.department),
    ] {
        if let Some(value) = value {
            *field = value;
        }
    }
    if a.auto_height && a.height.is_some() {
        return Err("Choose height or auto_height".into());
    }
    if a.auto_height || a.height.is_some() {
        r.height = a.height;
    }
    r.validate()?;
    if let Some(id) = a.element_id {
        if name == old_name && &r == old_room {
            return Err("No room changes supplied".into());
        }
        doc.edit(id, "Edit room", |e| {
            e.name = name;
            e.kind = ElementKind::Room(r);
        })
        .map_err(|e| e.to_string())?;
        Ok(id)
    } else {
        roomtool::commit_room(doc, r, &name, "Create room").map_err(|e| e.to_string())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Measure {
    element_id: Option<ElementId>,
    level_id: Option<ElementId>,
    at: Option<DVec2>,
}

pub(super) fn measure(model: &Model, args: Value) -> Result<Value, String> {
    let a: Measure = serde_json::from_value(args).map_err(|e| e.to_string())?;
    let preview;
    let r = match (a.element_id, a.level_id, a.at) {
        (Some(id), None, None) => existing(model, id)?.1,
        (None, Some(level), Some(at)) => {
            check_point(model, level, at)?;
            preview = Room::new(level, at);
            &preview
        }
        _ => return Err("Choose a room by element_id or give level_id and at".into()),
    };
    let shape = room::shape_of(model, r);
    let s = shape.as_ref();
    Ok(json!({
        "element_id": a.element_id, "level_id": r.level, "at": r.at,
        "enclosed": s.is_some(), "drawn": r.is_drawn(),
        "area_m2": s.map(|s| room::net_area(model, r, s)),
        "gross_area_m2": s.map(|s| s.area()),
        "perimeter_m": s.map(|s| s.perimeter()),
        "height_m": room::height(model, r),
        "outline": s.map(|s| &s.outline),
        "bounded_by": s.map(|s| &s.bounded_by),
    }))
}
