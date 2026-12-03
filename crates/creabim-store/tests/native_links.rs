//! A native link is geometry at its original coordinates, persisted by path.
use creabim_core::{Document, Element, ElementKind, Level, Model, Tag, Transaction, View, Wall};
use creabim_store::{native_links as links, open, save, Store};
use glam::DVec2;
use rusqlite::Connection;

fn floor(name: &str) -> Element {
    Element::new(
        name,
        ElementKind::Level(Level {
            elevation: 1.,
            height: 3.,
        }),
    )
}
fn wall(level: &Element) -> Element {
    Element::new(
        level.id.0.to_string(),
        ElementKind::Wall(Wall::new(
            level.id,
            DVec2::new(1., 2.),
            DVec2::new(8., 2.),
            0.2,
            3.,
        )),
    )
}
fn doc(elements: Vec<Element>) -> Document {
    Document::from_model(Model::from_elements(elements).unwrap())
}

#[test]
fn sources_with_the_same_ids_stay_independent_and_only_the_manifest_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let host = dir.path().join("Central.creabim");
    let a = dir.path().join("A.creabim");
    let b = dir.path().join("B.creabim");
    let floor = floor("Ground");
    let wall = wall(&floor);
    let mut source = doc(vec![floor.clone(), wall.clone()]);
    save(&a, &source).unwrap();
    save(&b, &source).unwrap();
    let unchanged_source = std::fs::read(&b).unwrap();
    let mut central = doc(vec![floor.clone(), wall.clone()]);
    let mut store = Store::create(&host, &central).unwrap();
    let first = links::attach(&mut central, &host, &a).unwrap();
    let second = links::attach(&mut central, &host, &b).unwrap();
    assert!(links::attach(&mut central, &host, &b).is_err());
    assert!(save(&a, &central).is_err());
    store.record(&central).unwrap();
    store.close().unwrap();
    let mut central = open(&host).unwrap();
    let id_of = |d: &Document, link| {
        d.model()
            .iter()
            .find(|e| {
                d.model().native_link_of(e.id) == Some(link)
                    && matches!(e.kind, ElementKind::Wall(_))
            })
            .unwrap()
            .id
    };
    let ida = id_of(&central, first);
    let idb = id_of(&central, second);
    assert_ne!(ida, wall.id);
    assert_ne!(ida, idb);
    assert_eq!(
        central.model().get(ida).unwrap().name,
        floor.id.0.to_string()
    );
    assert_eq!(central.model().get(ida).unwrap().kind, wall.kind);
    let count = Connection::open(&host)
        .unwrap()
        .query_row("SELECT count(*) FROM elements", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();
    assert_eq!(count, 2);
    source
        .edit(wall.id, "Rename", |e| e.name = "Revised".into())
        .unwrap();
    save(&a, &source).unwrap();
    links::reload(&mut central, &host, first).unwrap();
    assert_eq!(central.model().get(ida).unwrap().name, "Revised");
    assert_ne!(central.model().get(idb).unwrap().name, "Revised");
    let other = dir.path().join("sub");
    std::fs::create_dir(&other).unwrap();
    let target = other.join("Central.creabim");
    save(&target, &central).unwrap();
    let (mut store, mut central) = Store::open(&target).unwrap();
    assert_eq!(
        links::links(&central)[0].path,
        std::path::Path::new("../A.creabim")
    );
    assert_eq!(id_of(&central, first), ida);
    links::remove(&mut central, first).unwrap();
    store.record(&central).unwrap();
    store.close().unwrap();
    let central = open(&target).unwrap();
    assert!(central.model().get(ida).is_none());
    assert_eq!(id_of(&central, second), idb);
    assert_eq!(std::fs::read(&b).unwrap(), unchanged_source);
    assert_eq!(
        open(&a).unwrap().model().get(wall.id).unwrap().name,
        "Revised"
    );
}

#[test]
fn missing_source_relocates_with_the_same_local_annotation_and_undo_history() {
    let dir = tempfile::tempdir().unwrap();
    let host = dir.path().join("Central.creabim");
    let source = dir.path().join("Source.creabim");
    let moved = dir.path().join("Moved.creabim");
    let level = floor("Ground");
    let wall = wall(&level);
    let view = Element::new("Plan", ElementKind::View(View::plan(level.id)));
    save(&source, &doc(vec![level.clone(), wall])).unwrap();
    let mut central = Document::new();
    central
        .commit(
            Transaction::new("Create floor and plan")
                .insert(level)
                .insert(view.clone()),
        )
        .unwrap();
    let link = links::attach(&mut central, &host, &source).unwrap();
    let wall = central
        .model()
        .iter()
        .find(|e| matches!(e.kind, ElementKind::Wall(_)))
        .unwrap()
        .id;
    let tag = Element::new(
        "Tag",
        ElementKind::Tag(Tag::new(view.id, wall, DVec2::ZERO)),
    );
    central
        .commit(Transaction::new("Tag a linked wall").insert(tag.clone()))
        .unwrap();
    assert!(links::remove(&mut central, link).is_err());
    save(&host, &central).unwrap();
    std::fs::rename(&source, &moved).unwrap();
    assert!(links::reload(&mut central, &host, link).is_err());
    assert!(links::links(&central)[0].error.is_some());
    assert!(
        central.model().get(wall).is_some(),
        "failed refresh preserves the last good scene"
    );
    let mut central = open(&host).unwrap();
    assert!(links::links(&central)[0].error.is_some());
    assert!(central.model().get(wall).is_none());
    assert_eq!(central.model().get(tag.id), Some(&tag));
    links::relocate(&mut central, &host, link, &moved).unwrap();
    assert!(central.model().get(wall).is_some());
    assert!(links::links(&central)[0].error.is_none());
    central.undo();
    assert!(central.model().get(tag.id).is_none());
    central.redo();
    assert_eq!(central.model().get(tag.id), Some(&tag));
}

#[test]
fn shared_level_selection_preserves_uuid_name_and_height_with_duplicate_storeys() {
    let dir = tempfile::tempdir().unwrap();
    let host = dir.path().join("Central.creabim");
    let source = dir.path().join("Source.creabim");
    let a = floor("Tower A");
    let b = floor("Tower B");
    let mut cloned_b = b.clone();
    cloned_b.name = "Historic B".into();
    let by_name = floor("Tower A");
    let ambiguous = floor("Podium");
    let mut taller = floor("Tower A");
    if let ElementKind::Level(l) = &mut taller.kind {
        l.height = 4.;
    }
    let mut parts = Vec::new();
    for level in [cloned_b, by_name, ambiguous, taller] {
        let mut wall = wall(&level);
        wall.name = level.name.clone();
        if let ElementKind::Level(l) = &level.kind {
            if l.height == 4. {
                wall.name = "Tall".into();
            }
        }
        parts.extend([level, wall]);
    }
    save(&source, &doc(parts)).unwrap();
    let mut central = doc(vec![a.clone(), b.clone()]);
    let link = links::attach(&mut central, &host, &source).unwrap();
    // The taller floor keeps its authored height but its walls belong on the
    // host's Tower A plan. Tower B sits at the very same elevation.
    let model = central.model();
    let plan_a = creabim_geom::plan_view(model, a.id, 1.2);
    let plan_b = creabim_geom::plan_view(model, b.id, 1.2);
    let tall = model.iter().find(|e| e.name == "Tall").unwrap();
    assert!(plan_a.items.iter().any(|item| item.id() == tall.id));
    assert!(!plan_b.items.iter().any(|item| item.id() == tall.id));
    for e in model.iter() {
        if let ElementKind::Wall(w) = &e.kind {
            match e.name.as_str() {
                "Historic B" => assert_eq!(w.level, b.id),
                "Tower A" => assert_eq!(w.level, a.id),
                "Podium" | "Tall" => {
                    assert_eq!(central.model().native_link_of(w.level), Some(link))
                }
                _ => unreachable!(),
            }
        }
    }
}

#[test]
fn two_links_can_be_suspended_independently_without_losing_anchors_or_source_identity() {
    let dir = tempfile::tempdir().unwrap();
    let host = dir.path().join("Central.creabim");
    let a = dir.path().join("A.creabim");
    let b = dir.path().join("B.creabim");
    let moved = dir.path().join("Moved A.creabim");
    let level = floor("Ground");
    let local_wall = wall(&level);
    // Give each wall a clear footprint in the drawing, even though both
    // independently authored sources use the same object ID.
    let source_geometry = |y| {
        let mut e = local_wall.clone();
        if let ElementKind::Wall(w) = &mut e.kind {
            w.start.y = y;
            w.end.y = y;
        }
        e
    };
    let source_wall = source_geometry(8.);
    let mut source = doc(vec![level.clone(), source_wall.clone()]);
    save(&a, &source).unwrap();
    save(&b, &doc(vec![level.clone(), source_geometry(16.)])).unwrap();
    let original_b = std::fs::read(&b).unwrap();
    let mut central = doc(vec![level.clone(), local_wall.clone()]);
    let first = links::attach(&mut central, &host, &a).unwrap();
    let second = links::attach(&mut central, &host, &b).unwrap();
    let linked_id = |link| creabim_core::native_links::source_element_id(link, source_wall.id);
    let (wa, wb) = (linked_id(first), linked_id(second));
    let mut plan = View::plan(level.id);
    plan.hidden.set_element(wa, true);
    let view = Element::new("Host's plan", ElementKind::View(plan));
    let tag = Element::new(
        "Host's wall tag",
        ElementKind::Tag(Tag::new(view.id, wa, DVec2::ZERO)),
    );
    central
        .commit(
            Transaction::new("Coordinate linked wall")
                .insert(view.clone())
                .insert(tag.clone()),
        )
        .unwrap();
    let verify = |d: &Document, loaded_a: bool, loaded_b: bool| {
        let manifest = links::links(d);
        assert_eq!(manifest.len(), 2);
        assert_eq!((manifest[0].id, manifest[0].loaded), (first, loaded_a));
        assert_eq!((manifest[1].id, manifest[1].loaded), (second, loaded_b));
        assert!(manifest.iter().all(|l| l.error.is_none()));
        assert_eq!(d.model().get(wa).is_some(), loaded_a);
        assert_eq!(d.model().get(wb).is_some(), loaded_b);
        let drawing = creabim_geom::plan_view(d.model(), level.id, 1.2);
        let drawn = |id| drawing.items.iter().any(|item| item.id() == id);
        assert!(drawn(local_wall.id));
        assert_eq!(drawn(wa), loaded_a);
        assert_eq!(drawn(wb), loaded_b);
        assert_eq!(
            d.model().native_link_of(wa),
            Some(first),
            "local annotation retains its external anchor"
        );
        assert_eq!(d.model().get(tag.id), Some(&tag));
        assert_eq!(d.model().get(view.id), Some(&view));
        assert_eq!(d.model().get(local_wall.id), Some(&local_wall));
    };
    verify(&central, true, true);
    save(&host, &central).unwrap();
    // An older v2 manifest omitted the flag: both links must open.
    Connection::open(&host).unwrap().execute(
        "UPDATE meta SET value=json_remove(value,'$[0].loaded','$[1].loaded') WHERE key='native_project_links'",[]
    ).unwrap();
    let (mut store, mut central) = Store::open(&host).unwrap();
    verify(&central, true, true);

    links::set_loaded(&mut central, &host, first, false).unwrap();
    verify(&central, false, true);
    store.record(&central).unwrap();
    store.close().unwrap();
    assert_eq!(creabim_store::read_meta(&host).unwrap().format_version, 3);
    std::fs::rename(&a, &moved).unwrap();
    let mut central = open(&host).unwrap();
    verify(&central, false, true);
    links::reload(&mut central, &host, first).unwrap();
    assert!(links::set_loaded(&mut central, &host, first, true).is_err());
    verify(&central, false, true);
    links::relocate(&mut central, &host, first, &moved).unwrap();
    verify(&central, false, true);

    links::set_loaded(&mut central, &host, second, false).unwrap();
    save(&host, &central).unwrap();
    let mut central = open(&host).unwrap();
    verify(&central, false, false);
    assert!(links::remove(&mut central, first).is_err());
    source
        .edit(source_wall.id, "Revise source while suspended", |e| {
            e.name = "New wall name".into()
        })
        .unwrap();
    save(&moved, &source).unwrap();
    links::set_loaded(&mut central, &host, first, true).unwrap();
    verify(&central, true, false);
    assert_eq!(central.model().get(wa).unwrap().name, "New wall name");
    links::set_loaded(&mut central, &host, second, true).unwrap();
    verify(&central, true, true);
    save(&host, &central).unwrap();
    let mut central = open(&host).unwrap();
    verify(&central, true, true);
    assert_eq!(creabim_store::read_meta(&host).unwrap().format_version, 2);
    std::fs::rename(&moved, &a).unwrap();
    assert!(links::reload(&mut central, &host, first).is_err());
    assert!(links::links(&central)[0].error.is_some());
    links::set_loaded(&mut central, &host, first, false).unwrap();
    verify(&central, false, true);
    assert_eq!(std::fs::read(&b).unwrap(), original_b);
}

#[test]
fn opening_schedules_group_shared_types_but_keep_changes_in_either_source_distinct() {
    use creabim_core::{Hatch, Material, OpeningKind, ScheduleCategory, TypeParams};
    let dir = tempfile::tempdir().unwrap();
    let host = dir.path().join("Central.creabim");
    let a = dir.path().join("A.creabim");
    let b = dir.path().join("B.creabim");
    let mut source = Document::from_model(creabim_core::sample::typed_house());
    let type_id = source
        .model()
        .iter()
        .find_map(|e| match &e.kind {
            ElementKind::Opening(o) if o.kind == OpeningKind::Window => {
                Some(e.of_type.as_ref()?.id)
            }
            _ => None,
        })
        .unwrap();
    let material = Element::new(
        "Paint",
        ElementKind::Material(Material::new(Hatch::Solid, [0.3; 3])),
    );
    source
        .commit(Transaction::new("Material").insert(material.clone()))
        .unwrap();
    source
        .edit(type_id, "Set type material", |e| {
            let ElementKind::ElementType(t) = &mut e.kind else {
                unreachable!()
            };
            let TypeParams::Window(w) = &mut t.params else {
                unreachable!()
            };
            w.material = Some(material.id);
        })
        .unwrap();
    save(&a, &source).unwrap();
    save(&b, &source).unwrap();
    let totals = |d: &Document| {
        let schedule =
            creabim_geom::schedule::schedule_by(d.model(), ScheduleCategory::Windows, true);
        (
            schedule.rows.iter().filter(|row| row.group).count(),
            schedule.rows.iter().filter(|row| !row.group).count(),
        )
    };
    let (groups, original) = totals(&source);
    assert_eq!(groups, 1);
    let mut central = Document::new();
    links::attach(&mut central, &host, &a).unwrap();
    let second = links::attach(&mut central, &host, &b).unwrap();
    assert_eq!(totals(&central), (1, 2 * original));
    // The same material ID may acquire a different finish in B.
    source
        .edit(material.id, "Repaint", |e| {
            let ElementKind::Material(m) = &mut e.kind else {
                unreachable!()
            };
            m.color = [1.; 3];
        })
        .unwrap();
    save(&b, &source).unwrap();
    links::reload(&mut central, &host, second).unwrap();
    assert_eq!(totals(&central), (2, 2 * original));
    source.undo();
    source
        .edit(type_id, "New size", |e| {
            let ElementKind::ElementType(t) = &mut e.kind else {
                unreachable!()
            };
            let TypeParams::Window(w) = &mut t.params else {
                unreachable!()
            };
            w.width += 0.05;
        })
        .unwrap();
    save(&b, &source).unwrap();
    links::reload(&mut central, &host, second).unwrap();
    assert_eq!(totals(&central), (2, 2 * original));
    links::set_loaded(&mut central, &host, second, false).unwrap();
    assert_eq!(totals(&central), (1, original));
}
