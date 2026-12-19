use super::{phasesui::PhaseOf, CreaBimApp, PlanPlacement};
use crate::areas::Shows;
use crate::planview::{self, PlanState};
use creabim_core::{ElementId, ElementKind, LocationLine, TypeCategory};
use eframe::egui;
use glam::DVec2;
use serde::Deserialize;
use serde_json::{json, Value};

#[path = "live_checks.rs"]
mod live_checks;
#[path = "live_openings.rs"]
mod live_openings;
#[path = "live_rooms.rs"]
mod live_rooms;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WallRequest {
    level_id: ElementId,
    start: [f64; 2],
    end: [f64; 2],
    wall_type_id: Option<ElementId>,
    thickness: Option<f64>,
    location: Option<LocationLine>,
}

#[path = "live_edit.rs"]
mod live_edit;

#[path = "live_query.rs"]
mod live_query;

impl CreaBimApp {
    pub(super) fn track_live_pane(&mut self, ui: &egui::Ui, rect: egui::Rect, plan: bool) {
        let activated = match self.placement {
            PlanPlacement::Docked if plan => self.plan.pane_now == Some(self.areas.focus),
            PlanPlacement::Docked => self.model_in_front(),
            PlanPlacement::Overlay => {
                ui.rect_contains_pointer(rect) && ui.input(|i| i.pointer.any_pressed())
            }
            PlanPlacement::Window => ui.input(|i| i.viewport().focused == Some(true)),
            PlanPlacement::Hidden => true,
        };
        if activated {
            self.live_plan_active = plan;
        }
    }

    fn live_pane(&self) -> Option<Shows> {
        let pane = match self.placement {
            PlanPlacement::Docked => self.areas.root.areas().get(self.areas.focus).copied(),
            PlanPlacement::Overlay | PlanPlacement::Window if self.live_plan_active => {
                Some(Shows::Current)
            }
            _ => Some(Shows::Model),
        };
        match pane {
            Some(Shows::Current) => self.active_view.map(Shows::View),
            _ => pane,
        }
    }

    fn use_active_wall_phase(&mut self) -> Result<(), String> {
        if creabim_core::phases::list(self.doc.model()).is_empty() {
            return Ok(());
        }
        let view = match self.live_pane() {
            Some(Shows::Model) => {
                self.work_in_phase(PhaseOf::Window3d);
                return Ok(());
            }
            Some(Shows::View(id)) => Some(id),
            _ => None,
        };
        let view = view
            .filter(|id| self.view(*id).is_some())
            .ok_or("Activate a model view in CreaBIM to choose the editing phase")?;
        // A docked area can show the same drawing at a phase of its own.
        if self.placement == PlanPlacement::Docked {
            crate::phaselens::set_lens(self.area_phase(self.areas.focus).map(|p| (view, p)));
        }
        self.work_in_phase(PhaseOf::View(view));
        crate::phaselens::set_lens(None);
        Ok(())
    }

    fn guard_live_revision(
        &self,
        document_id: Option<&str>,
        expected_revision: Option<u64>,
    ) -> Result<(), String> {
        if document_id != Some(self.live_document_id.as_str()) {
            return Err("The active document changed; inspect it before editing".into());
        }
        if expected_revision != Some(self.doc.model().revision()) {
            return Err("The document revision changed; inspect it before editing".into());
        }
        Ok(())
    }

    fn guard_live_edit(
        &self,
        document_id: Option<&str>,
        expected_revision: Option<u64>,
    ) -> Result<(), String> {
        self.guard_live_revision(document_id, expected_revision)?;
        if self.close_ask
            || self.save_as_dialog.is_some()
            || self.plan.has_input()
            || self.plan.busy()
            || self.plan.gripping()
            || self.plan.grips.busy()
            || self.plan.edit.is_some()
            || self.plan.point_pick
            || self.plan.calibrate.is_some()
            || self.plan.align_ref.is_some()
            || !self.plan.parts.path.is_empty()
            || self.handle_drag.is_some()
            || self.pending_3d.is_some()
            || self.beam_face.is_some()
            || self.plane_pick.is_some()
            || self.guide_from.is_some()
            || self.box_armed
            || self.split.is_some()
            || self.crop_pick.is_some()
        {
            return Err("Finish the current operation in CreaBIM before editing".into());
        }
        Ok(())
    }

    pub(super) fn poll_live_mcp(&mut self, ctx: &egui::Context) {
        let Some(request) = self
            .live_bridge
            .as_ref()
            .and_then(|bridge| bridge.try_recv())
        else {
            return;
        };
        let interacting = || {
            ctx.input(|i| {
                i.pointer.any_down() || i.pointer.any_released() || i.viewport().close_requested()
            }) || ctx.egui_wants_keyboard_input()
                || !self.shell.keys.is_empty()
                || self.shell.web.as_ref().is_some_and(|web| web.has_pending())
        };
        let read_only = matches!(
            request.command.as_str(),
            "inspect_document" | "get_element" | "measure_room" | "check_model"
        ) || live_query::handles(&request.command);
        let result = if !read_only && interacting() {
            Err("Finish the current interaction in CreaBIM before editing".into())
        } else {
            self.live_command(
                &request.command,
                request.args,
                request.document_id.as_deref(),
                request.expected_revision,
            )
        };
        let response = match result {
            Ok(result) => {
                ctx.request_repaint();
                json!({"ok": true, "result": result})
            }
            Err(error) => json!({"ok": false, "error": error}),
        };
        let _ = request.respond.send(response);
    }

    fn live_command(
        &mut self,
        command: &str,
        args: Value,
        document_id: Option<&str>,
        expected_revision: Option<u64>,
    ) -> Result<Value, String> {
        if live_query::handles(command) {
            if command != "get_context" {
                self.guard_live_revision(document_id, expected_revision)?;
            }
            return self.live_query(command, args);
        }
        if let Some(edit) = live_openings::operation(command) {
            self.guard_live_edit(document_id, expected_revision)?;
            self.use_active_wall_phase()?;
            let id = edit(self, args)?;
            self.drop_stale_selection();
            self.status = format!("MCP: {command}");
            let model = self.doc.model();
            return Ok(json!({
                "id": id, "element": model.get(id), "document_id": self.live_document_id,
                "revision": model.revision(),
            }));
        }

        let model = self.doc.model();
        if live_structure::handles(command) {
            self.guard_live_edit(document_id, expected_revision)?;
            self.use_active_wall_phase()?;
            let mut result = live_structure::execute(&mut self.doc, command, args)?;
            result["document_id"] = json!(self.live_document_id);
            result["revision"] = json!(self.doc.model().revision());
            return Ok(result);
        }
        if matches!(command, "measure_room" | "check_model") {
            self.guard_live_revision(document_id, expected_revision)?;
            let mut result = if command == "measure_room" {
                live_rooms::measure(model, args)?
            } else {
                live_edit::check_model(model, args)?
            };
            result["document_id"] = json!(self.live_document_id);
            result["revision"] = json!(model.revision());
            return Ok(result);
        }
        if command == "inspect_document" {
            let mut levels = Vec::new();
            let mut wall_types = Vec::new();
            let mut door_types = Vec::new();
            let mut window_types = Vec::new();
            for element in model.iter() {
                match &element.kind {
                    ElementKind::Level(_) => {
                        levels.push(json!({"id": element.id, "name": element.name}))
                    }
                    ElementKind::ElementType(t) if t.category() == TypeCategory::Wall => {
                        wall_types.push(json!({"id": element.id, "name": element.name}));
                    }
                    ElementKind::ElementType(t) if t.category() == TypeCategory::Door => {
                        door_types.push(json!({"id": element.id, "name": element.name}));
                    }
                    ElementKind::ElementType(t) if t.category() == TypeCategory::Window => {
                        window_types.push(json!({"id": element.id, "name": element.name}));
                    }
                    _ => {}
                }
            }
            return Ok(
                json!({"document_id": self.live_document_id, "revision": model.revision(),
                "door_types": door_types, "window_types": window_types,
                "project_path": self.path, "levels": levels, "wall_types": wall_types}),
            )
            .and_then(|mut result| {
                let fields = result.as_object_mut().ok_or("Invalid inspection result")?;
                fields.extend(live_edit::inspect_page(&self.doc, args)?);
                Ok(result)
            });
        }
        if matches!(
            command,
            "get_element" | "move_element" | "delete_element" | "undo"
        ) {
            if command == "get_element" {
                if document_id != Some(self.live_document_id.as_str()) {
                    return Err("The active document changed; inspect it before continuing".into());
                }
            } else {
                self.guard_live_edit(document_id, expected_revision)?;
                if command != "undo" {
                    self.use_active_wall_phase()?;
                }
            }
            let mut result = live_edit::execute(&mut self.doc, command, args)?;
            if command != "get_element" {
                self.drop_stale_selection();
                self.status = format!("MCP: {command}");
            }
            let result_fields = result.as_object_mut().ok_or("Invalid command result")?;
            result_fields.extend([
                ("document_id".into(), json!(self.live_document_id)),
                ("revision".into(), json!(self.doc.model().revision())),
                ("project_path".into(), json!(self.path)),
                ("unsaved".into(), json!(self.unsaved())),
            ]);
            return Ok(result);
        }
        if command != "create_wall" {
            return Err("Unknown live MCP command".into());
        }
        self.guard_live_edit(document_id, expected_revision)?;

        let wall: WallRequest = serde_json::from_value(args).map_err(|e| e.to_string())?;
        if model.level(wall.level_id).is_none() {
            return Err("Choose a level from live_inspect".into());
        }
        let start = DVec2::from_array(wall.start);
        let end = DVec2::from_array(wall.end);
        if !wall
            .start
            .into_iter()
            .chain(wall.end)
            .all(|x| x.abs() <= 1e9)
            || start.distance(end) <= 0.05
        {
            return Err("Wall coordinates must be finite and within ±1e9 m, with a length greater than 0.05 m".into());
        }
        let mut state = PlanState::default();
        if let Some(id) = wall.wall_type_id {
            if wall.thickness.is_some() || wall.location.is_some() {
                return Err("A typed wall uses its type's thickness and location line".into());
            }
            if !matches!(model.get(id).map(|e| &e.kind), Some(ElementKind::ElementType(t)) if t.category() == TypeCategory::Wall)
            {
                return Err("Choose a wall type from live_inspect".into());
            }
            state.types.insert(TypeCategory::Wall, id);
        } else {
            if let Some(thickness) = wall.thickness {
                if !(0.0 < thickness && thickness <= 1e9) {
                    return Err("Wall thickness must be positive and within 1e9 m".into());
                }
                state.wall_thickness = thickness;
            }
            state.wall_location = wall.location.unwrap_or_default();
            if !LocationLine::ALL.contains(&state.wall_location) {
                return Err("An untyped wall has no layer boundaries".into());
            }
        }
        self.use_active_wall_phase()?;
        let id = planview::create_straight_wall(&mut self.doc, wall.level_id, &state, start, end)
            .map_err(|e| e.to_string())?;
        let model = self.doc.model();
        Ok(
            json!({"id": id, "element": model.get(id), "document_id": self.live_document_id,
            "revision": model.revision()}),
        )
    }
}

#[path = "live_structure.rs"]
mod live_structure;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_app;
    use crate::{planview::Tool, selection::Selection};
    use creabim_core::Element;

    fn create_live_wall(app: &mut CreaBimApp) -> Result<Element, String> {
        let inspect = app.live_command("inspect_document", json!({}), None, None)?;
        let args = json!({"level_id": inspect["levels"][0]["id"], "start": [0, 0], "end": [4, 0]});
        let reply = app.live_command(
            "create_wall",
            args,
            inspect["document_id"].as_str(),
            inspect["revision"].as_u64(),
        )?;
        Ok(serde_json::from_value(reply["element"].clone()).unwrap())
    }

    #[test]
    fn live_delete_preserves_earlier_phases_and_other_options() {
        use creabim_core::phases::{self, Status};

        let mut app = test_app();
        let wall = create_live_wall(&mut app).unwrap();
        app.doc
            .commit(phases::start(app.doc.model(), true).unwrap())
            .unwrap();
        let (tx, [a, b]) = phases::add_question(app.doc.model(), "Extension").unwrap();
        app.doc.commit(tx).unwrap();
        app.placement = PlanPlacement::Hidden;
        app.set_phase(PhaseOf::Window3d, 3);
        for in_option in [false, true] {
            app.set_option(PhaseOf::Window3d, b, in_option);
            let doc = app.live_document_id.clone();
            let reply = app
                .live_command(
                    "delete_element",
                    json!({"element_id": wall.id}),
                    Some(&doc),
                    Some(app.doc.model().revision()),
                )
                .unwrap();
            let status = |phase, option| {
                phases::statuses(app.doc.model(), Some(phase), &[option], &[])[&wall.id]
            };
            assert_eq!(status(1, b), Status::New);
            assert_eq!(status(2, b), Status::TakenDown);
            assert_eq!(status(3, b), Status::Absent);
            assert_eq!(status(3, a) == Status::Existing, in_option);
            assert_eq!(reply["taken_down_id"], json!(wall.id));
            assert!(app.doc.undo());
            assert_eq!(app.doc.model().get(wall.id), Some(&wall));
        }
    }

    #[test]
    fn live_checks_page_unsaved_issues_without_changing_the_model_or_selection() {
        let mut app = test_app();
        let wall = create_live_wall(&mut app).unwrap();
        let copy = Element::new("Copy", wall.kind);
        let id = copy.id;
        app.doc
            .commit(creabim_core::Transaction::new("Copy").insert(copy))
            .unwrap();
        app.selection.only(id);
        let doc = app.live_document_id.clone();
        let rev = app.doc.model().revision();
        let steps = app.doc.undo_steps().len();
        let mut check = |args| app.live_command("check_model", args, Some(&doc), Some(rev));
        let all = check(json!({})).unwrap();
        assert_eq!(all["document_id"], doc);
        assert_eq!(all["revision"], rev);
        let issues = all["issues"].as_array().unwrap();
        assert!(issues.len() >= 2);
        assert_eq!(all["matched_count"], issues.len());
        let copies = check(json!({"kind": "stacked_copy"})).unwrap();
        assert_eq!(
            copies["issues"],
            json!([{"kind": "stacked_copy", "element_ids": [id]}])
        );
        let overlaps = check(json!({"kind": "overlapping_walls"})).unwrap();
        assert!(overlaps["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["element_ids"] == json!([wall.id, id])));
        let clear = check(json!({"kind": "blocked_opening", "limit": 200})).unwrap();
        assert_eq!(clear["issues"], json!([]));
        assert_eq!(clear["matched_count"], 0);
        for (offset, issue) in issues.iter().enumerate() {
            let page = check(json!({"offset": offset, "limit": 1})).unwrap();
            assert_eq!(page["matched_count"], all["matched_count"]);
            assert_eq!(page["issues"], json!([issue]));
        }
        for bad in [
            json!({"kind": "typo"}),
            json!({"limit": 0}),
            json!({"limit": 201}),
            json!({"offset": -1}),
        ] {
            assert!(check(bad).is_err());
        }
        for (document, revision) in [(doc.as_str(), rev - 1), ("other", rev)] {
            assert!(app
                .live_command("check_model", json!({}), Some(document), Some(revision))
                .is_err());
        }
        assert_eq!(app.doc.model().revision(), rev);
        assert_eq!(app.doc.undo_steps().len(), steps);
        assert_eq!(app.selection.all(), [id]);
    }

    #[test]
    fn live_wall_uses_the_active_views_phase() {
        use crate::areas::Node;

        let mut app = test_app();
        let tx = creabim_core::phases::start(app.doc.model(), true).unwrap();
        app.doc.commit(tx).unwrap();
        let plan = app.active_view.unwrap();
        app.set_phase(PhaseOf::Window3d, 3); // Proposed
        app.set_phase(PhaseOf::View(plan), 2); // Demolition
        app.placement = PlanPlacement::Overlay;
        // The 3D view is active, but the inset plan paints last.
        app.work_in_phase(PhaseOf::Window3d);
        app.work_in_phase(PhaseOf::View(plan));
        assert_eq!(create_live_wall(&mut app).unwrap().phase.built, Some(3));
        assert!(app.doc.undo());
        let ctx = egui::Context::default();
        let click = egui::Event::PointerButton {
            pos: egui::pos2(20.0, 20.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        };
        let mut frame = ctx.run_ui(
            egui::RawInput {
                events: vec![click],
                ..Default::default()
            },
            |ui| {
                app.track_live_pane(ui, ui.max_rect(), false);
                app.track_live_pane(
                    ui,
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(50.0, 50.0)),
                    true,
                );
            },
        );
        frame.textures_delta.clear();
        assert_eq!(create_live_wall(&mut app).unwrap().phase.built, Some(2));
        assert!(app.doc.undo());

        // Two docked areas show the same plan. Only the first overrides its phase.
        app.placement = PlanPlacement::Docked;
        app.areas.root = Node::split(
            true,
            0.5,
            Node::Area(Shows::View(plan)),
            Node::Area(Shows::View(plan)),
        );
        app.set_area_phase(0, Some(3));
        for (focus, expected) in [(0, 3), (1, 2)] {
            app.areas.focus = focus;
            assert_eq!(
                create_live_wall(&mut app).unwrap().phase.built,
                Some(expected)
            );
            assert!(app.doc.undo());
        }
        app.areas.root = Node::Area(Shows::Notes);
        app.areas.focus = 0;
        let revision = app.doc.model().revision();
        assert!(create_live_wall(&mut app).is_err());
        assert_eq!(app.doc.model().revision(), revision);
    }

    #[test]
    fn live_wall_matches_native_wall_and_undo() {
        for typed in [true, false] {
            let mut app = CreaBimApp::blank(None);
            app.load_model(creabim_core::sample::typed_house());
            let snapshot = app
                .live_command("inspect_document", json!({}), None, None)
                .unwrap();
            let level: ElementId =
                serde_json::from_value(snapshot["levels"][0]["id"].clone()).unwrap();
            let wall_type: ElementId =
                serde_json::from_value(snapshot["wall_types"][0]["id"].clone()).unwrap();
            let document_id = snapshot["document_id"].as_str().unwrap();
            let old_revision = snapshot["revision"].as_u64().unwrap();
            let start = DVec2::new(40.0, 40.0);
            let end = DVec2::new(44.0, 40.0);
            let original = app.doc.model().clone();
            let mut state = PlanState::default();
            let mut args =
                json!({"level_id": level, "start": start.to_array(), "end": end.to_array()});
            if typed {
                state.types.insert(TypeCategory::Wall, wall_type);
                args["wall_type_id"] = json!(wall_type);
            } else {
                state.wall_thickness = 0.25;
                state.wall_location = LocationLine::ExteriorFace;
                args["thickness"] = json!(0.25);
                args["location"] = json!(LocationLine::ExteriorFace);
            }
            let mut selection = Selection::default();
            for point in [start, end] {
                planview::plan_tool(
                    &mut app.doc,
                    level,
                    Tool::Wall,
                    point,
                    &mut state,
                    &mut selection,
                )
                .unwrap();
            }
            let native_id = app
                .doc
                .model()
                .iter()
                .find(|e| original.get(e.id).is_none())
                .unwrap()
                .id;
            let native = app.doc.model().get(native_id).unwrap().clone();
            let edited = app.doc.model().clone();
            let before_stale = app.doc.undo_steps().len();
            let error = app
                .live_command(
                    "create_wall",
                    args.clone(),
                    Some(document_id),
                    Some(old_revision),
                )
                .unwrap_err();
            assert!(error.contains("revision changed"));
            assert_eq!(&edited, app.doc.model());
            assert_eq!(before_stale, app.doc.undo_steps().len());
            assert_eq!(app.doc.undo_label(), Some("Draw wall"));
            assert!(app.doc.undo());
            assert_eq!(&original, app.doc.model());

            let revision = app.doc.model().revision();
            app.plan.guide_edge = Some((start, end));
            let error = app
                .live_command(
                    "create_wall",
                    args.clone(),
                    Some(document_id),
                    Some(revision),
                )
                .unwrap_err();
            assert!(error.contains("current operation"));
            assert_eq!(&original, app.doc.model());
            assert_eq!(revision, app.doc.model().revision());
            app.plan.guide_edge = None;
            let reply = app
                .live_command("create_wall", args, Some(document_id), Some(revision))
                .unwrap();
            let mut live: Element = serde_json::from_value(reply["element"].clone()).unwrap();
            assert_ne!(native.id, live.id);
            live.id = native.id;
            assert_eq!(live, native);
            assert_eq!(app.doc.undo_label(), Some("Draw wall"));
            assert!(app.doc.undo());
            assert_eq!(&original, app.doc.model());
        }
    }
}
