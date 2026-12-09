//! Optimistic application of operations to the lists, and their reversal.

use super::model::{AppState, Reader, SearchState, TrackedOp, View};
use crate::{Flags, MessageId, MessageSummary, OpKind};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Snapshot of one target message taken before an op changed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Original {
    id: MessageId,
    /// The row as it was (first list that held it).
    summary: Option<MessageSummary>,
    /// Views the row was removed from.
    views: Vec<View>,
    /// Search text and index the id had in the results.
    search: Option<(String, usize)>,
}

/// True when the op moves messages out of the current folder.
pub(super) const fn removes_rows(kind: &OpKind) -> bool {
    matches!(
        kind,
        OpKind::Delete | OpKind::Archive | OpKind::Spam | OpKind::NotSpam
    )
}

/// Flags to `(add, remove)` for flag ops.
pub(super) const fn flag_delta(kind: &OpKind) -> Option<(Flags, Flags)> {
    match kind {
        OpKind::MarkRead(true) => Some((Flags::SEEN, Flags::EMPTY)),
        OpKind::MarkRead(false) => Some((Flags::EMPTY, Flags::SEEN)),
        OpKind::Star(true) => Some((Flags::FLAGGED, Flags::EMPTY)),
        OpKind::Star(false) => Some((Flags::EMPTY, Flags::FLAGGED)),
        _ => None,
    }
}

/// The combined visible effect of all pending ops, applied to data arriving from the server.
#[derive(Debug, Default)]
pub(super) struct Overlay {
    hidden: HashSet<MessageId>,
    deltas: HashMap<MessageId, (Flags, Flags)>,
}

impl Overlay {
    pub(super) fn from_ops(ops: &[TrackedOp]) -> Self {
        let mut o = Self::default();
        for t in ops {
            if removes_rows(&t.op.kind) {
                o.hidden.extend(t.op.targets.iter().cloned());
            } else if let Some((add, rem)) = flag_delta(&t.op.kind) {
                for id in &t.op.targets {
                    let e = o.deltas.entry(id.clone()).or_default();
                    *e = (e.0.without(rem).with(add), e.1.without(add).with(rem));
                }
            }
        }
        o
    }

    pub(super) fn is_hidden(&self, id: &MessageId) -> bool {
        self.hidden.contains(id)
    }

    /// Apply the pending flag changes; returns false when the row must stay hidden.
    pub(super) fn apply(&self, m: &mut MessageSummary) -> bool {
        if self.is_hidden(&m.id) {
            return false;
        }
        self.apply_flags(m);
        true
    }

    fn apply_flags(&self, m: &mut MessageSummary) {
        if let Some((add, rem)) = self.deltas.get(&m.id) {
            m.flags = m.flags.apply(*add, *rem);
        }
    }
}

/// Change the lists as if the op had succeeded. Returns what is needed to revert it.
pub(super) fn apply(s: &mut AppState, kind: &OpKind, ids: &[MessageId]) -> Vec<Original> {
    let set: HashSet<&MessageId> = ids.iter().collect();
    let mut found: BTreeMap<MessageId, Original> = BTreeMap::new();
    if removes_rows(kind) {
        for (view, list) in &mut s.lists {
            for row in std::mem::take(&mut list.items) {
                if set.contains(&row.id) {
                    let o = found.entry(row.id.clone()).or_insert_with(|| Original {
                        id: row.id.clone(),
                        summary: None,
                        views: Vec::new(),
                        search: None,
                    });
                    o.views.push(view.clone());
                    o.summary.get_or_insert(row);
                } else {
                    list.items.push(row);
                }
            }
        }
        if matches!(s.search.state, SearchState::Searching | SearchState::Done) {
            for (i, id) in s.search.results.iter().enumerate() {
                if set.contains(id) {
                    let o = found.entry(id.clone()).or_insert_with(|| Original {
                        id: id.clone(),
                        summary: None,
                        views: Vec::new(),
                        search: None,
                    });
                    o.search = Some((s.search.text.clone(), i));
                }
            }
            s.search.results.retain(|id| !set.contains(id));
        }
        if s.selection
            .message
            .as_ref()
            .is_some_and(|m| set.contains(m))
        {
            s.selection.message = None;
            s.reader = Reader::None;
        }
        s.selection.multi.retain(|m| !set.contains(m));
        if s.selection.anchor.as_ref().is_some_and(|a| set.contains(a)) {
            s.selection.anchor = None;
        }
    } else if let Some((add, rem)) = flag_delta(kind) {
        for list in s.lists.values_mut() {
            for row in &mut list.items {
                if set.contains(&row.id) {
                    found.entry(row.id.clone()).or_insert_with(|| Original {
                        id: row.id.clone(),
                        summary: Some(row.clone()),
                        views: Vec::new(),
                        search: None,
                    });
                    row.flags = row.flags.apply(add, rem);
                }
            }
        }
    }
    found.into_values().collect()
}

/// Undo the optimistic change of `tracked` (which must already be removed from
/// `s.pending_ops`). Other pending ops keep applying on top of the restored rows.
pub(super) fn restore(s: &mut AppState, tracked: &TrackedOp) {
    let overlay = Overlay::from_ops(&s.pending_ops);
    if let Some((add, rem)) = flag_delta(&tracked.op.kind) {
        let bits = add.with(rem);
        let by_id: HashMap<&MessageId, &Original> =
            tracked.originals.iter().map(|o| (&o.id, o)).collect();
        for list in s.lists.values_mut() {
            for row in &mut list.items {
                if let Some(summary) = by_id.get(&row.id).and_then(|o| o.summary.as_ref()) {
                    let original_bits = Flags(summary.flags.0 & bits.0);
                    row.flags = row.flags.without(bits).with(original_bits);
                    overlay.apply_flags(row);
                }
            }
        }
        return;
    }
    let mut per_view: BTreeMap<View, Vec<MessageSummary>> = BTreeMap::new();
    for o in &tracked.originals {
        let Some(summary) = &o.summary else { continue };
        let mut row = summary.clone();
        if overlay.apply(&mut row) {
            for v in &o.views {
                per_view.entry(v.clone()).or_default().push(row.clone());
            }
        }
    }
    for (view, rows) in per_view {
        if let Some(list) = s.lists.get_mut(&view) {
            list.merge(rows);
        }
    }
    let mut hits: Vec<(usize, &MessageId)> = tracked
        .originals
        .iter()
        .filter_map(|o| {
            o.search
                .as_ref()
                .filter(|(text, _)| *text == s.search.text)
                .map(|(_, i)| (*i, &o.id))
        })
        .collect();
    hits.sort();
    if matches!(s.search.state, SearchState::Done) {
        for (i, id) in hits {
            if !overlay.is_hidden(id) && !s.search.results.contains(id) {
                let at = i.min(s.search.results.len());
                s.search.results.insert(at, id.clone());
            }
        }
    }
}
