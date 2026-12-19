use crate::{Element, ElementId, Model, ModelError, Transaction};
use std::sync::atomic::{AtomicU64, Ordering};

/// Identity of one undo step's content. A new id is issued whenever a step is
/// committed or amended, so a persistence layer can tell which steps changed
/// since it last looked by comparing ids instead of whole transactions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StepId(u64);

impl StepId {
    /// Ids are unique across every document in the process, so a store
    /// mirroring one document never confuses its steps with another's.
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        StepId(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// One entry of the undo or redo stack.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub id: StepId,
    pub tx: Transaction,
}

impl Step {
    fn new(tx: Transaction) -> Self {
        Self {
            id: StepId::next(),
            tx,
        }
    }
}

/// A model plus its edit history. All edits go through [`Document::commit`].
#[derive(Debug, Default)]
pub struct Document {
    model: Model,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// The phase being worked in: what is added is built in it (see
    /// [`crate::phases::stamp`]). None adds things as they are given.
    working: Option<u32>,
    /// The option being worked in; none is what every option shares.
    working_option: Option<u32>,
    /// While an option is worked in, refuse changes to what all options
    /// share (see [`crate::phases::held_change`]).
    hold_shared: bool,
    /// A change to existing work from a later phase alters it there (see
    /// [`crate::phases::alter`]) instead of correcting the survey.
    alter_existing: bool,
    /// How many elements were altered so, since last asked.
    altered: usize,
}

/// Settles what only the geometry can work out after each change, in the
/// same undo step: set once by the app (a road following the ground takes
/// its levels from the ground under it). The core can't build the ground.
pub static SITE_SETTLE: std::sync::OnceLock<fn(&Model, &Transaction) -> Transaction> =
    std::sync::OnceLock::new();

impl Document {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_model(model: Model) -> Self {
        Self {
            model,
            ..Self::default()
        }
    }

    /// Rebuild a document with its history, e.g. when loading a saved project.
    /// `undo` and `redo` are ordered like the live stacks: the next step to
    /// undo (or redo) is last. Every step is replayed on a scratch copy of the
    /// model first, so a damaged history is reported here rather than making a
    /// later [`Document::undo`] panic.
    pub fn from_parts(
        model: Model,
        undo: Vec<Transaction>,
        redo: Vec<Transaction>,
    ) -> Result<Self, ModelError> {
        // The host's history predates the links. Validate it against its own
        // elements; a projected wall must not prevent replaying an old level
        // creation. Linked targets of local tags remain known by owner.
        let mut scratch = model.history_scratch();
        for tx in undo.iter().rev() {
            tx.inverse().apply(&mut scratch)?;
        }
        for tx in undo.iter().chain(redo.iter().rev()) {
            tx.apply(&mut scratch)?;
        }
        Ok(Self {
            model,
            undo: undo.into_iter().map(Step::new).collect(),
            redo: redo.into_iter().map(Step::new).collect(),
            working: None,
            working_option: None,
            hold_shared: false,
            alter_existing: false,
            altered: 0,
        })
    }

    /// Take the document apart into what [`Document::from_parts`] accepts.
    pub fn into_parts(self) -> (Model, Vec<Transaction>, Vec<Transaction>) {
        let txs = |v: Vec<Step>| v.into_iter().map(|s| s.tx).collect();
        (self.model, txs(self.undo), txs(self.redo))
    }

    pub fn model(&self) -> &Model {
        &self.model
    }

    /// Change only the projected sources, preserving the local edit journal.
    pub fn set_linked_model(&mut self, model: Model) {
        self.model = model;
    }

    /// Preserve the last good geometry but flag failed refreshes for drawing and export.
    pub fn report_link_error(&mut self, id: ElementId, message: String) {
        self.model.report_link_error(id, message);
    }

    /// The undo stack, oldest first; the next step to undo is last.
    pub fn undo_steps(&self) -> &[Step] {
        &self.undo
    }

    /// The redo stack; the next step to redo is last.
    pub fn redo_steps(&self) -> &[Step] {
        &self.redo
    }

    pub fn commit(&mut self, tx: Transaction) -> Result<(), ModelError> {
        if tx.ops.is_empty() {
            return Ok(());
        }
        self.check_native_links(&tx)?;
        let mut tx = tx;
        if let Some(w) = self.working {
            crate::phases::stamp(&self.model, &mut tx, w, self.working_option);
            if self.alter_existing {
                self.altered += crate::phases::alter(&self.model, &mut tx, w, self.working_option);
            }
        }
        self.check_held(&tx)?;
        self.apply_settled(&mut tx)?;
        self.undo.push(Step::new(tx));
        self.redo.clear();
        Ok(())
    }

    /// The phase being worked in, which what is added from now on is
    /// built in; none leaves added things as they are given.
    pub fn set_working_phase(&mut self, phase: Option<u32>) {
        self.working = phase;
    }

    pub fn working_phase(&self) -> Option<u32> {
        self.working
    }

    /// The option being worked in, which what is added from now on is
    /// built in alone; none is shared by every option.
    pub fn set_working_option(&mut self, option: Option<u32>) {
        self.working_option = option;
    }

    pub fn working_option(&self) -> Option<u32> {
        self.working_option
    }

    /// Hold what all options share while an option is worked in: a change
    /// to it is refused, so nothing common to the options moves by
    /// accident.
    pub fn set_hold_shared(&mut self, hold: bool) {
        self.hold_shared = hold;
    }

    /// Whether a change to existing work, made from a later phase, alters
    /// it there (the old comes down, the changed is built) or corrects the
    /// survey (it was always so, in every phase).
    pub fn set_alter_existing(&mut self, alter: bool) {
        self.alter_existing = alter;
    }

    /// How many elements have been altered since this was last asked.
    pub fn take_altered(&mut self) -> usize {
        std::mem::take(&mut self.altered)
    }

    fn check_held(&self, tx: &Transaction) -> Result<(), ModelError> {
        if self.hold_shared && self.working_option.is_some() {
            if let Some(id) = crate::phases::held_change(tx) {
                return Err(ModelError::Held(id, crate::phases::HELD.into()));
            }
        }
        Ok(())
    }

    /// Source revisions are installed by the loader. User edits and their undo
    /// history can change the coordinator's elements only.
    fn check_native_links(&self, tx: &Transaction) -> Result<(), ModelError> {
        if self.model.native_links().is_empty() {
            return Ok(());
        }
        let mut moved_levels = Vec::new();
        for op in &tx.ops {
            use crate::{ElementKind, Op};
            let element = match op {
                Op::Insert(e) | Op::Remove(e) => e,
                Op::Replace { after, .. } => after,
            };
            if self.model.native_link_of(element.id).is_some() {
                return Err(ModelError::Held(
                    element.id,
                    "Edit this element in its linked project.".into(),
                ));
            }
            if !matches!(op, Op::Remove(_)) {
                let linked = |id| self.model.native_link_of(id).is_some();
                let changes_source = match &element.kind {
                    ElementKind::Opening(o) => linked(o.host),
                    ElementKind::Cut(c) => linked(c.target),
                    ElementKind::Join(j) => linked(j.a) || linked(j.b),
                    _ => false,
                };
                if changes_source {
                    return Err(ModelError::Held(
                        element.id,
                        "Make openings, cuts and joins in the project that owns the element."
                            .into(),
                    ));
                }
            }
            match op {
                Op::Remove(e) if matches!(e.kind, ElementKind::Level(_)) => moved_levels.push(e.id),
                Op::Replace { before, after }
                    if matches!(
                        (&before.kind, &after.kind),
                        (ElementKind::Level(a), ElementKind::Level(b)) if a.elevation != b.elevation || a.height != b.height
                    ) =>
                {
                    moved_levels.push(before.id)
                }
                _ => {}
            }
        }
        if !moved_levels.is_empty() {
            for e in self
                .model
                .iter()
                .filter(|e| self.model.native_link_of(e.id).is_some())
            {
                if let Some(id) = e
                    .references()
                    .into_iter()
                    .find(|id| moved_levels.contains(id))
                {
                    return Err(ModelError::Held(
                        id,
                        "A linked project uses this level at its original elevation.".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Apply only automatic adjustments owned by the coordinator. A change
    /// to a linked element must arrive from its source file.
    fn apply_adjustments(&mut self, tx: &mut Transaction, mut extra: Transaction) {
        if !self.model.native_links().is_empty() {
            extra.ops.retain(|op| {
                let e = match op {
                    crate::Op::Insert(e) | crate::Op::Remove(e) => e,
                    crate::Op::Replace { after, .. } => after,
                };
                self.model.native_link_of(e.id).is_none()
            });
        }
        if !extra.ops.is_empty() && extra.apply(&mut self.model).is_ok() {
            tx.ops.extend(extra.ops);
        }
    }

    /// Apply `tx`, then what keeps walls in place around it (location
    /// lines, heights tied to levels; see [`crate::walls`]), added to `tx`
    /// so it all undoes as one step.
    fn apply_settled(&mut self, tx: &mut Transaction) -> Result<(), ModelError> {
        let kept = crate::walls::lines_kept(&self.model, tx);
        tx.apply(&mut self.model)?;
        let levels = crate::walls::touches_walls(tx);
        if !kept.is_empty() || levels {
            let extra = crate::walls::settle(&self.model, &kept, levels);
            self.apply_adjustments(tx, extra);
        }
        // instances mark what they now set for themselves (see crate::types)
        if crate::types::touches_instances(tx) {
            let extra = crate::types::settle(&self.model, tx);
            self.apply_adjustments(tx, extra);
        }
        // what the geometry works out for the site (a road following the
        // ground), when the app has said how
        if let Some(settle) = SITE_SETTLE.get() {
            let extra = settle(&self.model, tx);
            self.apply_adjustments(tx, extra);
        }
        // a stacked stair's copies follow the one edited
        let extra = crate::stairstack::settle(&self.model, tx);
        self.apply_adjustments(tx, extra);
        // a stair's well follows its stair
        let extra = crate::stairwell::settle(&self.model, tx);
        self.apply_adjustments(tx, extra);
        // held dimensions move the other end of what moved (the padlock)
        for round in crate::holds::settle(&self.model, tx) {
            self.apply_adjustments(tx, round);
        }
        Ok(())
    }

    /// Convenience: change one element through a closure, as one undo step.
    pub fn edit(
        &mut self,
        id: ElementId,
        label: &str,
        f: impl FnOnce(&mut Element),
    ) -> Result<(), ModelError> {
        let before = self.model.get(id).ok_or(ModelError::NotFound(id))?.clone();
        let mut after = before.clone();
        f(&mut after);
        if after == before {
            return Ok(());
        }
        self.commit(Transaction::new(label).replace(before, after))
    }

    /// Like [`Document::edit`], but merges into the previous undo step when it
    /// edited the same element under the same label. Dragging a value in the
    /// properties panel then undoes in one step, not one per frame.
    pub fn edit_merged(
        &mut self,
        id: ElementId,
        label: &str,
        f: impl FnOnce(&mut Element),
    ) -> Result<(), ModelError> {
        // (walls kept in place by the last edit come after its own op)
        let mergeable = self.redo.is_empty()
            && matches!(self.undo.last(), Some(Step { tx: t, .. }) if t.label == label
                && matches!(t.ops.first(), Some(crate::Op::Replace { after, .. }) if after.id == id)
                && t.ops.iter().all(|o| matches!(o, crate::Op::Replace { .. })));
        if !mergeable {
            return self.edit(id, label, f);
        }
        let current = self.model.get(id).ok_or(ModelError::NotFound(id))?.clone();
        let mut after = current.clone();
        f(&mut after);
        if after == current {
            return Ok(());
        }
        self.commit_merged(Transaction::new(label).replace(current, after))
    }

    /// Commit `tx`, folding it into the last step when that has the same
    /// label and both only replace elements: dragging a value in a field
    /// is then one undo step, even when it changes several elements.
    pub fn commit_merged(&mut self, tx: Transaction) -> Result<(), ModelError> {
        self.check_native_links(&tx)?;
        // a change that alters existing work is a step of its own
        if let (true, Some(w)) = (self.alter_existing, self.working) {
            let mut probe = tx.clone();
            if crate::phases::alter(&self.model, &mut probe, w, self.working_option) > 0 {
                return self.commit(tx);
            }
        }
        self.check_held(&tx)?;
        let replaces =
            |t: &Transaction| t.ops.iter().all(|o| matches!(o, crate::Op::Replace { .. }));
        let mergeable = self.redo.is_empty()
            && replaces(&tx)
            && matches!(self.undo.last(), Some(Step { tx: t, .. }) if t.label == tx.label && replaces(t));
        if !mergeable {
            return self.commit(tx);
        }
        if tx.ops.is_empty() {
            return Ok(());
        }
        let mut tx = tx;
        self.apply_settled(&mut tx)?;
        let step = self.undo.last_mut().expect("a step to merge into");
        // what each element was before the first edit, and is now
        let mut befores: Vec<Element> = vec![];
        for o in step.tx.ops.iter().chain(&tx.ops) {
            if let crate::Op::Replace { before, .. } = o {
                if !befores.iter().any(|b| b.id == before.id) {
                    befores.push(before.clone());
                }
            }
        }
        step.tx.ops = befores
            .into_iter()
            .filter_map(|before| {
                let after = self.model.get(before.id)?.clone();
                (after != before).then_some(crate::Op::Replace { before, after })
            })
            .collect();
        step.id = StepId::next();
        if step.tx.ops.is_empty() {
            self.undo.pop();
        }
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|s| s.tx.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|s| s.tx.label.as_str())
    }

    pub fn undo(&mut self) -> bool {
        let Some(step) = self.undo.last() else {
            return false;
        };
        let tx = step.tx.inverse();
        if self.check_native_links(&tx).is_err() {
            return false;
        }
        tx.apply(&mut self.model)
            .expect("undoing a committed transaction cannot fail");
        let step = self.undo.pop().unwrap();
        self.redo.push(step);
        true
    }

    /// Have everything drawn from the model made again ([`Model::redraw`]).
    pub fn redraw(&mut self) {
        self.model.redraw();
    }

    /// Take back the last edit for good, without offering it for redo: for
    /// a drag or a keyboard move that was cancelled.
    pub fn discard_last(&mut self) -> bool {
        let Some(tx) = self.undo.last() else {
            return false;
        };
        let tx = tx.tx.inverse();
        if self.check_native_links(&tx).is_err() {
            return false;
        }
        tx.apply(&mut self.model)
            .expect("undoing a committed transaction cannot fail");
        self.undo.pop();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(step) = self.redo.last() else {
            return false;
        };
        let tx = &step.tx;
        if self.check_native_links(tx).is_err() {
            return false;
        }
        tx.apply(&mut self.model)
            .expect("redoing an undone transaction cannot fail");
        let step = self.redo.pop().unwrap();
        self.undo.push(step);
        true
    }
}
