//! The message list as the widgets show it while rows animate: [`ListMotion`] keeps the rows of
//! the list model, the [`MotionSet`], the mark-read transitions and the touchpad swipe together.
//!
//! The snapshot drops a deleted row at once, but the row must stay in the list model until its
//! collapse has finished. [`ListMotion::update`] therefore merges the snapshot rows with the rows
//! that are still animating out (at their old position) and returns the [`Splice`] for the
//! `gio::ListStore`; [`ListMotion::tick`] removes them once [`MotionEvent::Removed`] arrives.
//! It also recognises what happened to a row between two snapshots:
//!
//! | Change | Animation |
//! |---|---|
//! | the user deleted / archived / marked spam ([`ListMotion::leave`], called before the dispatch) | leave + collapse |
//! | a row that is animating out (or a recent tombstone) comes back: undo, or `OpFailed` revert | spring back |
//! | a new row appears above the previous first row of the same view (new mail) | expand + highlight |
//! | `unread` flipped | mark read / unread transition |
//! | anything in another view, or the first load | none |
//!
//! Glue protocol: `update` on every render, `leave` before dispatching a leave op, `tick` on each
//! frame while [`is_animating`](ListMotion::is_animating), [`visual`](ListMotion::visual) and
//! [`read_visual`](ListMotion::read_visual) for every bound row.

use super::RowVm;
use super::diff::{Splice, diff};
use crate::motion::{
    LeaveKind, MotionEvent, MotionPrefs, MotionSet, Phase, ReadTransition, ReadVisual, RowVisual,
    SwipeModel, SwipeRelease,
};
use std::collections::{BTreeMap, HashSet};
use tailbox_core::{MessageId, Timestamp, View};

/// Rows of the list model plus every running animation.
#[derive(Debug, Clone)]
pub struct ListMotion {
    set: MotionSet,
    reads: BTreeMap<MessageId, ReadTransition>,
    swipe: Option<(MessageId, SwipeModel)>,
    view: Option<View>,
    /// What the list model holds.
    shown: Vec<RowVm>,
    /// `unread` of every row of the last snapshot.
    current: BTreeMap<MessageId, bool>,
}

impl Default for ListMotion {
    fn default() -> Self {
        Self::new(MotionPrefs::default())
    }
}

impl ListMotion {
    /// Empty list.
    pub fn new(prefs: MotionPrefs) -> Self {
        Self {
            set: MotionSet::new(prefs),
            reads: BTreeMap::new(),
            swipe: None,
            view: None,
            shown: Vec::new(),
            current: BTreeMap::new(),
        }
    }

    /// Current motion preference.
    pub const fn prefs(&self) -> MotionPrefs {
        self.set.prefs()
    }

    /// Change the motion preference; turning motion off finishes everything on the next tick.
    pub fn set_prefs(&mut self, prefs: MotionPrefs) {
        self.set.set_prefs(prefs);
        if let Some((_, s)) = &mut self.swipe {
            s.set_prefs(prefs);
        }
        if !prefs.enabled {
            self.reads.clear();
        }
    }

    /// The rows the list model holds, in order.
    pub fn shown(&self) -> &[RowVm] {
        &self.shown
    }

    fn replace_shown(&mut self, rows: Vec<RowVm>) -> Splice {
        let splice = diff(&self.shown, &rows);
        self.shown = rows;
        splice
    }

    /// Show `rows` without animation (search results). The next [`update`](Self::update)
    /// starts from scratch, as after a view change.
    pub fn show_static(&mut self, rows: &[RowVm]) -> Splice {
        self.set.clear();
        self.reads.clear();
        self.swipe = None;
        self.view = None;
        self.current = rows.iter().map(|r| (r.id.clone(), r.unread)).collect();
        self.replace_shown(rows.to_vec())
    }

    /// A new snapshot of `view` with `rows`: start the animations it implies and return how the
    /// list model must change.
    pub fn update(&mut self, view: &View, rows: &[RowVm], now: Timestamp) -> Splice {
        if self.view.as_ref() != Some(view) {
            self.set.clear();
            self.reads.clear();
            self.swipe = None;
            self.view = Some(view.clone());
            self.current = rows.iter().map(|r| (r.id.clone(), r.unread)).collect();
            return self.replace_shown(rows.to_vec());
        }
        let first_load = self.current.is_empty();
        let new_ids: HashSet<&MessageId> = rows.iter().map(|r| &r.id).collect();

        // Rows that left the snapshot: keep them while they animate out.
        let gone: Vec<MessageId> = self
            .current
            .keys()
            .filter(|id| !new_ids.contains(id))
            .cloned()
            .collect();
        for id in &gone {
            self.set.sync_removed(id);
            self.reads.remove(id);
        }

        // Rows that joined: undo / revert, or new mail at the top.
        let first_kept = rows.iter().position(|r| self.current.contains_key(&r.id));
        for (i, r) in rows.iter().enumerate() {
            if let Some(&was_unread) = self.current.get(&r.id) {
                if was_unread != r.unread {
                    let t = ReadTransition::new(now, !r.unread, self.prefs());
                    self.reads.insert(r.id.clone(), t);
                }
                continue;
            }
            match self.set.phase(&r.id) {
                Some(Phase::Leaving { .. } | Phase::Collapsing { .. } | Phase::Removed { .. }) => {
                    self.set.undo(&r.id, now);
                }
                _ if !first_load && first_kept.is_some_and(|k| i < k) => {
                    self.set.insert(&r.id, now);
                }
                _ => {}
            }
        }

        // Merge: snapshot rows plus held rows after their previous predecessor.
        let mut out = rows.to_vec();
        let mut anchor: Option<MessageId> = None;
        for row in &self.shown {
            if new_ids.contains(&row.id) {
                anchor = Some(row.id.clone());
            } else if self.set.holds_row(&row.id) {
                let pos = anchor
                    .as_ref()
                    .and_then(|a| out.iter().position(|r| &r.id == a))
                    .map_or(0, |p| p + 1);
                out.insert(pos, row.clone());
                anchor = Some(row.id.clone());
            }
        }
        self.current = rows.iter().map(|r| (r.id.clone(), r.unread)).collect();
        self.replace_shown(out)
    }

    /// The user is about to dispatch a leave op on `ids`: start their leave animations.
    pub fn leave(&mut self, kind: LeaveKind, ids: &[MessageId], now: Timestamp) {
        for id in ids {
            self.set.start(kind, id, now);
        }
    }

    /// Advance every animation to `now`; returns the list model change (rows whose collapse
    /// finished are removed).
    pub fn tick(&mut self, now: Timestamp) -> Splice {
        let events = self.set.tick(now);
        self.reads.retain(|_, r| !r.is_done(now));
        if let Some((_, s)) = &mut self.swipe {
            s.tick(now);
            if !s.is_active() {
                self.swipe = None;
            }
        }
        let mut removed = HashSet::new();
        for e in events {
            if let MotionEvent::Removed(id) = e {
                if self.current.contains_key(&id) {
                    // Still in the snapshot (the op was never applied): show it at rest.
                    self.set.forget(&id);
                } else {
                    removed.insert(id);
                }
            }
        }
        if removed.is_empty() {
            return diff(&self.shown, &self.shown);
        }
        let rows = self
            .shown
            .iter()
            .filter(|r| !removed.contains(&r.id))
            .cloned()
            .collect();
        self.replace_shown(rows)
    }

    /// What to apply to the row of `id` at `now`. A swipe in progress wins over a resting row.
    pub fn visual(&self, id: &MessageId, now: Timestamp) -> RowVisual {
        match &self.swipe {
            Some((sid, s)) if sid == id && self.set.phase(id).is_none() => s.visual(now),
            _ => self.set.visual(id, now),
        }
    }

    /// Unread dot and subject weight of the row of `id`, which is `unread` now.
    pub fn read_visual(&self, id: &MessageId, unread: bool, now: Timestamp) -> ReadVisual {
        match self.reads.get(id) {
            Some(t) => t.visual(now),
            None if unread => ReadVisual::UNREAD,
            None => ReadVisual::READ,
        }
    }

    /// True while something moves (the glue keeps its frame clock running).
    pub fn is_animating(&self) -> bool {
        self.set.is_animating()
            || !self.reads.is_empty()
            || self
                .swipe
                .as_ref()
                .is_some_and(|(_, s)| s.deadline().is_some())
    }

    /// The earliest end of a running animation.
    pub fn next_deadline(&self) -> Option<Timestamp> {
        let reads = self.reads.values().map(ReadTransition::end);
        let swipe = self.swipe.as_ref().and_then(|(_, s)| s.deadline());
        self.set
            .next_deadline()
            .into_iter()
            .chain(reads)
            .chain(swipe)
            .min()
    }

    /// Touchpad scroll of `dx` pixels (positive moves the row right) over the row of `id`,
    /// `width` pixels wide. Rows that are animating ignore it; a swipe on another row is dropped.
    pub fn swipe_update(&mut self, id: &MessageId, dx: f64, width: f64, now: Timestamp) {
        if self.set.phase(id).is_some() || !self.current.contains_key(id) {
            return;
        }
        if self.swipe.as_ref().is_none_or(|(sid, _)| sid != id) {
            self.swipe = Some((id.clone(), SwipeModel::new(self.prefs())));
        }
        if let Some((_, s)) = &mut self.swipe {
            s.update(dx, width, now);
        }
    }

    /// The action a release of the swipe on `id` would commit now.
    pub fn swipe_armed(&self, id: &MessageId, now: Timestamp) -> Option<LeaveKind> {
        match &self.swipe {
            Some((sid, s)) if sid == id => s.armed(now),
            _ => None,
        }
    }

    /// Fingers lifted on `id`. With `commit` (the glue checked [`swipe_armed`](Self::swipe_armed)
    /// and is about to dispatch the action) the leave animation continues from the swipe;
    /// otherwise the row springs back. Returns `true` if it committed.
    pub fn swipe_release(&mut self, id: &MessageId, now: Timestamp, commit: bool) -> bool {
        let Some((sid, s)) = &mut self.swipe else {
            return false;
        };
        if sid != id {
            return false;
        }
        if !commit {
            s.cancel(now);
            return false;
        }
        // Below the threshold `release` springs back by itself.
        let SwipeRelease::Commit { kind, reveal } = s.release(now) else {
            return false;
        };
        let id = id.clone();
        self.swipe = None;
        self.set.start_from_swipe(kind, &id, now, reveal);
        true
    }
}

#[cfg(test)]
mod tests;
