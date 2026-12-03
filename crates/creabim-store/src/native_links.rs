//! Read native BIM objects at their authored coordinates, without importing the
//! source's drawings, project settings, or edit history into the coordinator.
pub use creabim_core::native_links::NativeLink;
use creabim_core::{Document, Element, ElementId, ElementKind, Model, Op, Step};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const KEY: &str = "native_project_links";

pub fn links(doc: &Document) -> &[NativeLink] {
    doc.model().native_links()
}

fn absolute(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    // Save As may name a new file through a directory symlink (e.g. /var
    // on macOS). Resolve its parent before computing a portable relative path.
    if let Some((folder, name)) = path.parent().zip(path.file_name()) {
        if let Ok(real) = folder.canonicalize() {
            return real.join(name);
        }
    }
    std::path::absolute(path).unwrap_or_else(|_| path.to_owned())
}

/// Path to show or save for a source, accounting for the current host location.
pub fn relative(host: &Path, source: &Path) -> PathBuf {
    let host = absolute(host);
    let folder = host.parent().unwrap_or(&host);
    let mut base = folder.components().peekable();
    let mut dest = source.components().peekable();
    if base.peek() != dest.peek() {
        return source.to_owned();
    }
    while base.peek().is_some() && base.peek() == dest.peek() {
        base.next();
        dest.next();
    }
    let mut path = PathBuf::new();
    for _ in base {
        path.push("..");
    }
    path.extend(dest);
    path
}

fn same_file(a: &Path, b: &Path) -> bool {
    let same_path = absolute(a) == absolute(b);
    #[cfg(unix)]
    if !same_path {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(a), Ok(b)) = (a.metadata(), b.metadata()) {
            return a.dev() == b.dev() && a.ino() == b.ino();
        }
    }
    same_path
}

fn source_path(host: &Path, source: &Path) -> Result<PathBuf, String> {
    let path = source
        .canonicalize()
        .map_err(|e| format!("{}: {e}", source.display()))?;
    if same_file(&path, host) {
        return Err("A project cannot link to itself.".into());
    }
    if !path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("creabim"))
    {
        return Err("Choose a native .creabim project.".into());
    }
    Ok(path)
}

pub fn attach(doc: &mut Document, host: &Path, source: &Path) -> Result<ElementId, String> {
    let resolved = source_path(host, source)?;
    if links(doc)
        .iter()
        .any(|link| same_file(&link.resolved, &resolved))
    {
        return Err("This project is already linked.".into());
    }
    let id = ElementId::new();
    let link = NativeLink {
        id,
        path: relative(host, &resolved),
        resolved,
        loaded: true,
        error: None,
        anchors: vec![],
    };
    update(doc, id, Some(link))?;
    Ok(id)
}

fn find(doc: &Document, id: ElementId) -> Result<NativeLink, String> {
    links(doc)
        .iter()
        .find(|l| l.id == id)
        .cloned()
        .ok_or_else(|| "Unknown project link.".into())
}

fn load_source(doc: &mut Document, host: &Path, mut link: NativeLink) -> Result<(), String> {
    link.resolved = source_path(host, &link.resolved)?;
    link.path = relative(host, &link.resolved);
    link.loaded = true;
    update(doc, link.id, Some(link))
}

/// Suspend a source without detaching its identity, or read it again in place.
/// Failure to activate a suspended source leaves the prior composition intact.
pub fn set_loaded(
    doc: &mut Document,
    host: &Path,
    id: ElementId,
    loaded: bool,
) -> Result<(), String> {
    let mut link = find(doc, id)?;
    if link.loaded == loaded {
        return Ok(());
    }
    if loaded {
        return load_source(doc, host, link);
    }
    link.loaded = false;
    link.anchors = local_anchors(doc)
        .remove(&id)
        .unwrap_or_default()
        .into_iter()
        .collect();
    update(doc, id, Some(link))
}

pub fn reload(doc: &mut Document, host: &Path, id: ElementId) -> Result<(), String> {
    let link = find(doc, id)?;
    if !link.loaded {
        return Ok(());
    }
    let result = load_source(doc, host, link);
    if let Err(message) = &result {
        doc.report_link_error(id, message.clone());
    }
    result
}

pub fn relocate(
    doc: &mut Document,
    host: &Path,
    id: ElementId,
    source: &Path,
) -> Result<(), String> {
    let mut link = find(doc, id)?;
    link.resolved = source_path(host, source)?;
    if links(doc)
        .iter()
        .any(|l| l.id != id && same_file(&l.resolved, &link.resolved))
    {
        return Err("This project is already linked.".into());
    }
    link.path = relative(host, &link.resolved);
    update(doc, id, Some(link))
}

pub fn remove(doc: &mut Document, id: ElementId) -> Result<(), String> {
    find(doc, id)?;
    update(doc, id, None)
}

fn history_elements(steps: &[Step]) -> impl Iterator<Item = &Element> {
    steps
        .iter()
        .flat_map(|step| step.tx.ops.iter())
        .flat_map(|op| match op {
            Op::Insert(e) | Op::Remove(e) => [Some(e), None],
            Op::Replace { before, after } => [Some(before), Some(after)],
        })
        .flatten()
}

fn update(
    doc: &mut Document,
    id: ElementId,
    replacement: Option<NativeLink>,
) -> Result<(), String> {
    let model = doc.model();
    let local_levels: Vec<_> = model
        .local_elements()
        .filter(|e| matches!(e.kind, ElementKind::Level(_)))
        .collect();
    let mut origins = HashMap::new();
    let mut elements = Vec::new();
    for e in model.iter() {
        if let Some(owner) = model.native_link_of(e.id) {
            if owner == id {
                continue;
            }
            origins.insert(e.id, owner);
        }
        elements.push(e.clone());
    }
    let mut sources = model.native_links().to_vec();
    let previous = sources.iter().position(|l| l.id == id);
    if let Some(i) = previous {
        sources.remove(i);
    }
    for l in sources.iter().filter(|l| !l.loaded || l.error.is_some()) {
        for a in &l.anchors {
            origins.insert(*a, l.id);
        }
    }
    if let Some(mut l) = replacement {
        if l.loaded {
            for e in read_objects(&l, &local_levels)? {
                origins.insert(e.id, id);
                elements.push(e);
            }
        } else {
            for anchor in &l.anchors {
                origins.insert(*anchor, id);
            }
        }
        l.error = None;
        sources.insert(previous.unwrap_or(sources.len()), l);
    }
    if previous.is_some() {
        // An older local edit must remain replayable after the change as well.
        for e in model
            .local_elements()
            .chain(history_elements(doc.undo_steps()))
            .chain(history_elements(doc.redo_steps()))
        {
            if e.references()
                .iter()
                .any(|r| model.native_link_of(*r) == Some(id) && !origins.contains_key(r))
            {
                return Err(format!(
                    "{} or its edit history still references an element removed from this link.",
                    e.name
                ));
            }
        }
    }
    let mut combined =
        Model::from_linked_elements(elements, sources, origins).map_err(|e| e.to_string())?;
    combined.set_ifc_data(model.ifc_data().clone());
    doc.set_linked_model(combined);
    Ok(())
}

fn read_objects(link: &NativeLink, levels: &[&Element]) -> Result<Vec<Element>, String> {
    fn read(link: &NativeLink, levels: &[&Element]) -> crate::Result<Vec<Element>> {
        let mut conn =
            Connection::open_with_flags(&link.resolved, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        crate::schema::check_and_migrate(&mut conn)?;
        let tx = conn.transaction()?;
        if !read_manifest(&tx)?.is_empty() {
            return Err(crate::StoreError::Corrupt(
                "nested native project links are not supported".into(),
            ));
        }
        let mut query = tx.prepare("SELECT data FROM elements WHERE kind='Level' ORDER BY ord")?;
        let heights: HashMap<_, _> = levels
            .iter()
            .filter_map(|e| match &e.kind {
                ElementKind::Level(l) => Some((e.id, l.height)),
                _ => None,
            })
            .collect();
        let mut aliases = HashMap::new();
        for row in query.query_map([], |r| r.get::<_, String>(0))? {
            let e: Element = crate::from_json(&row?)?;
            if let ElementKind::Level(l) = &e.kind {
                if let Some(id) =
                    creabim_core::native_links::matching_level(levels, e.id, &e.name, l.elevation)
                {
                    if (heights[&id] - l.height).abs() < 1e-7 {
                        aliases.insert(e.id, id);
                    }
                }
            }
        }
        let merged: HashSet<_> = aliases.values().copied().collect();
        let mut query = tx.prepare("SELECT data FROM elements WHERE kind IN ('Level','Grid','GridGroup','Wall','Slab','Opening','FreeMesh','Sketch','Material','Cut','Column','Beam','Roof','Stair','Railing','Assembly','ElementType','Shaft','Object','Footing','Part','Site','Room','RoomSeparator','Ceiling','Join') ORDER BY ord")?;
        creabim_core::native_links::with_source_ids(link.id, aliases, || {
            let mut out = Vec::new();
            for row in query.query_map([], |r| r.get::<_, String>(0))? {
                let e: Element = crate::from_json(&row?)?;
                if matches!(e.kind, ElementKind::Level(_)) && merged.contains(&e.id) {
                    continue;
                }
                out.push(e);
            }
            Ok(out)
        })
    }
    read(link, levels).map_err(|e| format!("{}: {e}", link.resolved.display()))
}

fn read_manifest(conn: &Connection) -> crate::Result<Vec<NativeLink>> {
    let data: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key=?1", [KEY], |r| r.get(0))
        .optional()?;
    match data {
        Some(s) => crate::from_json(&s),
        None => Ok(vec![]),
    }
}

pub(crate) fn materialize(
    conn: &Connection,
    host: &Path,
    mut elements: Vec<Element>,
) -> crate::Result<Model> {
    let mut sources = read_manifest(conn)?;
    if sources.is_empty() {
        return Ok(Model::from_elements(elements)?);
    }
    let local_levels: Vec<_> = elements
        .iter()
        .filter(|e| matches!(e.kind, ElementKind::Level(_)))
        .cloned()
        .collect();
    let levels: Vec<_> = local_levels.iter().collect();
    let host = absolute(host);
    let mut origins = HashMap::new();
    for l in &mut sources {
        l.resolved = host.parent().unwrap_or(&host).join(&l.path);
        if !l.loaded {
            for anchor in &l.anchors {
                origins.insert(*anchor, l.id);
            }
            continue;
        }
        l.resolved = absolute(&l.resolved);
        let read = if same_file(&l.resolved, &host) {
            Err("A project cannot link to itself.".into())
        } else {
            read_objects(l, &levels)
        };
        match read {
            Ok(objects)
                if l.anchors.is_empty() || {
                    let ids: HashSet<_> = objects.iter().map(|e| e.id).collect();
                    l.anchors.iter().all(|a| ids.contains(a))
                } =>
            {
                for e in objects {
                    origins.insert(e.id, l.id);
                    elements.push(e);
                }
            }
            other => {
                l.error = Some(other.err().unwrap_or_else(|| {
                    "The source no longer contains elements referenced by the coordinator.".into()
                }));
                for a in &l.anchors {
                    origins.insert(*a, l.id);
                }
            }
        }
    }
    Ok(Model::from_linked_elements(elements, sources, origins)?)
}

fn local_anchors(doc: &Document) -> HashMap<ElementId, HashSet<ElementId>> {
    let model = doc.model();
    let mut used: HashMap<ElementId, HashSet<ElementId>> = HashMap::new();
    for e in model
        .local_elements()
        .chain(history_elements(doc.undo_steps()))
        .chain(history_elements(doc.redo_steps()))
    {
        for r in e.references() {
            if let Some(owner) = model.native_link_of(r) {
                used.entry(owner).or_default().insert(r);
            }
        }
    }
    used
}

pub(crate) fn manifest(doc: &Document, host: &Path) -> crate::Result<String> {
    let mut sources = links(doc).to_vec();
    if sources.is_empty() {
        return Ok(String::new());
    }
    let mut used = local_anchors(doc);
    for l in &mut sources {
        if same_file(host, &l.resolved) {
            return Err(crate::StoreError::Corrupt(
                "saving over a linked source would overwrite its independent model".into(),
            ));
        }
        l.path = relative(host, &l.resolved);
        l.anchors = used.remove(&l.id).unwrap_or_default().into_iter().collect();
        l.anchors.sort_unstable();
    }
    crate::to_json(&sources)
}

pub(crate) fn write_manifest(conn: &Connection, doc: &Document, json: &str) -> crate::Result<()> {
    let version = if json.is_empty() {
        conn.execute("DELETE FROM meta WHERE key = ?1", [KEY])?;
        crate::FORMAT_VERSION
    } else {
        crate::set_meta(conn, KEY, json)?;
        if links(doc).iter().all(|link| link.loaded) {
            crate::schema::LINKED_VERSION
        } else {
            crate::schema::LOAD_STATE_VERSION
        }
    };
    // Older readers must refuse a coordinator, rather than emitting a partial
    // building or discarding its links on the next save.
    conn.pragma_update(None, "user_version", version)?;
    crate::set_meta(conn, "format_version", &version.to_string())
}
