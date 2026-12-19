//! Group transformations through the same plan geometry and undo history as the editor.
use super::{check_geometry, commit_geometry, in_working_phase, parse, GeometryEdit};
use crate::modal::{self, Mode};
use creabim_core::{transform, Document, ElementId, ElementKind, Transaction, Xform};
use glam::{DVec2, DVec3};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyArgs {
    element_ids: Vec<ElementId>,
    delta: DVec3,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RotateArgs {
    element_ids: Vec<ElementId>,
    center: DVec2,
    degrees: f64,
    #[serde(default)]
    copy: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MirrorArgs {
    element_ids: Vec<ElementId>,
    axis: [DVec2; 2],
    #[serde(default)]
    copy: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlignArgs {
    element_ids: Vec<ElementId>,
    source: [DVec2; 2],
    reference: [DVec2; 2],
}

fn line([a, b]: [DVec2; 2]) -> Result<[DVec2; 2], String> {
    if a.abs().max(b.abs()).max_element() > 1e9 || a.distance(b) < 1e-9 {
        return Err("Use two distinct XY points within 1e9 metres of the origin".into());
    }
    Ok([a, b])
}

pub(super) fn execute(doc: &mut Document, command: &str, args: Value) -> Result<Value, String> {
    match command {
        "copy_elements" => {
            let a: CopyArgs = parse(args)?;
            if a.delta == DVec3::ZERO || a.delta.abs().max_element() > 1e9 {
                return Err("Use a nonzero XYZ displacement within 1e9 metres".into());
            }
            apply(doc, a.element_ids, true, "Copy", Mode::Move, &|m, e| {
                modal::translated_copy(m, e, a.delta)
            })
        }
        "rotate_elements" => {
            let a: RotateArgs = parse(args)?;
            let degrees = a.degrees % 360.0;
            if degrees == 0.0 || a.center.abs().max_element() > 1e9 {
                return Err("Use a nonzero turn and a centre within 1e9 metres".into());
            }
            let turn = Xform::Rotate {
                center: a.center,
                degrees,
            };
            apply(
                doc,
                a.element_ids,
                a.copy,
                "Rotate",
                Mode::Rotate,
                &|m, e| transform::transformed(m, e, &turn),
            )
        }
        "mirror_elements" => {
            let a: MirrorArgs = parse(args)?;
            let [p, q] = line(a.axis)?;
            apply(
                doc,
                a.element_ids,
                a.copy,
                "Mirror",
                Mode::Mirror,
                &|m, e| modal::mirrored(m, e, p.extend(0.), (q - p).perp().extend(0.)),
            )
        }
        "align_elements" => {
            let a: AlignArgs = parse(args)?;
            let [p, q] = line(a.source)?;
            let [r, s] = line(a.reference)?;
            let moves = crate::aligntool::align_moves(p, q, r, s, (p + q) * 0.5);
            if moves.is_empty() {
                return Err("The lines are already aligned".into());
            }
            let mode = if matches!(moves[0], Xform::Move(_)) {
                Mode::Move
            } else {
                Mode::Rotate
            };
            apply(doc, a.element_ids, false, "Align", mode, &|m, e| {
                moves
                    .iter()
                    .try_fold(e.clone(), |after, t| transform::transformed(m, &after, t))
            })
        }
        _ => Err("Unknown live MCP command".into()),
    }
}

fn apply(
    doc: &mut Document,
    mut ids: Vec<ElementId>,
    copy: bool,
    label: &str,
    mode: Mode,
    change: &modal::Change,
) -> Result<Value, String> {
    if !(1..=200).contains(&ids.len()) {
        return Err("Choose 1 to 200 elements".into());
    }
    let model = doc.model();
    let present = in_working_phase(doc);
    let mut selected = HashSet::new();
    for &id in &ids {
        let e = model.get(id).ok_or("Element not found")?;
        if !selected.insert(id) || !present(e) {
            return Err("Choose distinct elements present in the working phase and option".into());
        }
        if let Some(host) = modal::host(e) {
            if !ids.contains(&host) {
                return Err("Include the host with its dependent".into());
            }
        } else if !matches!(
            e.kind,
            ElementKind::Wall(_)
                | ElementKind::Slab(_)
                | ElementKind::Column(_)
                | ElementKind::Beam(_)
                | ElementKind::Object(_)
                | ElementKind::Stair(_)
                | ElementKind::Railing(_)
                | ElementKind::FreeMesh(_)
        ) {
            return Err(format!("Cannot transform {} independently", e.kind.name()));
        }
    }
    let count = ids.len();
    ids.extend(modal::carried(model, &ids, mode).into_iter().filter(|id| {
        model
            .get(*id)
            .is_some_and(|e| present(e) && change(model, e).is_some())
    }));
    let mut elements = if copy {
        modal::copies_of_set(doc, &ids, |e| modal::host(e).is_none() || present(e))
    } else {
        ids.iter()
            .filter_map(|id| model.get(*id).cloned())
            .collect()
    };
    if elements.len() < ids.len() || !elements.iter().all(present) {
        return Err("Could not transform the entire group in the working phase and option".into());
    }
    let result: Vec<_> = elements.iter().map(|e| e.id).collect();
    for e in &mut elements {
        if !modal::moves_on_own(e, &result, mode) {
            continue;
        }
        let after = change(model, e).ok_or_else(|| format!("Cannot transform {}", e.name))?;
        // Document::commit would shift the centreline to keep the old location face.
        if mode == Mode::Mirror && !copy {
            if let (ElementKind::Wall(old), ElementKind::Wall(new)) = (&e.kind, &after.kind) {
                if old.start == new.start
                    && old.end == new.end
                    && creabim_core::walls::location_offset(model, old).abs() > 1e-9
                {
                    return Err(
                        "Use copy mode to mirror an offset wall about its own centreline".into(),
                    );
                }
            }
        }
        *e = after;
    }

    let label = format!("{label} elements (MCP)");
    if !copy {
        commit_geometry(doc, elements, GeometryEdit::Move(&label))?;
        return Ok(json!({"element_ids": &result[..count]}));
    }
    // Keep the reply in request order even when a dependent precedes its host.
    modal::hosts_first(&mut elements);
    let mut tx = Transaction::new(label);
    for e in elements {
        check_geometry(doc, &e)?;
        tx = tx.insert(e);
    }
    doc.commit(tx).map_err(|e| e.to_string())?;
    Ok(json!({"element_ids": &result[..count], "dependent_ids": &result[count..]}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use creabim_core::{phases, sample::sample_house, Element, Wall};

    fn id(doc: &Document, name: &str) -> ElementId {
        doc.model().iter().find(|e| e.name == name).unwrap().id
    }

    fn wall(doc: &Document, id: ElementId) -> &Wall {
        let ElementKind::Wall(w) = &doc.model().get(id).unwrap().kind else {
            panic!()
        };
        w
    }

    #[test]
    fn live_group_transforms_preserve_hosts_order_and_undo() {
        let mut doc = Document::from_model(sample_house());
        let host = id(&doc, "GF Wall 1");
        let door = id(&doc, "Front Door");
        let original_count = doc.model().len();
        let reply = execute(
            &mut doc,
            "copy_elements",
            json!({"element_ids": [door,host], "delta":[30,0,1]}),
        )
        .unwrap();
        let [new_door, new_host]: [ElementId; 2] = parse(reply["element_ids"].clone()).unwrap();
        assert_eq!(reply["dependent_ids"].as_array().unwrap().len(), 1); // window
        assert!(matches!(&doc.model().get(new_door).unwrap().kind,
            ElementKind::Opening(o) if o.host == new_host && o.offset == 1.6));
        assert_eq!(wall(&doc, new_host).base_offset, 1.0);
        assert_eq!(wall(&doc, host).start, DVec2::ZERO);
        let copied = doc.model().get(new_host).unwrap().clone();
        for (command, mut args, start, end) in [
            (
                "rotate_elements",
                json!({"center":[30,0],"degrees":90}),
                [30., 0.],
                [30., 10.],
            ),
            (
                "mirror_elements",
                json!({"axis":[[0,0],[1,1]]}),
                [0., 30.],
                [0., 40.],
            ),
            (
                "align_elements",
                json!({"source":[[30,0],[40,0]],"reference":[[50,0],[50,1]]}),
                [50., -5.],
                [50., 5.],
            ),
        ] {
            args["element_ids"] = json!([new_host]);
            execute(&mut doc, command, args).unwrap();
            let w = wall(&doc, new_host);
            assert!(w.start.distance(start.into()) < 1e-9 && w.end.distance(end.into()) < 1e-9);
            assert!(doc.undo());
            assert_eq!(doc.model().get(new_host), Some(&copied));
        }
        assert!(doc.undo());
        assert_eq!(doc.model().len(), original_count);
        assert!(doc.model().get(new_door).is_none());
    }

    #[test]
    fn copying_a_wall_takes_loose_dimensions_and_remaps_the_hosted_end() {
        use creabim_core::{Dimension, HostPoint};
        let mut doc = Document::from_model(sample_house());
        let host = id(&doc, "GF Wall 1");
        let door = id(&doc, "Front Door");
        let at = HostPoint::free(DVec2::new(1., 0.));
        let dim = Element::new(
            "Loose",
            ElementKind::Dimension(Dimension::linear(
                id(&doc, "Ground Floor plan"),
                HostPoint {
                    host: Some(door),
                    ..HostPoint::free(DVec2::ZERO)
                },
                at,
                1.,
            )),
        );
        let original = dim.id;
        doc.commit(Transaction::new("Setup").insert(dim)).unwrap();
        let reply = execute(
            &mut doc,
            "copy_elements",
            json!({"element_ids":[host,door], "delta":[30,0,0]}),
        )
        .unwrap();
        let [new_host, new_door]: [ElementId; 2] = parse(reply["element_ids"].clone()).unwrap();
        let copied = id(&doc, "Loose copy");
        assert!(reply["dependent_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(copied)));
        assert!(matches!(&doc.model().get(copied).unwrap().kind,
            ElementKind::Dimension(d) if d.a.host == Some(new_door) && d.b.local == DVec2::new(31.,0.)));
        execute(
            &mut doc,
            "align_elements",
            json!({"element_ids":[new_host],"source":[[30,0],[40,0]],"reference":[[0,1],[1,1]]}),
        )
        .unwrap();
        assert!(matches!(&doc.model().get(copied).unwrap().kind,
            ElementKind::Dimension(d) if d.b.local == DVec2::new(31.,1.)));
        assert!(doc.undo() && doc.undo());
        assert!(doc.model().get(copied).is_none());
        assert!(matches!(&doc.model().get(original).unwrap().kind,
            ElementKind::Dimension(d) if d.a.host == Some(door) && d.b.local == at.local));
    }

    #[test]
    fn stair_copies_keep_rails_and_mirroring_swaps_their_sides() {
        use creabim_core::{Railing, Stair};
        let mut doc = Document::from_model(sample_house());
        let mut stair = Stair::new(id(&doc, "Ground Floor"), DVec2::ZERO, 0.);
        let bottom = Element::new("Base", ElementKind::Stair(stair.clone()));
        stair.typical = Some(bottom.id);
        stair.level = id(&doc, "First Floor");
        let top = Element::new("Steps", ElementKind::Stair(stair));
        let steps = top.id;
        doc.commit(Transaction::new("Setup").insert(bottom).insert(top))
            .unwrap();
        let rail = Element::new(
            "Rail",
            ElementKind::Railing(Railing::along_stair(doc.model(), steps, true).unwrap()),
        );
        let rail_id = rail.id;
        doc.commit(Transaction::new("Setup").insert(rail)).unwrap();
        let reply = execute(
            &mut doc,
            "mirror_elements",
            json!({"element_ids":[steps],"copy":true,"axis":[[0,0],[0,1]]}),
        )
        .unwrap();
        let [copy]: [ElementId; 1] = parse(reply["element_ids"].clone()).unwrap();
        let [new_rail]: [ElementId; 1] = parse(reply["dependent_ids"].clone()).unwrap();
        assert!(matches!(&doc.model().get(copy).unwrap().kind,
            ElementKind::Stair(s) if s.typical.is_none() && s.direction == 180.));
        assert!(matches!(&doc.model().get(new_rail).unwrap().kind,
            ElementKind::Railing(r) if r.stair.is_some_and(|s| s.stair == copy && !s.left)));
        assert!(matches!(&doc.model().get(rail_id).unwrap().kind,
            ElementKind::Railing(r) if r.stair.is_some_and(|s| s.stair == steps && s.left)));
        execute(
            &mut doc,
            "rotate_elements",
            json!({"element_ids":[steps],"center":[0,0],"degrees":90}),
        )
        .unwrap();
        assert!(matches!(&doc.model().get(id(&doc, "Base")).unwrap().kind,
            ElementKind::Stair(s) if s.direction == 90.));
    }

    #[test]
    fn vertical_copies_preserve_storey_heights_and_top_constraints() {
        use creabim_core::{Column, Profile, Stair, WallTop};
        let mut doc = Document::from_model(sample_house());
        let level = id(&doc, "Ground Floor");
        let top = id(&doc, "First Floor");
        let mut column = Column::new(level, DVec2::ZERO, Profile::Round { diameter: 0.3 });
        let auto = Element::new("Automatic", ElementKind::Column(column.clone()));
        column.set_top_level(doc.model(), Some(top), 0.5);
        let tied = Element::new("Tied", ElementKind::Column(column));
        let stair = Element::new(
            "Steps",
            ElementKind::Stair(Stair::new(level, DVec2::ZERO, 0.)),
        );
        let ids = [auto.id, tied.id, stair.id];
        doc.commit(
            Transaction::new("Setup")
                .insert(auto)
                .insert(tied)
                .insert(stair),
        )
        .unwrap();
        let reply = execute(
            &mut doc,
            "copy_elements",
            json!({"element_ids":ids,"delta":[0,0,3]}),
        )
        .unwrap();
        let copies: [ElementId; 3] = parse(reply["element_ids"].clone()).unwrap();
        let model = doc.model();
        let kind = |id| &model.get(id).unwrap().kind;
        assert!(matches!(kind(copies[0]), ElementKind::Column(c) if c.span(model) == (3., 6.)));
        assert!(
            matches!(kind(copies[1]), ElementKind::Column(c) if c.span(model) == (3., 6.5)
            && matches!(c.top, WallTop::UpToLevel {level, ..} if level == top))
        );
        assert!(
            matches!(kind(copies[2]), ElementKind::Stair(s) if s.base_offset == 3. && s.rise(model) == 3.)
        );
    }

    #[test]
    fn live_invalid_groups_leave_revision_and_history_untouched() {
        let mut doc = Document::from_model(sample_house());
        let host = id(&doc, "GF Wall 1");
        let level = wall(&doc, host).level;
        let rev = doc.model().revision();
        for ids in [
            vec![],
            vec![host, host],
            vec![host, level],
            vec![host, ElementId::new()],
            vec![id(&doc, "Front Door")],
        ] {
            assert!(execute(
                &mut doc,
                "copy_elements",
                json!({"element_ids": ids,"delta":[0,2,0]})
            )
            .is_err());
        }
        assert!(execute(
            &mut doc,
            "mirror_elements",
            json!({"element_ids":[host],"axis":[[1,1],[1,1]]})
        )
        .is_err());
        assert!(execute(
            &mut doc,
            "rotate_elements",
            json!({"element_ids":[host],"center":[0,0],"degrees":360,"copy":true})
        )
        .is_err());
        assert_eq!(doc.model().revision(), rev);
        assert!(doc.undo_steps().is_empty());
    }

    #[test]
    fn live_transforms_respect_the_working_phase() {
        let mut doc = Document::from_model(sample_house());
        let host = id(&doc, "GF Wall 1");
        let future = [id(&doc, "GF Wall 2"), id(&doc, "Front Door")];
        doc.commit(phases::start(doc.model(), true).unwrap())
            .unwrap();
        doc.commit(phases::set(doc.model(), &future, "Future", |p| {
            p.built = Some(3)
        }))
        .unwrap();
        doc.set_working_phase(Some(1));
        let copy = execute(
            &mut doc,
            "copy_elements",
            json!({"element_ids":[host],"delta":[30,0,0]}),
        )
        .unwrap();
        assert_eq!(copy["dependent_ids"].as_array().unwrap().len(), 1);
        let rev = doc.model().revision();
        assert!(execute(
            &mut doc,
            "align_elements",
            json!({"element_ids":[host],"source":[[0,0],[10,0]],"reference":[[0,-1],[10,-1]]})
        )
        .is_err());
        assert_eq!(doc.model().revision(), rev);
    }
}
