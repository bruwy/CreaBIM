//! Per-source identities for read-only native project links.
use crate::{Element, ElementId, ElementKind};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NativeLink {
    pub id: ElementId,
    /// Portable path, relative to the saved host where possible.
    pub path: PathBuf,
    /// Include this source in the coordinator's current drawings and geometry.
    #[serde(default = "initially_loaded")]
    pub loaded: bool,
    /// Hard references from local work, including undoable edits. These let
    /// a coordinator open for relinking even when a source has moved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchors: Vec<ElementId>,
    #[serde(skip)]
    pub resolved: PathBuf,
    #[serde(skip)]
    pub error: Option<String>,
}

fn initially_loaded() -> bool {
    true
}

/// Local floor corresponding to a source floor, for both projection and
/// drawing. At the same elevation prefer identity, then a unique matching
/// name, then the only local floor. An ambiguity preserves independent floors.
pub fn matching_level(
    candidates: &[&Element],
    source_id: ElementId,
    name: &str,
    elevation: f64,
) -> Option<ElementId> {
    let mut count = 0;
    let mut first = None;
    let mut named = None;
    let mut named_count = 0;
    for e in candidates {
        if !matches!(&e.kind, ElementKind::Level(l) if (l.elevation - elevation).abs() < 1e-7) {
            continue;
        }
        if e.id == source_id {
            return Some(e.id);
        }
        count += 1;
        first = Some(e.id);
        if e.name == name {
            named_count += 1;
            named = Some(e.id);
        }
    }
    if named_count == 1 {
        named
    } else if count == 1 {
        first
    } else {
        None
    }
}

/// Recover the original ID for a projected element. The same bijection maps a
/// source ID into this link's namespace, retaining the UUID version/variant.
pub fn source_element_id(link: ElementId, projected: ElementId) -> ElementId {
    let mask = 0xffffffffffff0fff3fffffffffffffffu128;
    ElementId(uuid::Uuid::from_u128(
        projected.0.as_u128() ^ (link.0.as_u128() & mask),
    ))
}

/// Project only a source's model elements. Match every kind explicitly so a
/// new one cannot silently disappear. UUIDs in names and notes are just text.
pub fn project_element(
    mut e: Element,
    link: ElementId,
    levels: &HashMap<ElementId, ElementId>,
) -> Option<Element> {
    use crate::{parts, ElementKind::*, TypeParams, WallTop};
    let map = |id: &mut ElementId| {
        if *id != ElementId::NIL {
            *id = levels
                .get(id)
                .copied()
                .unwrap_or_else(|| source_element_id(link, *id));
        }
    };
    let optional = |id: &mut Option<ElementId>| id.iter_mut().for_each(map);
    let top = |top: &mut WallTop| {
        if let WallTop::UpToLevel { level, .. } = top {
            map(level);
        }
    };
    match &mut e.kind {
        View(_) | Sheet(_) | Viewport(_) | Dimension(_) | Tag(_) | Note(_) | TextStyle(_)
        | SheetTemplate(_) | Guide(_) | Units(_) | Project(_) | Reference(_) | PaperMark(_)
        | MarkRules(_) | StylePack(_) | CropBox(_) | Detail(_) => return None,
        Level(_) if levels.contains_key(&e.id) => return None,
        Level(_) | GridGroup(_) | Material(_) => {}
        Grid(g) => {
            optional(&mut g.group);
            g.levels.iter_mut().for_each(map);
        }
        Wall(w) => {
            map(&mut w.level);
            optional(&mut w.material);
            optional(&mut w.assembly);
            top(&mut w.top);
            w.attach_top.iter_mut().for_each(map);
        }
        Slab(s) => {
            map(&mut s.level);
            optional(&mut s.material);
            optional(&mut s.assembly);
        }
        Opening(o) => {
            map(&mut o.host);
            optional(&mut o.material);
        }
        FreeMesh(m) => {
            optional(&mut m.level);
            optional(&mut m.material);
        }
        Sketch(s) => optional(&mut s.level),
        Cut(c) => {
            map(&mut c.target);
            map(&mut c.cutter);
        }
        Column(c) => {
            map(&mut c.level);
            optional(&mut c.material);
            top(&mut c.top);
        }
        Beam(b) => {
            map(&mut b.level);
            optional(&mut b.material);
        }
        Roof(r) => {
            map(&mut r.level);
            optional(&mut r.material);
            optional(&mut r.assembly);
        }
        Stair(s) => {
            map(&mut s.level);
            optional(&mut s.material);
            optional(&mut s.typical);
            let finish = |f: &mut crate::members::StairFinish| {
                optional(&mut f.tread_material);
                optional(&mut f.riser_material);
            };
            finish(&mut s.finish);
            if let Some(saved) = &mut s.as_steps {
                finish(&mut saved.finish);
            }
        }
        Railing(r) => {
            map(&mut r.level);
            optional(&mut r.material);
            if let Some(stair) = &mut r.stair {
                map(&mut stair.stair);
            }
        }
        Assembly(a) => {
            for layer in &mut a.layers {
                optional(&mut layer.material);
            }
        }
        ElementType(t) => match &mut t.params {
            TypeParams::Wall(w) => {
                optional(&mut w.material);
                optional(&mut w.assembly);
            }
            TypeParams::Slab(s) | TypeParams::Roof(s) => {
                optional(&mut s.material);
                optional(&mut s.assembly);
            }
            TypeParams::Door(o) | TypeParams::Window(o) => optional(&mut o.material),
            TypeParams::Column(c) => optional(&mut c.material),
            TypeParams::Beam(b) => optional(&mut b.material),
            TypeParams::Footing(f) => optional(&mut f.material),
            TypeParams::Object(o) => {
                for p in &mut o.parts {
                    optional(&mut p.material);
                }
            }
        },
        Shaft(s) => {
            map(&mut s.level);
            optional(&mut s.top_level);
            optional(&mut s.stair);
        }
        Object(o) => map(&mut o.level),
        Footing(f) => {
            map(&mut f.level);
            optional(&mut f.material);
            optional(&mut f.host);
        }
        Part(p) => {
            map(&mut p.level);
            optional(&mut p.material);
            if let parts::Form::Sweep {
                path: parts::Path::Wall { wall, .. },
                ..
            } = &mut p.form
            {
                map(wall);
            }
        }
        Site(s) => {
            map(&mut s.level);
            optional(&mut s.material);
            if let crate::SiteForm::Pad { walls, .. } = &mut s.form {
                for (_, wall) in walls {
                    map(wall);
                }
            }
        }
        Room(r) => map(&mut r.level),
        RoomSeparator(s) => map(&mut s.level),
        Ceiling(c) => {
            map(&mut c.level);
            optional(&mut c.material);
            optional(&mut c.room);
        }
        Join(j) => {
            map(&mut j.a);
            map(&mut j.b);
        }
    }
    map(&mut e.id);
    if let Some(t) = &mut e.of_type {
        map(&mut t.id);
    }
    Some(e)
}
