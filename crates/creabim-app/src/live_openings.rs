use super::{live_edit, CreaBimApp};
use crate::planview::{self, PlanState, Tool};
use crate::selection::Selection;
use crate::{memberstool, outline};
use creabim_core::{
    phases, polygon, walls, Element, ElementId, ElementKind, Model, Opening, OpeningFrame,
    OpeningKind, Slab, Transaction, TypeCategory,
};
use glam::DVec2;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(untagged)]
enum OpeningRequest {
    Typed(TypedOpeningRequest),
    Sized(SizedOpeningRequest),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TypedOpeningRequest {
    wall_id: ElementId,
    center: f64,
    opening_type_id: ElementId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SizedOpeningRequest {
    wall_id: ElementId,
    name: String,
    offset: f64,
    width: f64,
    height: f64,
    sill: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpeningEdit {
    element_id: ElementId,
    offset: Option<f64>,
    center: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
    sill: Option<f64>,
    material_id: Option<ElementId>,
    #[serde(default)]
    clear_material: bool,
    frame_width: Option<f64>,
    frame_depth: Option<f64>,
    flip_hand: Option<bool>,
    flip_facing: Option<bool>,
    panes_across: Option<u32>,
    panes_up: Option<u32>,
}

fn check_opening_overlap(
    app: &CreaBimApp,
    opening: &Opening,
    editing: Option<ElementId>,
) -> Result<(), String> {
    let model = app.doc.model();
    let list = phases::list(model);
    let at = phases::stands_at(list, app.doc.working_phase());
    let option = app.doc.working_option();
    // Corrections apply from the original build phase. Only an alteration
    // of existing work starts a new version here, as in phases::alter.
    let (start, option) = match editing.and_then(|id| model.get(id)) {
        None => (at, option),
        Some(e) => {
            let built = e
                .phase
                .built
                .and_then(|id| phases::position(list, id))
                .unwrap_or(0);
            if app.alter_existing && e.phase.gone.is_none() && built < at {
                (at, e.phase.option.or(option))
            } else {
                (built, e.phase.option)
            }
        }
    };
    for e in model.iter() {
        let ElementKind::Opening(other) = &e.kind else {
            continue;
        };
        if Some(e.id) == editing || !live_edit::openings_overlap(opening, other) {
            continue;
        }
        // Only sibling options are mutually exclusive. Shared work and
        // answers to independent questions can coexist.
        let separate = option.zip(e.phase.option).is_some_and(|(a, b)| {
            a != b
                && phases::option(model, a)
                    .is_some_and(|(q, _)| q.options.iter().any(|o| o.id == b))
        });
        let gone = e.phase.gone.and_then(|id| phases::position(list, id));
        let removed_here = e.phase.gone_option.is_none() || e.phase.gone_option == option;
        if separate || (removed_here && gone.is_some_and(|i| i <= start)) {
            continue;
        }
        return Err("Opening overlaps an existing opening in this wall".into());
    }
    Ok(())
}

impl OpeningEdit {
    fn apply_geometry(
        &self,
        app: &CreaBimApp,
        old: &Opening,
        opening: &mut Opening,
    ) -> Result<(), String> {
        if [self.offset, self.center, self.width, self.height, self.sill]
            .iter()
            .all(Option::is_none)
        {
            if opening.kind == OpeningKind::Hole {
                return Err("Specify a position or size for the wall opening".into());
            }
            return Ok(());
        }
        let model = app.doc.model();
        let Some(ElementKind::Wall(wall)) = model.get(opening.host).map(|e| &e.kind) else {
            return Err("Choose a wall-hosted opening".into());
        };
        if opening.roof_at.is_some() || opening.arrangement.is_some() || !wall.attach_top.is_empty()
        {
            return Err("Choose a standalone opening in a wall without a top attachment".into());
        }
        opening.width = self.width.unwrap_or(old.width);
        opening.height = self.height.unwrap_or(opening.height);
        opening.sill = self.sill.unwrap_or(opening.sill);
        let height = walls::constrained_height(model, wall).unwrap_or(wall.height);
        if opening.width <= 0.0
            || opening.height <= 0.0
            || opening.sill < 0.0
            || opening.sill + opening.height > height + 1e-9
        {
            return Err(
                "Opening dimensions must be positive and fit within the wall height".into(),
            );
        }
        let (lo, hi) = walls::clear_span(model, opening.host);
        if opening.width > hi - lo + 1e-9 {
            return Err("The opening is wider than the clear wall span".into());
        }
        match (self.offset, self.center) {
            (Some(_), Some(_)) => return Err("Choose either offset or center".into()),
            (Some(offset), _) => opening.offset = offset,
            (_, Some(center)) => opening.offset = center - opening.width / 2.0,
            _ if opening.width != old.width => {
                // A tight fit leaves no room to slide, even with rounding at the jambs.
                if hi - opening.width <= lo {
                    opening.offset = lo;
                } else {
                    walls::widen_in_place(model, old.width, opening);
                }
            }
            _ => {}
        }
        if opening.offset < 0.0
            || opening.offset < lo - 1e-9
            || opening.offset + opening.width > hi + 1e-9
        {
            return Err("The opening must fit within the clear wall span".into());
        }
        check_opening_overlap(app, opening, Some(self.element_id))?;
        if !wall.is_arc() && (opening.offset != old.offset || opening.width != old.width) {
            if let Some(id) = walls::opening_crosses_join(model, self.element_id, opening) {
                if walls::opening_crosses_join(model, self.element_id, old) != Some(id) {
                    return Err("Opening would run into another wall at a join".into());
                }
            }
        }
        Ok(())
    }

    fn apply_details(&self, model: &Model, opening: &mut Opening) -> Result<(), String> {
        if let Some(id) = self.material_id {
            if self.clear_material {
                return Err("Choose either material_id or clear_material".into());
            }
            if !matches!(
                model.get(id).map(|e| &e.kind),
                Some(ElementKind::Material(_))
            ) {
                return Err("Choose an existing material".into());
            }
            opening.material = Some(id);
        } else if self.clear_material {
            opening.material = None;
        }
        if let Some(width) = self.frame_width {
            if !(0.01..=0.5).contains(&width) {
                return Err("Frame width must be between 0.01 and 0.5 m".into());
            }
            opening.frame.width = width;
        }
        if let Some(depth) = self.frame_depth {
            if !(0.02..=1.0).contains(&depth) {
                return Err("Frame depth must be between 0.02 and 1 m".into());
            }
            opening.frame.depth = depth;
        }
        if self.flip_hand.is_some() && opening.kind != OpeningKind::Door {
            return Err("Only doors have a hinge side".into());
        }
        for (axis, count) in [self.panes_across, self.panes_up].into_iter().enumerate() {
            if let Some(count) = count {
                if opening.kind != OpeningKind::Window || !(1..=12).contains(&count) {
                    return Err("Choose 1 to 12 panes per direction on a window".into());
                }
                for cell in &mut opening.frame.grid.cells {
                    cell.panes[axis] = count;
                }
            }
        }
        if self.flip_hand.is_some_and(|hand| hand != opening.flip_hand) {
            walls::flip_hand(opening);
        }
        if self
            .flip_facing
            .is_some_and(|facing| facing != opening.flip_facing)
        {
            walls::flip_facing(opening);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSlabRequest {
    level_id: ElementId,
    boundary: Vec<DVec2>,
    name: Option<String>,
    thickness: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateSlabRequest {
    element_id: ElementId,
    thickness: Option<f64>,
    top_offset: Option<f64>,
    boundary: Option<Vec<DVec2>>,
    holes: Option<Vec<Vec<DVec2>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StairRequest {
    level_id: ElementId,
    start: [f64; 2],
    toward: [f64; 2],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StairEdit {
    element_id: ElementId,
    width: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RailingRequest {
    level_id: ElementId,
    path: Vec<DVec2>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RailingEdit {
    element_id: ElementId,
    height: Option<f64>,
    path: Option<Vec<DVec2>>,
}

pub(super) fn in_bounds(p: &DVec2) -> bool {
    p.is_finite() && p.abs().max_element() <= 1e9
}

// Native edge crossing tests ignore shared endpoints.
pub(super) fn distinct_corners(points: &[DVec2]) -> bool {
    points
        .iter()
        .enumerate()
        .all(|(i, p)| points[..i].iter().all(|q| p.distance_squared(*q) >= 1e-12))
}

fn check_slab_outline(boundary: &[DVec2], holes: &[Vec<DVec2>]) -> Result<(), String> {
    let points: Vec<_> = boundary
        .iter()
        .chain(holes.iter().flatten())
        .copied()
        .collect();
    if boundary.len() < 3 || points.len() > 1000 {
        return Err("Give at least 3 slab corners and at most 1000 including holes".into());
    }
    if !points.iter().all(in_bounds)
        || !distinct_corners(&points)
        || polygon::signed_area2(boundary).abs() < 1e-8
    {
        return Err("Give a slab with area and distinct finite corners within ±1e9 m".into());
    }
    creabim_core::slab::outline_problem(boundary, true, holes).map_or(Ok(()), Err)
}

fn check_railing_path(path: &[DVec2], post_spacing: f64) -> Result<(), String> {
    if path.len() < 2 || !path.iter().all(in_bounds) {
        return Err("Provide at least two railing points within ±1e9 m".into());
    }
    let closed = path.first() == path.last();
    let corners = if closed {
        &path[..path.len() - 1]
    } else {
        path
    };
    if path.len() > 1000 || !distinct_corners(corners) || polygon::self_intersects(corners, closed)
    {
        return Err("Give a non-crossing railing path with at most 1000 points".into());
    }
    let mut length = 0.0;
    for pair in path.windows(2) {
        let span = pair[0].distance(pair[1]);
        if span < 0.05 {
            return Err("Successive railing points must be at least 0.05 m apart".into());
        }
        length += span;
    }
    // Posts are allocated for the whole path when the scene rebuilds.
    if length / post_spacing.min(1.2) + path.len() as f64 > 10_000.0 {
        return Err("The railing path would create too many posts".into());
    }
    Ok(())
}

pub(super) fn valid_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        Err("Name must not be empty".into())
    } else {
        Ok(())
    }
}

type Operation = fn(&mut CreaBimApp, Value) -> Result<ElementId, String>;

pub(super) fn operation(command: &str) -> Option<Operation> {
    Some(match command {
        "update_wall" => |app, args| live_edit::update_wall(&mut app.doc, args),
        "update_opening" => {
            |app, args| app.update_live_opening(args, OpeningKind::Hole, "Edit wall opening")
        }
        "create_room" => |app, args| super::live_rooms::edit(&mut app.doc, args, true),
        "update_room" => |app, args| super::live_rooms::edit(&mut app.doc, args, false),
        "create_slab" => |app, args| {
            app.live_create_slab(serde_json::from_value(args).map_err(|e| e.to_string())?)
        },
        "update_slab" => |app, args| {
            app.live_update_slab(serde_json::from_value(args).map_err(|e| e.to_string())?)
        },
        "create_door" => |app, args| {
            app.create_live_opening(args, Tool::Door, OpeningKind::Door, TypeCategory::Door)
        },
        "create_window" => |app, args| {
            app.create_live_opening(
                args,
                Tool::Window,
                OpeningKind::Window,
                TypeCategory::Window,
            )
        },
        "update_door" => |app, args| app.update_live_opening(args, OpeningKind::Door, "Edit door"),
        "update_window" => {
            |app, args| app.update_live_opening(args, OpeningKind::Window, "Edit window")
        }
        "create_stair" => CreaBimApp::live_create_stair,
        "update_stair" => CreaBimApp::live_update_stair,
        "create_railing" => CreaBimApp::live_railing_create,
        "update_railing" => CreaBimApp::live_railing_update,
        "place_object" => CreaBimApp::live_place_object,
        _ => return None,
    })
}

impl CreaBimApp {
    fn create_live_opening(
        &mut self,
        args: Value,
        tool: Tool,
        kind: OpeningKind,
        category: TypeCategory,
    ) -> Result<ElementId, String> {
        let request: OpeningRequest = serde_json::from_value(args).map_err(|e| e.to_string())?;
        let model = self.doc.model();
        let host = match &request {
            OpeningRequest::Typed(r) => r.wall_id,
            OpeningRequest::Sized(r) => r.wall_id,
        };
        let Some(ElementKind::Wall(wall)) = model.get(host).map(|e| &e.kind) else {
            return Err("The opening host must be an existing wall".into());
        };
        let wall_height = walls::constrained_height(model, wall).unwrap_or(wall.height);
        let element = match request {
            OpeningRequest::Typed(r) => {
                if !(0.0..=wall.length()).contains(&r.center) {
                    return Err("The opening centre must be along its wall".into());
                }
                if !matches!(model.get(r.opening_type_id).map(|e| &e.kind),
                    Some(ElementKind::ElementType(t)) if t.category() == category)
                {
                    return Err("Choose a type for the opening from live_inspect".into());
                }
                let mut state = PlanState::default();
                state.types.insert(category, r.opening_type_id);
                planview::opening_on_wall(model, r.wall_id, r.center, tool, &state)
                    .ok_or("The opening must fit within its wall")?
            }
            OpeningRequest::Sized(r) => {
                valid_name(&r.name)?;
                if ![r.offset, r.sill, r.width, r.height]
                    .into_iter()
                    .all(f64::is_finite)
                    || r.offset < 0.0
                    || r.sill < 0.0
                    || r.width <= 0.0
                    || r.height <= 0.0
                    || r.offset + r.width > wall.length() + 1e-9
                    || r.sill + r.height > wall_height + 1e-9
                {
                    return Err(
                        "Opening must have positive dimensions and fit within its wall".into(),
                    );
                }
                let opening = Opening {
                    host,
                    kind,
                    offset: r.offset,
                    sill: r.sill,
                    width: r.width,
                    height: r.height,
                    material: None,
                    frame: OpeningFrame::for_kind(kind),
                    flip_hand: false,
                    flip_facing: false,
                    roof_at: None,
                    roof_build: Default::default(),
                    arrangement: None,
                };
                Element::new(r.name, ElementKind::Opening(opening))
            }
        };
        if let ElementKind::Opening(opening) = &element.kind {
            if !opening.sill.is_finite() || opening.sill + opening.height > wall_height + 1e-9 {
                return Err("The opening must fit within its wall".into());
            }
            check_opening_overlap(self, opening, None)?;
        }
        let id = element.id;
        self.doc
            .commit(
                Transaction::new(format!("Place {}", tool.label().to_lowercase())).insert(element),
            )
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    fn update_live_opening(
        &mut self,
        args: Value,
        kind: OpeningKind,
        label: &str,
    ) -> Result<ElementId, String> {
        let edit: OpeningEdit = serde_json::from_value(args).map_err(|e| e.to_string())?;
        let model = self.doc.model();
        let Some(ElementKind::Opening(opening)) = model.get(edit.element_id).map(|e| &e.kind)
        else {
            return Err("Choose an opening of the requested kind".into());
        };
        if opening.kind != kind {
            return Err("Choose an opening of the requested kind".into());
        }
        let mut updated = opening.clone();
        edit.apply_details(model, &mut updated)?;
        if kind == OpeningKind::Hole && &updated != opening {
            return Err("A bare opening has no door or window details".into());
        }
        edit.apply_geometry(self, opening, &mut updated)?;
        self.doc
            .edit(edit.element_id, label, |e| {
                e.kind = ElementKind::Opening(updated)
            })
            .map_err(|e| e.to_string())?;
        Ok(edit.element_id)
    }

    fn live_create_slab(&mut self, request: CreateSlabRequest) -> Result<ElementId, String> {
        if self.doc.model().level(request.level_id).is_none() {
            return Err("Choose a level from live_inspect".into());
        }
        check_slab_outline(&request.boundary, &[])?;
        let name = request.name.as_deref().unwrap_or("Slab");
        valid_name(name)?;
        let thickness = request.thickness.unwrap_or(outline::NEW_SLAB_THICKNESS);
        if !thickness.is_finite() || thickness <= 0.0 {
            return Err("Slab thickness must be positive and finite".into());
        }
        let mut slab = Slab::new(request.level_id, request.boundary, thickness);
        slab.make_ccw();
        let e = Element::new(name, ElementKind::Slab(slab));
        let id = e.id;
        self.doc
            .commit(Transaction::new("Draw slab").insert(e))
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    fn live_update_slab(&mut self, request: UpdateSlabRequest) -> Result<ElementId, String> {
        let id = request.element_id;
        let model = self.doc.model();
        let mut after = model.get(id).ok_or("Slab not found")?.clone();
        let ElementKind::Slab(edited) = &mut after.kind else {
            return Err("Choose an existing slab".into());
        };
        let reshape = request.boundary.is_some() || request.holes.is_some();
        if !reshape && request.thickness.is_none() && request.top_offset.is_none() {
            return Err("Specify a slab boundary, holes, thickness or top offset".into());
        }
        if let Some(thickness) = request.thickness {
            if edited.assembly.is_some() {
                return Err("A layered slab's thickness is set by its assembly".into());
            }
            if !(0.02..=3.0).contains(&thickness) {
                return Err("Slab thickness must be between 0.02 and 3 m".into());
            }
            edited.set_thickness(thickness, false);
        }
        if let Some(offset) = request.top_offset {
            if !(-100.0..=100.0).contains(&offset) {
                return Err("Slab top offset must be within ±100 m".into());
            }
            edited.top_offset = offset;
        }
        if reshape {
            if !edited.layer_edges.is_empty() {
                return Err("Choose a slab without custom layer edges".into());
            }
            if let Some(boundary) = request.boundary {
                if edited.has_arcs() {
                    return Err("Only straight slab boundaries can be replaced".into());
                }
                edited.boundary = boundary;
                edited.bulges.clear();
                edited.make_ccw();
            }
            if let Some(holes) = request.holes {
                creabim_core::slab::check_holes(&holes)?;
                edited.holes = holes;
            }
            // Include shaft cuts in the checks without copying them into the slab.
            check_slab_outline(
                &edited.outline(),
                &creabim_core::slab::holes_of(model, &after),
            )?;
        }
        self.doc
            .edit(id, "Edit slab", |element| element.kind = after.kind)
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    fn live_create_stair(&mut self, args: Value) -> Result<ElementId, String> {
        let request: StairRequest = serde_json::from_value(args).map_err(|e| e.to_string())?;
        let model = self.doc.model();
        if model.level(request.level_id).is_none() {
            return Err("Choose a level from live_inspect".into());
        }
        let start = DVec2::from_array(request.start);
        let toward = DVec2::from_array(request.toward);
        if !request
            .start
            .into_iter()
            .chain(request.toward)
            .all(|v| v.abs() <= 1e9)
            || start.distance(toward) <= 0.05
        {
            return Err(
                "Stair points must be finite and within ±1e9 m, and more than 0.05 m apart".into(),
            );
        }
        let mut state = PlanState::default();
        state.members.stair_line = vec![start, toward];
        let mut selection = Selection::default();
        memberstool::finish_stair(&mut self.doc, request.level_id, &mut state, &mut selection)
            .map_err(|e| e.to_string())?;
        selection
            .active
            .ok_or_else(|| "The Stair tool did not place a stair".into())
    }

    fn live_update_stair(&mut self, args: Value) -> Result<ElementId, String> {
        let request: StairEdit = serde_json::from_value(args).map_err(|e| e.to_string())?;
        if !matches!(
            self.doc.model().get(request.element_id).map(|e| &e.kind),
            Some(ElementKind::Stair(stair)) if stair.landing.is_none()
                && stair.line.len() <= 2 && stair.bends.iter().all(|bend| bend.abs() < 1e-9)
                && !stair.is_ramp() && !stair.split
        ) {
            return Err("Choose a straight stair without landings".into());
        }
        if !(0.5..=5.0).contains(&request.width) {
            return Err("Stair width must be between 0.5 and 5 m".into());
        }
        self.doc
            .edit(request.element_id, "Stair width", |element| {
                if let ElementKind::Stair(stair) = &mut element.kind {
                    stair.width = request.width;
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(request.element_id)
    }

    fn live_railing_create(&mut self, args: Value) -> Result<ElementId, String> {
        let railing: RailingRequest = serde_json::from_value(args).map_err(|e| e.to_string())?;
        if self.doc.model().level(railing.level_id).is_none() {
            return Err("Choose a level from live_inspect".into());
        }
        let path = railing.path;
        check_railing_path(&path, 1.2)?;
        let mut state = PlanState::default();
        let last = *path.last().unwrap();
        state.members.path = path;
        let mut selection = Selection::default();
        memberstool::click(
            &mut self.doc,
            railing.level_id,
            Tool::Railing,
            last,
            &mut state,
            &mut selection,
        )
        .map_err(|e| e.to_string())?;
        selection
            .active
            .ok_or_else(|| "Railing was not created".into())
    }

    fn live_railing_update(&mut self, args: Value) -> Result<ElementId, String> {
        let edit: RailingEdit = serde_json::from_value(args).map_err(|e| e.to_string())?;
        let Some(ElementKind::Railing(railing)) =
            self.doc.model().get(edit.element_id).map(|e| &e.kind)
        else {
            return Err("Choose a railing element to update".into());
        };
        if edit.height.is_none() && edit.path.is_none() {
            return Err("Specify a railing height or path".into());
        }
        let mut updated = railing.clone();
        if let Some(height) = edit.height {
            if !(0.2..=3.0).contains(&height) {
                return Err("Railing height must be between 0.2 and 3.0 m".into());
            }
            updated.height = height;
        }
        if let Some(path) = edit.path {
            if railing.stair.is_some() {
                return Err("A stair defines its railing's path".into());
            }
            check_railing_path(&path, railing.post_spacing)?;
            if path.len() != railing.path.len() && railing.path.windows(2).any(|w| w[0].z != w[1].z)
            {
                return Err("Keep the same number of points on a sloping railing".into());
            }
            updated.path.resize(path.len(), railing.path[0]);
            for (point, xy) in updated.path.iter_mut().zip(path) {
                *point = xy.extend(point.z);
            }
        }
        self.doc
            .edit(edit.element_id, "Edit railing", |element| {
                element.kind = ElementKind::Railing(updated)
            })
            .map_err(|e| e.to_string())?;
        Ok(edit.element_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_app;
    use serde_json::json;

    fn edit(app: &mut CreaBimApp, command: &str, args: Value) -> Element {
        let info = app
            .live_command("inspect_document", json!({}), None, None)
            .unwrap();
        let before = app.doc.undo_steps().len();
        let reply = app
            .live_command(
                command,
                args,
                info["document_id"].as_str(),
                info["revision"].as_u64(),
            )
            .unwrap_or_else(|error| panic!("{command}: {error}"));
        assert_eq!(app.doc.undo_steps().len(), before + 1, "{command}");
        serde_json::from_value(reply["element"].clone()).unwrap()
    }

    fn named(app: &CreaBimApp, name: &str) -> ElementId {
        app.doc.model().iter().find(|e| e.name == name).unwrap().id
    }

    fn reject(app: &mut CreaBimApp, command: &str, args: Value, reason: &str) {
        let id = app.live_document_id.clone();
        let revision = app.doc.model().revision();
        let steps = app.doc.undo_steps().len();
        let err = app
            .live_command(command, args, Some(&id), Some(revision))
            .unwrap_err();
        assert!(err.contains(reason), "{err}");
        assert_eq!(app.doc.model().revision(), revision);
        assert_eq!(app.doc.undo_steps().len(), steps);
    }

    #[test]
    fn wall_edits_check_joined_walls_and_undo_together() {
        let mut app = test_app();
        let wall = named(&app, "GF Wall 1");
        let joined = named(&app, "GF Wall 2");
        let before = app.doc.model().clone();
        // The first cut would lose the front window. The second leaves the return
        // wall too short for its own window.
        for end in [[7., 0.], [10., 5.]] {
            reject(
                &mut app,
                "update_wall",
                json!({"element_id": wall, "end":end}),
                "opening",
            );
        }
        reject(
            &mut app,
            "update_wall",
            json!({"element_id":wall, "height":2.0}),
            "opening",
        );
        reject(
            &mut app,
            "update_wall",
            json!({"element_id":wall, "end":[0.,0.]}),
            "endpoints",
        );
        assert_eq!(app.doc.model(), &before);
        edit(
            &mut app,
            "update_wall",
            json!({"element_id":wall, "end":[11.,0.]}),
        );
        assert!(matches!(&app.doc.model().get(joined).unwrap().kind,
            ElementKind::Wall(w) if w.start == DVec2::new(11., 0.)));
        assert!(app.doc.undo());
        assert_eq!(app.doc.model(), &before);
    }

    #[test]
    fn wall_keeps_its_location_line_and_top_level() {
        use creabim_core::WallTop;
        let mut app = test_app();
        let level = named(&app, "Ground Floor");
        let top = named(&app, "First Floor");
        let wall = edit(
            &mut app,
            "create_wall",
            json!({"level_id":level,
            "start":[80.,0.], "end":[84.,0.], "location":"ExteriorFace", "thickness":0.2}),
        );
        app.doc
            .edit(wall.id, "Set top", |e| {
                if let ElementKind::Wall(w) = &mut e.kind {
                    w.top = WallTop::UpToLevel {
                        level: top,
                        offset: 0.,
                    };
                }
            })
            .unwrap();
        reject(
            &mut app,
            "update_wall",
            json!({"element_id":wall.id, "base_offset":4.}),
            "high",
        );
        reject(
            &mut app,
            "update_wall",
            json!({"element_id":wall.id, "height":0.04}),
            "high",
        );
        let result = edit(
            &mut app,
            "update_wall",
            json!({"element_id":wall.id,
            "end":[86.,1.],"base_offset":0.1,"height":3.1,"thickness":0.3}),
        );
        let ElementKind::Wall(w) = result.kind else {
            panic!()
        };
        let (a, b) = walls::location_line(app.doc.model(), &w);
        assert!(a.distance(DVec2::new(80., 0.)) < 1e-9 && b.distance(DVec2::new(86., 1.)) < 1e-9);
        assert_eq!(w.thickness, 0.3);
        assert!(
            matches!(w.top, WallTop::UpToLevel {level,offset} if level==top && (offset-0.2).abs()<1e-9)
        );
        app.load_model(creabim_core::sample::layered_house());
        let layered = named(&app, "GF Wall 1");
        reject(
            &mut app,
            "update_wall",
            json!({"element_id":layered, "thickness":0.2}),
            "assembly",
        );
    }

    #[test]
    fn opening_edits_preserve_types_and_reject_invalid_combined_changes() {
        let mut app = test_app();
        app.load_model(creabim_core::sample::typed_house());
        let id = named(&app, "Front Door");
        let old = app.doc.model().get(id).unwrap().clone();
        for (args, reason) in [
            (
                json!({"element_id":id,"offset":6.6,"flip_hand":true}),
                "overlap",
            ),
            (json!({"element_id":id,"offset":0.1,"center":3.}), "either"),
            (json!({"element_id":id,"offset":-1.}), "span"),
            (json!({"element_id":id,"width":0.}), "positive"),
            (json!({"element_id":id,"sill":2.}), "height"),
            (json!({"element_id":id,"center":5.8,"width":0.6}), "join"),
        ] {
            reject(&mut app, "update_door", args, reason);
        }
        assert_eq!(app.doc.model().get(id), Some(&old));
        let door = edit(
            &mut app,
            "update_door",
            json!({"element_id":id,
            "width":1., "center":2.5, "height":2., "sill":0.1, "flip_hand":true}),
        );
        assert_eq!(door.id, id);
        let ty = door.of_type.unwrap();
        assert_eq!(ty.id, old.of_type.as_ref().unwrap().id);
        assert!(ty.overrides.contains(&creabim_core::types::Param::Width));
        assert!(matches!(door.kind, ElementKind::Opening(o)
            if o.offset==2. && o.sill==0.1 && o.height==2. && o.flip_hand));
        assert!(app.doc.undo());
        assert_eq!(app.doc.model().get(id), Some(&old));

        let hole = named(&app, "GF Duct Opening");
        reject(
            &mut app,
            "update_window",
            json!({"element_id":hole,"width":0.5}),
            "kind",
        );
        let bare = edit(
            &mut app,
            "update_opening",
            json!({"element_id":hole,"width":0.4}),
        );
        assert!(matches!(bare.kind, ElementKind::Opening(o)
            if o.kind == OpeningKind::Hole && (o.offset - 4.5).abs()<1e-9));
    }

    #[test]
    fn opening_edits_ignore_only_mutually_exclusive_alternatives() {
        let mut app = test_app();
        app.doc
            .commit(phases::start(app.doc.model(), true).unwrap())
            .unwrap();
        let (tx, [a, b]) = phases::add_question(app.doc.model(), "Facade").unwrap();
        app.doc.commit(tx).unwrap();
        let door = named(&app, "Front Door");
        let window = named(&app, "GF Window 1.2");
        for (id, option) in [(window, a), (door, b)] {
            app.doc
                .commit(phases::move_to_option(app.doc.model(), &[id], Some(option)))
                .unwrap();
        }
        app.placement = super::super::PlanPlacement::Hidden;
        app.set_option(super::super::PhaseOf::Window3d, b, true);
        let args = json!({"element_id":door, "offset":6.6});
        edit(&mut app, "update_door", args.clone());
        assert!(app.doc.undo());
        app.doc
            .commit(phases::move_to_option(app.doc.model(), &[window], Some(b)))
            .unwrap();
        reject(&mut app, "update_door", args, "overlap");
    }

    #[test]
    fn correcting_a_door_cannot_overlap_a_window_in_an_earlier_phase() {
        let mut app = test_app();
        app.doc
            .commit(phases::start(app.doc.model(), true).unwrap())
            .unwrap();
        app.placement = super::super::PlanPlacement::Hidden;
        let window = named(&app, "GF Window 1.2");
        let (tx, _) = phases::remove_from(app.doc.model(), &[window], Some(3));
        app.doc.commit(tx).unwrap();
        let args = json!({"element_id":named(&app, "Front Door"), "offset":6.6});
        reject(&mut app, "update_door", args.clone(), "overlap");

        app.alter_existing = true;
        let edited = edit(&mut app, "update_door", args);
        assert_eq!(edited.phase.built, Some(3));
    }

    #[test]
    fn repeated_edits_skip_the_previous_phases_door() {
        let mut app = test_app();
        app.doc
            .commit(phases::start(app.doc.model(), true).unwrap())
            .unwrap();
        app.placement = super::super::PlanPlacement::Hidden;
        app.alter_existing = true;
        let door = named(&app, "Front Door");
        for offset in [2.0, 2.1] {
            let edited = edit(
                &mut app,
                "update_door",
                json!({"element_id":door,"offset":offset}),
            );
            assert_eq!(edited.phase.built, Some(3));
        }
        assert!(app
            .doc
            .model()
            .iter()
            .any(|e| e.name == "Front Door" && e.phase.gone == Some(2)));
    }

    #[test]
    fn live_typed_openings_cannot_overlap_in_the_same_option() {
        use crate::app::{phasesui::PhaseOf, PlanPlacement};
        let mut app = test_app();
        app.load_model(creabim_core::sample::typed_house());
        let info = app
            .live_command("inspect_document", json!({}), None, None)
            .unwrap();
        let wall = edit(
            &mut app,
            "create_wall",
            json!({
                "level_id": info["levels"][0]["id"], "start": [80, 80], "end": [86, 80]
            }),
        );
        let args = json!({"wall_id": wall.id, "center": 2.0, "opening_type_id": info["door_types"][0]["id"]});
        let old_door = edit(&mut app, "create_door", args.clone());
        app.doc
            .commit(phases::start(app.doc.model(), true).unwrap())
            .unwrap();
        let (tx, options) = phases::add_question(app.doc.model(), "Doors").unwrap();
        app.doc.commit(tx).unwrap();
        app.placement = PlanPlacement::Hidden;
        app.set_phase(PhaseOf::Window3d, 3);
        // The wall stays protected. Only the door is taken down for replacement.
        let mut delete = |id| {
            app.live_command(
                "delete_element",
                json!({"element_id": id}),
                info["document_id"].as_str(),
                Some(app.doc.model().revision()),
            )
        };
        assert!(delete(wall.id).unwrap_err().contains("dependent"));
        assert!(delete(old_door.id).unwrap()["taken_down_id"].is_string());
        for option in options {
            app.set_option(PhaseOf::Window3d, option, true);
            let door = edit(&mut app, "create_door", args.clone());
            assert_eq!(door.phase.option, Some(option));
            let revision = app.doc.model().revision();
            let error = app
                .live_command(
                    "create_door",
                    args.clone(),
                    info["document_id"].as_str(),
                    Some(revision),
                )
                .unwrap_err();
            assert!(error.contains("overlap"));
            assert_eq!(app.doc.model().revision(), revision);
        }
    }

    #[test]
    fn live_room_outline_tags_and_edits_undo_together() {
        let mut app = test_app();
        let level = app.doc.model().levels().next().unwrap().0.id;
        let count = app.doc.model().len();
        let k = 80.;
        let args = json!({"level_id":level, "name":"Study", "number":"A01", "height":2.6,
            "boundary":[[k,k],[k,k+3.],[k+4.,k+3.],[k+4.,k]], "floor_finish":"Oak"});
        let room = edit(&mut app, "create_room", args.clone());
        let id = room.id;
        let model = app.doc.model();
        assert!(model
            .iter()
            .any(|e| matches!(&e.kind, ElementKind::Tag(t) if t.host == id)));
        let doc = app.live_document_id.clone();
        let rev = model.revision();
        let by_id = json!({"element_id":id});
        let m = app
            .live_command("measure_room", by_id.clone(), Some(&doc), Some(rev))
            .unwrap();
        assert_eq!(m["area_m2"], 12.);
        assert_eq!(m["perimeter_m"], 14.);
        assert_eq!(m["height_m"], 2.6);
        assert!(app
            .live_command("create_room", args, Some(&doc), Some(rev))
            .is_err());
        for bad in [
            by_id.clone(),
            json!({"element_id":id, "height":0}),
            json!({"element_id":id, "at":[-50,-50]}),
            json!({"element_id":id, "boundary":[[0,0],[4,4],[4,0],[0,3]]}),
            json!({"element_id":id, "boundary":[[0,0],[4,0],[0,3],[0,0]]}),
            json!({"element_id":id, "boundary":[[0,0],[1.1e9,0],[0,3]]}),
        ] {
            assert!(app
                .live_command("update_room", bad, Some(&doc), Some(rev))
                .is_err());
        }
        assert_eq!(app.doc.model().revision(), rev);
        let updated = edit(
            &mut app,
            "update_room",
            json!({"element_id":id, "name":"Office",
            "auto_height":true, "boundary":[[30,30],[34,30],[34,31],[31,31],[31,34],[30,34]]}),
        );
        assert_eq!(updated.id, id);
        assert!(
            matches!(&updated.kind, ElementKind::Room(r) if r.number == "A01"
            && r.floor_finish == "Oak" && r.height.is_none() && polygon::contains(&r.boundary,r.at))
        );
        assert_eq!(creabim_core::room::area(app.doc.model(), id), 7.);
        assert!(app
            .live_command("measure_room", by_id, Some(&doc), Some(rev))
            .is_err());
        assert!(app.doc.undo());
        assert_eq!(app.doc.model().get(id), Some(&room));
        assert!(app.doc.undo());
        assert_eq!(app.doc.model().len(), count);
    }

    #[test]
    fn live_room_measurement_follows_walls_and_deducts_shafts() {
        let mut app = test_app();
        app.load_model(creabim_core::starter::starter_house());
        let model = app.doc.model();
        let landing = model.iter().find(|e| e.name == "Landing").unwrap().id;
        let level = model.levels().next().unwrap().0.id;
        let rev = model.revision();
        let doc = app.live_document_id.clone();
        let mut measure = |args| {
            app.live_command("measure_room", args, Some(&doc), Some(rev))
                .unwrap()
        };
        let m = measure(json!({"element_id":landing}));
        assert!(
            (m["gross_area_m2"].as_f64().unwrap() - m["area_m2"].as_f64().unwrap() - 4.75).abs()
                < 1e-8
        );
        let open = measure(json!({"level_id":level, "at":[-50,-50]}));
        assert_eq!(open["enclosed"], false);
        assert!(open["area_m2"].is_null() && open["perimeter_m"].is_null());
        assert_eq!(app.doc.model().revision(), rev);
    }

    #[test]
    fn live_building_element_edits_use_native_undo() {
        let mut app = test_app();
        let info = app
            .live_command("inspect_document", json!({}), None, None)
            .unwrap();
        let level = &info["levels"][0]["id"];
        let wall = edit(
            &mut app,
            "create_wall",
            json!({"level_id": level, "start": [80.0, 80.0], "end": [86.0, 80.0]}),
        );
        let door = edit(
            &mut app,
            "create_door",
            json!({"wall_id": wall.id, "name": "MCP door", "offset": 0.7,
                   "width": 0.9, "height": 2.1, "sill": 0.0}),
        );
        let door = edit(
            &mut app,
            "update_door",
            json!({"element_id": door.id, "frame_width": 0.07, "flip_hand": true}),
        );
        assert!(matches!(door.kind, ElementKind::Opening(o)
            if o.host == wall.id && o.kind == OpeningKind::Door && o.flip_hand && o.frame.width == 0.07));

        let window = edit(
            &mut app,
            "create_window",
            json!({"wall_id": wall.id, "name": "MCP window", "offset": 3.0,
                   "width": 1.2, "height": 1.0, "sill": 0.8}),
        );
        let window = edit(
            &mut app,
            "update_window",
            json!({"element_id": window.id, "frame_depth": 0.1, "panes_across": 3}),
        );
        assert!(matches!(window.kind, ElementKind::Opening(o)
            if o.host == wall.id && o.kind == OpeningKind::Window && o.frame.depth == 0.1
                && !o.frame.grid.cells.is_empty() && o.frame.grid.cells.iter().all(|cell| cell.panes[0] == 3)));

        let slab_args = json!({"level_id": level, "boundary": [[80.0, 81.0], [85.0, 81.0],
                                                               [85.0, 86.0], [80.0, 86.0]]});
        let stale = app.live_command(
            "create_slab",
            slab_args.clone(),
            info["document_id"].as_str(),
            info["revision"].as_u64(),
        );
        assert!(stale.unwrap_err().contains("revision changed"));
        let slab = edit(&mut app, "create_slab", slab_args);
        let slab = edit(
            &mut app,
            "update_slab",
            json!({"element_id": slab.id, "thickness": 0.28, "top_offset": 0.12}),
        );
        assert!(matches!(slab.kind, ElementKind::Slab(s)
            if (s.thickness - 0.28).abs() < 1e-9 && s.top_offset == 0.12));

        let stair = edit(
            &mut app,
            "create_stair",
            json!({"level_id": level, "start": [88.0, 81.0], "toward": [88.0, 87.0]}),
        );
        let stair = edit(
            &mut app,
            "update_stair",
            json!({"element_id": stair.id, "width": 1.35}),
        );
        assert!(matches!(stair.kind, ElementKind::Stair(s) if s.width == 1.35));
        let side = memberstool::stair_side_railing(app.doc.model(), stair.id, true).unwrap();
        refuse(
            &mut app,
            "update_railing",
            json!({"element_id":side, "height":1.2,
            "path":[[0,0],[1,0]]}),
            "stair",
        );
        let hosted = edit(
            &mut app,
            "update_railing",
            json!({"element_id":side,"height":1.2}),
        );
        assert!(
            matches!(hosted.kind, ElementKind::Railing(r) if r.stair.is_some() && r.height == 1.2)
        );

        let railing = edit(
            &mut app,
            "create_railing",
            json!({"level_id": level, "path": [[80.0, 86.0], [85.0, 86.0], [85.0, 81.0]]}),
        );
        let updated = edit(
            &mut app,
            "update_railing",
            json!({"element_id": railing.id, "height": 1.1}),
        );
        assert!(matches!(updated.kind, ElementKind::Railing(r) if r.height == 1.1));
        assert!(app.doc.undo());
        assert_eq!(app.doc.model().get(railing.id), Some(&railing));
    }

    fn refuse(app: &mut CreaBimApp, command: &str, args: Value, reason: &str) {
        let doc = app.live_document_id.clone();
        let revision = app.doc.model().revision();
        let steps = app.doc.undo_steps().len();
        let error = app
            .live_command(command, args, Some(&doc), Some(revision))
            .unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert_eq!(app.doc.model().revision(), revision);
        assert_eq!(app.doc.undo_steps().len(), steps);
    }

    #[test]
    fn slab_checks_the_complete_outline_before_one_undoable_edit() {
        let mut app = test_app();
        let level = app.doc.model().levels().next().unwrap().0.id;
        let slab = edit(
            &mut app,
            "create_slab",
            json!({"level_id":level,
            "boundary":[[80,80],[84,80],[84,84],[80,84]]}),
        );
        let shaft = outline::shaft_from_outline(
            app.doc.model(),
            level,
            polygon::rectangle(DVec2::new(83., 82.5), DVec2::new(84., 83.5)),
        );
        app.doc
            .commit(Transaction::new("Shaft").insert(shaft))
            .unwrap();
        let hole = json!([[81, 81], [82, 81], [82, 82], [81, 82]]);
        let changed = edit(
            &mut app,
            "update_slab",
            json!({"element_id":slab.id,
                "boundary":[[80,80],[80,84],[85,84],[85,80]], "holes":[hole], "thickness":0.22,
                "top_offset":0.1}),
        );
        assert!(matches!(&changed.kind, ElementKind::Slab(s)
            if polygon::signed_area2(&s.boundary) == 40. && s.area() == 19. && s.thickness == 0.22));
        refuse(
            &mut app,
            "update_slab",
            json!({"element_id":slab.id, "top_offset":1.,
                "boundary":[[84.5,80],[85,80],[85,84],[84.5,84]]}),
            "outside",
        );
        for (holes, reason) in [
            (json!([[[81, 81], [82, 81]]]), "3 corners"),
            (json!([[[83.2, 83], [83.8, 83], [83.8, 83.3]]]), "overlap"),
            (
                json!([hole, [[81.5, 81.5], [83, 81.5], [83, 83]]]),
                "overlap",
            ),
            (json!([hole, [[82, 82], [83, 82], [83, 83]]]), "distinct"),
        ] {
            refuse(
                &mut app,
                "update_slab",
                json!({"element_id":slab.id,"holes":holes}),
                reason,
            );
        }
        assert_eq!(app.doc.model().get(slab.id), Some(&changed));
        let cleared = edit(
            &mut app,
            "update_slab",
            json!({"element_id":slab.id, "holes":[]}),
        );
        assert!(matches!(cleared.kind, ElementKind::Slab(s) if s.holes.is_empty()));
        assert!(app.doc.undo());
        assert_eq!(app.doc.model().get(slab.id), Some(&changed));
        assert!(app.doc.undo());
        assert_eq!(app.doc.model().get(slab.id), Some(&slab));
    }

    #[test]
    fn railing_paths_keep_elevations_and_check_the_existing_post_spacing() {
        let mut app = test_app();
        let level = app.doc.model().levels().next().unwrap().0.id;
        for path in [
            json!([[0, 0], [2, 2], [0, 2], [2, 0]]),
            json!((0..=1000).map(|x| [x, 0]).collect::<Vec<_>>()),
        ] {
            refuse(
                &mut app,
                "create_railing",
                json!({"level_id":level, "path":path}),
                "path",
            );
        }
        let rail = edit(
            &mut app,
            "create_railing",
            json!({"level_id":level,"path":[[0,0],[2,0]]}),
        );
        let id = rail.id;
        let closed = edit(
            &mut app,
            "update_railing",
            json!({"element_id":id,
            "path":[[0,0],[2,0],[2,2],[0,0]], "height":1.2}),
        );
        assert!(matches!(closed.kind, ElementKind::Railing(r) if r.path.len()==4 && r.height==1.2));
        assert!(app.doc.undo());
        assert_eq!(app.doc.model().get(id), Some(&rail));
        app.doc
            .edit(id, "Slope", |e| {
                if let ElementKind::Railing(r) = &mut e.kind {
                    r.path[1].z = 0.4;
                    r.post_spacing = 0.2;
                }
            })
            .unwrap();
        for (path, reason) in [
            (json!([[0, 0], [2, 2], [0, 2], [2, 0]]), "path"),
            (json!([[0, 0], [2, 0], [2, 2], [0, 0], [2, 0]]), "path"),
            (json!([[0, 0], [2100, 0]]), "posts"),
            (json!([[0, 0], [2, 0], [3, 0]]), "sloping"),
        ] {
            refuse(
                &mut app,
                "update_railing",
                json!({"element_id":id, "path":path, "height":1.2}),
                reason,
            );
        }
        let moved = edit(
            &mut app,
            "update_railing",
            json!({"element_id":id,"path":[[0,1],[3,1]]}),
        );
        assert!(
            matches!(moved.kind, ElementKind::Railing(r) if r.path[1].to_array() == [3.,1.,0.4])
        );
    }
}
