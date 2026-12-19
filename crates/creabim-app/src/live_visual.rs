//! Temporary changes to the active window. None of these edit the document.

use super::{planview, CreaBimApp, ElementId, PlanPlacement, Shows};
use eframe::egui;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Targets {
    element_ids: Vec<ElementId>,
    mode: Option<String>,
}

impl CreaBimApp {
    pub(super) fn live_visual(&mut self, command: &str, args: Value) -> Result<Value, String> {
        let mut result =
            json!({"document_id": self.live_document_id, "revision": self.doc.model().revision()});
        if command == "clear_isolation" {
            if args != json!({}) {
                return Err("clear_isolation takes no arguments".into());
            }
            result["restored"] = json!(self.restore_live_isolation());
            return Ok(result);
        }

        let Targets {
            element_ids: ids,
            mode,
        } = serde_json::from_value(args).map_err(|e| e.to_string())?;
        if command != "set_selection" && mode.is_some() {
            return Err("Only set_selection accepts a mode".into());
        }
        let mode = mode.as_deref().unwrap_or("replace");
        if ids.len() > 200 || (ids.is_empty() && command != "highlight_elements" && mode != "clear")
        {
            return Err("Supply 1 to 200 element IDs".into());
        }
        let selecting = command == "set_selection" && matches!(mode, "replace" | "add");
        let mut targets = HashSet::with_capacity(ids.len());
        for &id in &ids {
            let Some(e) = self.doc.model().get(id) else {
                return Err(format!("Missing element ID: {id}"));
            };
            if !targets.insert(id) {
                return Err(format!("Repeated element ID: {id}"));
            }
            if selecting && !self.is_selectable(e) {
                return Err(format!("Element cannot be selected: {id}"));
            }
        }
        match command {
            "set_selection" => {
                match mode {
                    "replace" | "add" => self.selection.extend(ids, mode == "add"),
                    "remove" => self.selection.retain(|id| !targets.contains(&id)),
                    "clear" if ids.is_empty() => self.selection.clear(),
                    "clear" => return Err("Omit element IDs when clearing the selection".into()),
                    _ => return Err("Choose replace, add, remove or clear".into()),
                }
                self.face = None;
                result["selection_count"] = json!(self.selection.len());
                result["active_element_id"] = json!(self.selection.active);
            }
            "zoom_to_elements" => {
                result["framed_count"] = json!(self.zoom_live_targets(&targets)?);
            }
            "highlight_elements" => {
                self.plan.live_highlight =
                    (!ids.is_empty()).then(|| (Instant::now() + Duration::from_secs(5), targets));
                self.selection_key = None;
                result["highlighted_count"] = json!(ids.len());
            }
            "isolate_elements" => {
                if self.before_live_isolation.is_none() {
                    self.before_live_isolation = Some(std::mem::take(&mut self.hidden));
                }
                self.isolate_ids(&targets);
                result["hidden_count"] = json!(self.hidden.len());
            }
            _ => unreachable!(),
        }
        Ok(result)
    }

    pub(in crate::app) fn restore_live_isolation(&mut self) -> bool {
        let Some(hidden) = self.before_live_isolation.take() else {
            return false;
        };
        self.hidden = hidden;
        self.hidden_rev += 1;
        self.status = "Restored visibility before isolation.".into();
        true
    }

    pub(super) fn tick_live_highlight(&mut self, ctx: &egui::Context) {
        if let Some((until, _)) = &self.plan.live_highlight {
            if let Some(left) = until.checked_duration_since(Instant::now()) {
                ctx.request_repaint_after(left);
            } else {
                self.plan.live_highlight = None;
                self.selection_key = None;
            }
        }
    }

    fn zoom_live_targets(&mut self, ids: &HashSet<ElementId>) -> Result<usize, String> {
        let mut visible = HashSet::new();
        let mut include = |id| {
            if !ids.contains(&id) {
                return false;
            }
            visible.insert(id);
            true
        };
        let not_shown = "None of these elements are shown in the focused view";
        match self.live_pane() {
            Some(Shows::Model) => {
                let current = (self.geometry_revision(), self.hidden_rev);
                if self.geometry_key.as_ref().map(|key| key.0) != Some(current) {
                    return Err("The 3D view is updating. Try again when it is ready.".into());
                }
                let (lo, hi) = self.scene_bounds(include).ok_or(not_shown)?;
                self.camera.frame(lo, hi, self.aspect);
            }
            Some(Shows::View(view))
                if self.view(view).is_some_and(|v| {
                    !matches!(v.kind, creabim_core::ViewKind::Schedule { .. })
                }) =>
            {
                let rect = self.rect_2d.ok_or("The drawing is not visible")?;
                let area = (self.placement == PlanPlacement::Docked).then_some(self.areas.focus);
                let phase = area.and_then(|i| self.area_phase(i));
                crate::phaselens::set_lens(phase.map(|p| (view, p)));
                let drawing = self.drawing(view);
                crate::phaselens::set_lens(None);
                let mut drawing = drawing.ok_or(not_shown)?;
                self.filter_drawing(&mut drawing);
                drawing.items.retain(|item| include(item.id()));
                if drawing.items.is_empty() {
                    return Err(not_shown.into());
                }
                let camera = planview::fit(&drawing, rect);
                if let Some(i) = area.filter(|i| !self.plan.linked_areas.contains(i)) {
                    self.plan.area_cameras.insert((i, view), camera);
                } else {
                    self.plan.cameras.insert(view, camera);
                }
            }
            _ => return Err("Focus a drawing or the 3D model to zoom".into()),
        }
        Ok(visible.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_app;
    use crate::areas::Node;
    use creabim_core::ElementKind;

    fn call(app: &mut CreaBimApp, command: &str, args: Value) -> Result<Value, String> {
        let doc = app.live_document_id.clone();
        app.live_command(command, args, Some(&doc), Some(app.doc.model().revision()))
    }

    #[test]
    fn selection_changes_are_guarded_and_atomic() {
        let mut app = test_app();
        app.load_model(creabim_core::starter::starter_house());
        let ids = app.selectable_ids();
        let (a, b) = (ids[0], ids[1]);
        let select = "set_selection";
        let args = json!({"element_ids":[a]});
        let doc = app.live_document_id.clone();
        let rev = app.doc.model().revision();
        assert!(app
            .live_command(select, args.clone(), Some("wrong"), Some(rev))
            .is_err());
        assert!(app
            .live_command(select, args.clone(), Some(&doc), Some(rev + 1))
            .is_err());
        app.box_armed = true;
        assert!(call(&mut app, select, args.clone()).is_err());
        assert!(app.selection.is_empty());
        app.box_armed = false;
        call(&mut app, select, json!({"element_ids":ids[..200]})).unwrap();
        assert_eq!(app.selection.len(), 200);
        app.face = Some(1);
        assert_eq!(
            call(&mut app, select, args).unwrap()["active_element_id"],
            json!(a)
        );
        assert!(app.face.is_none());
        let level = app.doc.model().levels().next().unwrap().0.id;
        let view = app.active_view.unwrap();
        for invalid in [
            json!([]),
            json!([a, b, b]),
            json!([b, ElementId::new()]),
            json!([b, level]),
            json!([b, view]),
            json!(ids[..201]),
        ] {
            assert!(call(&mut app, select, json!({"element_ids":invalid})).is_err());
            assert_eq!(app.selection.all(), [a]);
        }
        app.hidden.insert(b);
        assert!(call(&mut app, select, json!({"element_ids":[b],"mode":"add"})).is_err());
        assert_eq!(app.selection.all(), [a]);
        app.hidden.clear();
        call(&mut app, select, json!({"element_ids":[a,b],"mode":"add"})).unwrap();
        assert_eq!(app.selection.len(), 2);
        call(&mut app, select, json!({"element_ids":[a],"mode":"remove"})).unwrap();
        assert_eq!(app.selection.all(), [b]);
        call(&mut app, select, json!({"element_ids":[],"mode":"clear"})).unwrap();
        assert!(app.selection.is_empty());
        assert_eq!(app.doc.model().revision(), rev);
        assert!(app.doc.undo_steps().is_empty());
    }

    #[test]
    fn zoom_fits_the_focused_drawing_or_model_without_selecting() {
        let mut app = test_app();
        let plan = app.active_view.unwrap();
        let wall = app
            .drawing(plan)
            .unwrap()
            .items
            .iter()
            .map(|i| i.id())
            .find(|id| {
                matches!(
                    app.doc.model().get(*id).map(|e| &e.kind),
                    Some(ElementKind::Wall(_))
                )
            })
            .unwrap();
        let args = json!({"element_ids":[wall,plan]});
        app.placement = PlanPlacement::Docked;
        app.areas.root = Node::Area(Shows::View(plan));
        app.areas.focus = 0;
        app.rect_2d = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(800., 600.),
        ));
        let before = app.camera.target;
        let zoom = "zoom_to_elements";
        assert_eq!(
            call(&mut app, zoom, args.clone()).unwrap()["framed_count"],
            1
        );
        assert!(app.plan.area_cameras.contains_key(&(0, plan)));
        assert_eq!(app.camera.target, before);
        app.hidden.insert(wall);
        assert!(call(&mut app, zoom, args.clone()).is_err());
        app.hidden.clear();
        app.areas.root = Node::Area(Shows::Model);
        app.scene = (*creabim_geom::shared_scene(app.doc.model())).clone();
        assert!(call(&mut app, zoom, args.clone()).is_err());
        app.geometry_key = Some(app.geometry_key_at(app.geometry_revision()));
        assert_eq!(call(&mut app, zoom, args).unwrap()["framed_count"], 1);
        assert_ne!(app.camera.target, before);
        assert!(app.selection.is_empty());
    }

    #[test]
    fn temporary_effects_preserve_selection_visibility_and_history() {
        let mut app = test_app();
        let original = app.doc.model().clone();
        let opening = original
            .iter()
            .find_map(|e| match &e.kind {
                ElementKind::Opening(o) => Some((e.id, o.host)),
                _ => None,
            })
            .unwrap();
        let (id, host) = opening;
        app.selection.only(host);
        app.hidden.insert(id);
        let args = json!({"element_ids":[id]});
        call(&mut app, "highlight_elements", args.clone()).unwrap();
        assert!(app.plan.draw_selected(&app.selection, id));
        app.plan.live_highlight.as_mut().unwrap().0 = Instant::now() - Duration::from_secs(1);
        app.tick_live_highlight(&egui::Context::default());
        assert!(!app.plan.draw_selected(&app.selection, id));
        for target in [host, id] {
            call(
                &mut app,
                "isolate_elements",
                json!({"element_ids":[target]}),
            )
            .unwrap();
            assert!(!app.hidden.contains(&host) && !app.hidden.contains(&id));
            assert!(!app.hidden.is_empty());
        }
        for expected in [true, false] {
            assert_eq!(
                call(&mut app, "clear_isolation", json!({})).unwrap()["restored"],
                expected
            );
            assert_eq!(app.hidden, HashSet::from([id]));
        }
        assert_eq!(app.selection.all(), [host]);
        assert_eq!(app.doc.model(), &original);
        assert!(app.doc.undo_steps().is_empty());
        call(&mut app, "isolate_elements", args.clone()).unwrap();
        call(&mut app, "highlight_elements", args).unwrap();
        app.load_model(original);
        assert!(app.plan.live_highlight.is_none());
        assert!(!app.restore_live_isolation());
    }
}
