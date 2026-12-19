//! The Object tool's starter, user and project catalogue over live MCP.
use super::CreaBimApp;
use crate::objecttool::{self, ObjectSettings};
use creabim_core::{catalogue, objects, types, ElementId, Transaction, TypeParams};
use glam::DVec2;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogueQuery {
    search: Option<String>,
    category: Option<String>,
    source: Option<String>,
    #[serde(default)]
    offset: usize,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaceObject {
    level_id: ElementId,
    key: String,
    position: DVec2,
    #[serde(default)]
    rotation: f64,
    offset: Option<f64>,
    snap_to_wall: Option<bool>,
}

impl CreaBimApp {
    pub(super) fn live_list_catalogue(&mut self, args: Value) -> Result<Value, String> {
        let q: CatalogueQuery = serde_json::from_value(args).map_err(|e| e.to_string())?;
        let limit = q.limit.unwrap_or(50);
        if !(1..=200).contains(&limit) {
            return Err("limit must be between 1 and 200".into());
        }
        if !matches!(
            q.source.as_deref(),
            None | Some("starter" | "user" | "project")
        ) {
            return Err("Choose starter, user or project as the source".into());
        }
        let wanted = |source: &str| q.source.as_deref().is_none_or(|s| s == source);
        let search = q.search.unwrap_or_default().trim().to_lowercase();
        // Load before borrowing project types, without cloning the user's meshes.
        if wanted("user") {
            self.user_catalogue();
        }
        // Match add_to_model's first type for a key, without scanning the model per item.
        let project = types::types(self.doc.model());
        let mut reused = HashMap::new();
        for (_, _, ty) in &project {
            if let TypeParams::Object(t) = &ty.params {
                if let Some(key) = t.catalogue.as_deref() {
                    reused.entry(key).or_insert(t);
                }
            }
        }
        let mut matched = 0;
        let mut items = Vec::new();
        // Read just the metadata. Only measure meshes for items on this page.
        let mut visit =
            |source: &str, key: &str, name: &str, description: &str, t: &objects::ObjectType| {
                if q.category
                    .as_ref()
                    .is_some_and(|s| !t.category.label().eq_ignore_ascii_case(s))
                    || (!search.is_empty()
                        && ![name, description, key, &t.ifc.class]
                            .iter()
                            .any(|s| s.to_lowercase().contains(&search)))
                {
                    return;
                }
                if matched >= q.offset && items.len() < limit {
                    items.push(json!({"key": key, "source": source, "name": name,
                    "category": t.category.label(), "mount": t.mount, "size": t.size(),
                    "default_offset": t.offset, "ifc": t.ifc}));
                }
                matched += 1;
            };
        let starters = wanted("starter")
            .then(catalogue::starters)
            .unwrap_or_default();
        let user = if wanted("user") {
            self.catalogue.user.as_deref().unwrap_or_default()
        } else {
            &[]
        };
        for (source, entries) in [("starter", starters.as_slice()), ("user", user)] {
            for c in entries {
                let t = reused.get(c.key.as_str()).copied().unwrap_or(&c.object);
                visit(source, &c.key, &c.name, &c.description, t);
            }
        }
        if wanted("project") {
            for (id, name, ty) in project {
                if let TypeParams::Object(t) = &ty.params {
                    visit(
                        "project",
                        &format!("project/{}", id.0),
                        name,
                        &ty.description,
                        t,
                    );
                }
            }
        }
        Ok(
            json!({"document_id": self.live_document_id, "revision": self.doc.model().revision(),
            "offset": q.offset, "limit": limit, "matched_count": matched, "items": items}),
        )
    }

    pub(super) fn live_place_object(&mut self, args: Value) -> Result<ElementId, String> {
        let a: PlaceObject = serde_json::from_value(args).map_err(|e| e.to_string())?;
        if self.doc.model().level(a.level_id).is_none() {
            return Err("Choose a level from live_inspect".into());
        }
        if !a.position.is_finite() || a.position.abs().max_element() > 1e9 {
            return Err("Provide an XY position within ±1e9 m".into());
        }
        if a.offset.is_some_and(|v| !(-20.0..=20.0).contains(&v)) {
            return Err("Object offset must be within ±20 m".into());
        }
        let unknown = "Choose a key from live_list_catalogue";
        let (tx, type_id, mut item) = if let Some(uuid) = a.key.strip_prefix("project/") {
            let id = ElementId(uuid.parse().map_err(|_| unknown)?);
            let item = objects::from_type(self.doc.model(), id, &a.key).ok_or(unknown)?;
            (Transaction::default(), id, item)
        } else {
            let mut item = if a.key.starts_with("user/") {
                self.user_catalogue()
                    .iter()
                    .find(|c| c.key == a.key)
                    .cloned()
            } else {
                catalogue::starter(&a.key)
            }
            .ok_or(unknown)?;
            let model = self.doc.model();
            let (tx, id) = objects::add_to_model(model, &item);
            if let Some(t) = objects::type_of_id(model, id) {
                item.object = t.clone();
            }
            (tx, id, item)
        };
        // Apply the instance height before checking openings, leaving the type unchanged.
        if let Some(offset) = a.offset {
            item.object.offset = offset;
        }
        let settings = ObjectSettings {
            rotation: a.rotation,
            free: a.snap_to_wall == Some(false),
            ..Default::default()
        };
        let (at, rotation, wall) =
            objecttool::placement(self.doc.model(), a.level_id, a.position, &item, &settings);
        if wall.blocked {
            return Err("No space on this wall clear of doors and windows".into());
        }
        let (tx, id) = objects::place_instance(tx, type_id, &item, a.level_id, at, rotation);
        self.doc.commit(tx).map_err(|e| e.to_string())?;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_app;
    use creabim_core::ElementKind;

    fn call(app: &mut CreaBimApp, command: &str, args: Value) -> Result<Value, String> {
        let doc = app.live_document_id.clone();
        app.live_command(command, args, Some(&doc), Some(app.doc.model().revision()))
    }

    #[test]
    fn catalogue_is_paged_read_only_and_revision_guarded() {
        let mut app = test_app();
        let rev = app.doc.model().revision();
        let mut args =
            json!({"source":"starter", "category":"electrical", "search":"ifcoutlet", "limit":1});
        let page = call(&mut app, "list_catalogue", args.clone()).unwrap();
        assert_eq!(page["matched_count"], 2);
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["items"][0]["default_offset"], 0.3);
        args["offset"] = json!(1);
        let next = call(&mut app, "list_catalogue", args).unwrap();
        assert_ne!(page["items"][0]["key"], next["items"][0]["key"]);
        for limit in [0, 201] {
            assert!(call(&mut app, "list_catalogue", json!({"limit":limit})).is_err());
        }
        assert!(app
            .live_command("list_catalogue", json!({}), Some("other"), Some(rev))
            .is_err());
        let doc = app.live_document_id.clone();
        assert!(app
            .live_command("list_catalogue", json!({}), Some(&doc), Some(rev + 1))
            .is_err());
        assert_eq!(app.doc.model().revision(), rev);
    }

    #[test]
    fn place_checks_the_actual_height_before_adding_a_type_and_materials() {
        let mut app = test_app();
        let level = app.doc.model().levels().next().unwrap().0.id;
        let wall = call(
            &mut app,
            "create_wall",
            json!({"level_id":level, "start":[80,80], "end":[81,80]}),
        )
        .unwrap();
        call(
            &mut app,
            "create_door",
            json!({"wall_id":wall["id"], "name":"Door",
            "offset":0., "width":1., "height":2.1, "sill":0.}),
        )
        .unwrap();
        let before = app.doc.model().clone();
        let mut args =
            json!({"level_id":level, "key":"starter/switch-1-gang", "position":[80.5,80.3]});
        assert!(call(&mut app, "place_object", args.clone())
            .unwrap_err()
            .contains("No space"));
        assert_eq!(app.doc.model(), &before);
        args["offset"] = json!(2.3);
        let reply = call(&mut app, "place_object", args).unwrap();
        let placed = &reply["element"]["kind"]["Object"];
        assert_eq!(placed["offset"], 2.3);
        assert_eq!(placed["rotation"], 180.);
        let id = objects::type_for_key(app.doc.model(), "starter/switch-1-gang").unwrap();
        assert_eq!(
            objects::type_of_id(app.doc.model(), id).unwrap().offset,
            1.1
        );
        assert!(app.doc.undo());
        assert_eq!(app.doc.model(), &before);
    }

    #[test]
    fn catalogue_and_project_keys_use_the_current_project_type() {
        let mut app = test_app();
        let level = app.doc.model().levels().next().unwrap().0.id;
        let key = "starter/socket-single";
        let mut args = json!({"level_id":level, "key":key, "position":[3,0.4], "rotation":-90,
            "snap_to_wall":false});
        call(&mut app, "place_object", args.clone()).unwrap();
        let ty = objects::type_for_key(app.doc.model(), key).unwrap();
        app.doc
            .edit(ty, "Mount higher", |e| {
                if let ElementKind::ElementType(t) = &mut e.kind {
                    if let TypeParams::Object(o) = &mut t.params {
                        o.offset = 0.95;
                    }
                }
            })
            .unwrap();
        for source in ["starter", "project"] {
            let page = call(
                &mut app,
                "list_catalogue",
                json!({"source":source, "search":"Single socket"}),
            )
            .unwrap();
            let item = &page["items"][0];
            assert_eq!(item["default_offset"], 0.95);
            args["key"] = item["key"].clone();
            let reply = call(&mut app, "place_object", args.clone()).unwrap();
            assert_eq!(reply["element"]["type"]["id"], json!(ty));
            let o = &reply["element"]["kind"]["Object"];
            assert_eq!(o["offset"], 0.95);
            assert_eq!(o["position"], json!([3., 0.4]));
            assert_eq!(o["rotation"], 270.);
            assert!(app.doc.undo());
        }
    }
}
