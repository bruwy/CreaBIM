//! Run the native edits on one scratch model. Only a successful batch enters history.
use super::{live_checks, CreaBimApp};
use creabim_core::Model;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    edits: Vec<Edit>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    command: String,
    args: Value,
}

impl CreaBimApp {
    pub(super) fn live_batch(&mut self, args: Value, preview: bool) -> Result<Value, String> {
        let Batch { edits } = serde_json::from_value(args).map_err(|e| e.to_string())?;
        if !(1..=100).contains(&edits.len()) {
            return Err("Provide 1 to 100 edits".into());
        }
        let scratch = self.doc.begin_batch();
        let original = std::mem::replace(&mut self.doc, scratch);
        let outcome = self.run_edits(edits);
        // Restore the real document before returning any error or running checks.
        let batch = std::mem::replace(&mut self.doc, original);
        let results = outcome?;
        let mut reply = if preview {
            new_conflicts(self.doc.model(), batch.model())?
        } else {
            self.doc.commit_batch(batch, "Batch edit (MCP)")?;
            json!({})
        };
        reply["results"] = Value::Array(results);
        Ok(reply)
    }

    fn run_edits(&mut self, edits: Vec<Edit>) -> Result<Vec<Value>, String> {
        self.use_active_wall_phase()?;
        edits
            .into_iter()
            .enumerate()
            .map(|(i, edit)| {
                self.batch_step(&edit.command, edit.args)
                    .map_err(|e| format!("Edit {} ({}): {e}", i + 1, edit.command))
            })
            .collect()
    }

    // Only handlers that edit the document, without UI or history commands.
    fn batch_step(&mut self, command: &str, args: Value) -> Result<Value, String> {
        if !args.is_object() {
            return Err("Edit args must be an object".into());
        }
        let mut result = self.live_model_edit(command, args)?;
        if let Some(fields) = result.as_object_mut() {
            fields.remove("element");
        }
        Ok(result)
    }
}

fn new_conflicts(before: &Model, after: &Model) -> Result<Value, String> {
    let mut prior = HashSet::new();
    live_checks::visit(before, None, |issue| {
        prior.insert(issue);
    })?;
    let mut conflicts = Vec::new();
    let mut count = 0;
    live_checks::visit(after, None, |issue| {
        if !prior.contains(&issue) {
            count += 1;
            if conflicts.len() < 50 {
                conflicts.push(issue.json());
            }
        }
    })?;
    Ok(json!({"conflict_count":count, "conflicts":conflicts}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_app;

    #[test]
    fn preview_is_read_only_and_only_reports_new_conflicts() {
        let mut app = test_app();
        let info = app
            .live_command("inspect_document", json!({}), None, None)
            .unwrap();
        let doc = info["document_id"].as_str();
        let rev = info["revision"].as_u64();
        let level = app.doc.model().levels().next().unwrap().0.id;
        let wall = json!({"command":"create_wall","args":{"level_id":level,"start":[50,50],"end":[54,50]}});
        let args = json!({"edits":[wall,wall]});
        let before = app.doc.model().clone();
        let check = app
            .live_command("validate_edit", args.clone(), doc, rev)
            .unwrap();
        assert!(check["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "overlapping_walls"));
        assert_eq!(check["revision"], info["revision"]);
        assert_eq!(app.doc.model(), &before);
        assert!(!app.doc.can_undo());
        assert!(app
            .live_command("batch_edit", args.clone(), Some("other"), rev)
            .is_err());
        let saved = app.live_command("batch_edit", args, doc, rev).unwrap();
        let next = saved["revision"].as_u64();
        let edits = json!({"edits":[{"command":"create_wall","args":{"level_id":level,"start":[60,60],"end":[64,60]}}]});
        assert!(app
            .live_command("batch_edit", edits.clone(), doc, rev)
            .is_err());
        let check = app.live_command("validate_edit", edits, doc, next).unwrap();
        assert_eq!(check["conflict_count"], 0);
        assert_eq!(app.doc.undo_label(), Some("Batch edit (MCP)"));
        assert!(app.doc.undo());
        assert_eq!(app.doc.model(), &before);
        assert!(app.doc.redo());
        assert_eq!(app.doc.model().len(), before.len() + 2);
    }

    #[test]
    fn failed_or_nested_edits_preserve_selection_revision_and_redo() {
        let mut app = test_app();
        let doc = app.live_document_id.clone();
        let level = app.doc.model().levels().next().unwrap().0.id;
        let args = json!({"level_id":level,"start":[45,45],"end":[50,45]});
        let id = app.live_add_wall(args.clone()).unwrap();
        app.live_add_wall(args).unwrap();
        assert!(app.doc.undo());
        app.selection.only(id);
        let rev = Some(app.doc.model().revision());
        let delete = json!({"command":"delete_element","args":{"element_id":id}});
        let positional = json!({"command":"delete_element","args":[id]});
        assert!(app
            .live_batch(json!({"edits":[positional]}), false)
            .is_err());
        for invalid in [
            delete.clone(),
            json!({"command":"undo","args":{}}),
            json!({"command":"get_element","args":{"element_id":id}}),
            json!({"command":"get_context","args":{}}),
            json!({"command":"measure_room","args":{"level_id":level,"at":[20,20]}}),
            json!({"command":"validate_edit","args":{"edits":[delete]}}),
            json!({"command":"batch_edit","args":{"edits":[delete]}}),
        ] {
            let error = app
                .live_command(
                    "batch_edit",
                    json!({"edits":[delete,invalid]}),
                    Some(&doc),
                    rev,
                )
                .unwrap_err();
            assert!(error.starts_with("Edit 2"), "{error}");
        }
        assert_eq!(app.doc.model().get(id).unwrap().id, id);
        assert_eq!(app.selection.active, Some(id));
        assert_eq!(Some(app.doc.model().revision()), rev);
        assert!(app.doc.can_redo());
        let result = app
            .live_command("batch_edit", json!({"edits":[delete]}), Some(&doc), rev)
            .unwrap();
        assert_eq!(result["results"][0]["deleted_id"], json!(id));
        assert!(app.selection.is_empty());
        assert!(!app.doc.can_redo());
    }

    #[test]
    fn mixed_handlers_honor_the_active_phase_and_option() {
        use crate::app::{phasesui::PhaseOf, PlanPlacement};
        use creabim_core::phases;

        let mut app = test_app();
        app.doc
            .commit(phases::start(app.doc.model(), true).unwrap())
            .unwrap();
        let (tx, [_, option]) = phases::add_question(app.doc.model(), "Extension").unwrap();
        app.doc.commit(tx).unwrap();
        app.placement = PlanPlacement::Hidden;
        app.set_phase(PhaseOf::Window3d, 3);
        app.set_option(PhaseOf::Window3d, option, true);
        let level = app.doc.model().levels().next().unwrap().0.id;
        let args = json!({"edits":[
            {"command":"create_column", "args":{"level_id":level, "name":"Column",
                "position":[12,12], "width":0.3, "depth":0.3, "height":2.6}},
            {"command":"create_slab", "args":{"level_id":level,
                "boundary":[[11,11],[14,11],[14,14],[11,14]]}},
            {"command":"create_room", "args":{"level_id":level,
                "boundary":[[80,80],[84,80],[84,83],[80,83]]}}
        ]});
        let before = app.doc.model().clone();
        app.live_batch(args.clone(), true).unwrap();
        assert_eq!(app.doc.model(), &before);
        let saved = app.live_batch(args, false).unwrap();
        let results = saved["results"].as_array().unwrap();
        assert_eq!(results.len(), 3);
        let room: creabim_core::ElementId =
            serde_json::from_value(results[2]["id"].clone()).unwrap();
        assert!(app
            .doc
            .model()
            .iter()
            .any(|e| matches!(&e.kind, creabim_core::ElementKind::Tag(t) if t.host == room)));
        for item in results {
            assert!(item.get("element").is_none());
            let id = serde_json::from_value(item["id"].clone()).unwrap();
            let phase = app.doc.model().get(id).unwrap().phase;
            assert_eq!((phase.built, phase.option), (Some(3), Some(option)));
        }
        assert!(app.doc.undo());
        assert_eq!(app.doc.model(), &before);
    }

    #[test]
    fn repeated_moves_are_sequential_with_one_undo_and_bounded_input() {
        let mut app = test_app();
        let level = app.doc.model().levels().next().unwrap().0.id;
        let id = app
            .live_add_wall(json!({"level_id":level, "start":[40,40], "end":[44,40]}))
            .unwrap();
        let before = app.doc.model().clone();
        let step = json!({"command":"move_element","args":{"element_id":id,"delta":[0,1,0]}});
        let args = |n| json!({"edits":vec![step.clone();n]});
        assert!(app.live_batch(args(0), false).is_err());
        assert!(app.live_batch(args(101), false).is_err());
        let mut batch = args(100);
        batch["edits"][0] = json!({"command":"update_wall","args":{"element_id":id,"height":3.8}});
        app.live_batch(batch, false).unwrap();
        let wall = &app.doc.model().get(id).unwrap().kind;
        assert!(
            matches!(wall,creabim_core::ElementKind::Wall(w) if w.start.y == 139.0 && w.height == 3.8)
        );
        assert!(app.doc.undo());
        assert_eq!(app.doc.model(), &before);
    }
}
