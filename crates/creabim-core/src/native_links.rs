//! Per-source identities for read-only native project links.
use crate::{Element, ElementId, ElementKind};
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, collections::HashMap, path::PathBuf};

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

struct SourceIds {
    link: ElementId,
    levels: HashMap<ElementId, ElementId>,
}

thread_local! {
    static SOURCE: RefCell<Option<SourceIds>> = const { RefCell::new(None) };
}

/// Scope UUID translation to the source's typed ElementId fields. A UUID in
/// a name, note, material parameter or IFC source string stays unchanged.
pub fn with_source_ids<T>(
    link: ElementId,
    levels: HashMap<ElementId, ElementId>,
    read: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<SourceIds>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SOURCE.with(|slot| slot.replace(self.0.take()));
        }
    }
    let _restore = Restore(SOURCE.with(|slot| slot.replace(Some(SourceIds { link, levels }))));
    read()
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

pub(crate) fn map_read_id(id: ElementId) -> ElementId {
    SOURCE.with_borrow(|source| match source {
        Some(source) if id != ElementId::NIL => source
            .levels
            .get(&id)
            .copied()
            .unwrap_or_else(|| source_element_id(source.link, id)),
        _ => id,
    })
}
