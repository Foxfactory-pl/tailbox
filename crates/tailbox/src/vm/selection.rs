//! Multi-selection rules: what a click with Ctrl or Shift, `Ctrl+A` and a right click do.
//!
//! The widgets only read the modifier keys and dispatch what these functions return. Rows are
//! taken in the order the list shows them ([`visible_items`]), so everything also works in search
//! results. The state lives in the core `Selection` (`message`, `multi`, `anchor`).

use super::search::visible_items;
use crate::Snapshot;
use tailbox_core::{Action, MessageId};

/// How a row was clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickMode {
    /// No modifier: open the message.
    Plain,
    /// `Ctrl`: add the row to the selection or remove it.
    Toggle,
    /// `Shift` (also `Ctrl+Shift`): select the range from the anchor to the row.
    Range,
}

impl ClickMode {
    /// The mode for the held modifier keys.
    pub const fn from_modifiers(ctrl: bool, shift: bool) -> Self {
        if shift {
            Self::Range
        } else if ctrl {
            Self::Toggle
        } else {
            Self::Plain
        }
    }

    /// A narrow window slides to the reader pane only after a plain click.
    pub const fn opens_reader(self) -> bool {
        matches!(self, Self::Plain)
    }
}

/// The messages selected now: the multi selection, else the open message.
fn current(snap: &Snapshot) -> Vec<&MessageId> {
    let sel = &snap.app.selection;
    if sel.multi.is_empty() {
        sel.message.iter().collect()
    } else {
        sel.multi.iter().collect()
    }
}

/// The action for a click on the row of `id`, or `None` when the row is not in the list
/// (for example while it animates out).
pub fn click(snap: &Snapshot, id: &MessageId, mode: ClickMode) -> Option<Action> {
    let items = visible_items(snap);
    let clicked = items.iter().position(|m| &m.id == id)?;
    let plain = || Action::SelectMessage(Some(id.clone()));
    Some(match mode {
        ClickMode::Plain => plain(),
        ClickMode::Toggle => {
            let now = current(snap);
            let was_selected = now.contains(&id);
            let ids = items
                .iter()
                .map(|m| &m.id)
                .filter(|m| {
                    if *m == id {
                        !was_selected
                    } else {
                        now.contains(m)
                    }
                })
                .cloned()
                .collect();
            Action::SelectMessages {
                ids,
                anchor: Some(id.clone()),
            }
        }
        ClickMode::Range => {
            let sel = &snap.app.selection;
            let start = sel
                .anchor
                .as_ref()
                .or(sel.message.as_ref())
                .and_then(|a| items.iter().position(|m| &m.id == a).map(|i| (a, i)));
            let Some((anchor, from)) = start else {
                return Some(plain());
            };
            let (lo, hi) = if from <= clicked {
                (from, clicked)
            } else {
                (clicked, from)
            };
            Action::SelectMessages {
                ids: items[lo..=hi].iter().map(|m| m.id.clone()).collect(),
                anchor: Some(anchor.clone()),
            }
        }
    })
}

/// `Ctrl+A`: select every loaded row of the list. Does nothing on an empty list. The anchor
/// stays when its row is still shown, else it becomes the first row.
pub fn select_all(snap: &Snapshot) -> Option<Action> {
    let items = visible_items(snap);
    let first = items.first()?.id.clone();
    if items.len() == 1 {
        return Some(Action::SelectMessage(Some(first)));
    }
    let anchor = snap
        .app
        .selection
        .anchor
        .clone()
        .filter(|a| items.iter().any(|m| &m.id == a))
        .unwrap_or(first);
    Some(Action::SelectMessages {
        ids: items.iter().map(|m| m.id.clone()).collect(),
        anchor: Some(anchor),
    })
}

/// The messages a right-click menu on the row of `id` acts on: the whole multi selection when
/// the row belongs to it, else just that row.
pub fn menu_targets(snap: &Snapshot, id: &MessageId) -> Vec<MessageId> {
    let multi = &snap.app.selection.multi;
    if multi.contains(id) {
        multi.clone()
    } else {
        vec![id.clone()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{account, summary};
    use tailbox_core::{AccountId, reduce};

    const NOW: i64 = 1_800_000_000;

    fn id(uid: u32) -> MessageId {
        MessageId::new(AccountId::new("a"), "INBOX", 1, uid)
    }

    /// Account "a" with `n` INBOX rows, shown newest first: uid 1, 2, ... n.
    fn snap(n: u32) -> Snapshot {
        let mut s = Snapshot::default();
        reduce(
            &mut s.app,
            Action::AccountsLoaded(vec![account("a", "Work")]),
        );
        reduce(
            &mut s.app,
            Action::HeadersSynced {
                account: AccountId::new("a"),
                mailbox: "INBOX".into(),
                messages: (1..=n)
                    .map(|u| summary("a", u, NOW - i64::from(u) * 60, "s"))
                    .collect(),
                removed: vec![],
                end_reached: true,
                new_mail: false,
            },
        );
        s
    }

    fn apply(s: &mut Snapshot, a: Option<Action>) {
        reduce(&mut s.app, a.expect("an action"));
    }

    fn all_on(s: &mut Snapshot) {
        let a = select_all(s);
        apply(s, a);
    }

    fn click_on(s: &mut Snapshot, uid: u32, mode: ClickMode) {
        let a = click(s, &id(uid), mode);
        apply(s, a);
    }

    fn multi(s: &Snapshot) -> Vec<u32> {
        s.app.selection.multi.iter().map(|m| m.uid).collect()
    }

    #[test]
    fn modifiers_pick_the_mode() {
        assert_eq!(ClickMode::from_modifiers(false, false), ClickMode::Plain);
        assert_eq!(ClickMode::from_modifiers(true, false), ClickMode::Toggle);
        assert_eq!(ClickMode::from_modifiers(false, true), ClickMode::Range);
        assert_eq!(ClickMode::from_modifiers(true, true), ClickMode::Range);
        assert!(ClickMode::Plain.opens_reader());
        assert!(!ClickMode::Toggle.opens_reader());
        assert!(!ClickMode::Range.opens_reader());
    }

    #[test]
    fn plain_click_opens_and_anchors() {
        let mut s = snap(4);
        click_on(&mut s, 2, ClickMode::Plain);
        assert_eq!(s.app.selection.message, Some(id(2)));
        assert_eq!(s.app.selection.anchor, Some(id(2)));
    }

    #[test]
    fn clicks_on_rows_not_in_the_list_do_nothing() {
        let s = snap(2);
        for mode in [ClickMode::Plain, ClickMode::Toggle, ClickMode::Range] {
            assert_eq!(click(&s, &id(9), mode), None);
        }
    }

    #[test]
    fn toggle_from_nothing_selects_the_row() {
        let mut s = snap(4);
        click_on(&mut s, 3, ClickMode::Toggle);
        assert_eq!(s.app.selection.message, Some(id(3)));
        assert!(s.app.selection.multi.is_empty());
        assert_eq!(s.app.selection.anchor, Some(id(3)));
    }

    #[test]
    fn toggle_adds_to_the_open_message_and_to_a_multi_selection() {
        let mut s = snap(4);
        click_on(&mut s, 3, ClickMode::Plain);
        click_on(&mut s, 1, ClickMode::Toggle);
        assert_eq!(multi(&s), vec![1, 3]);
        assert_eq!(s.app.selection.message, None);
        assert_eq!(s.app.selection.anchor, Some(id(1)));
        click_on(&mut s, 4, ClickMode::Toggle);
        assert_eq!(multi(&s), vec![1, 3, 4]);
    }

    #[test]
    fn toggle_removes_down_to_one_and_to_none() {
        let mut s = snap(4);
        click_on(&mut s, 1, ClickMode::Plain);
        click_on(&mut s, 2, ClickMode::Toggle);
        click_on(&mut s, 3, ClickMode::Toggle);
        assert_eq!(multi(&s), vec![1, 2, 3]);
        click_on(&mut s, 2, ClickMode::Toggle);
        assert_eq!(multi(&s), vec![1, 3]);
        click_on(&mut s, 1, ClickMode::Toggle);
        // One row left: it is opened like a plain selection.
        assert!(s.app.selection.multi.is_empty());
        assert_eq!(s.app.selection.message, Some(id(3)));
        click_on(&mut s, 3, ClickMode::Toggle);
        assert_eq!(s.app.selection.message, None);
        assert!(s.app.selection.multi.is_empty());
    }

    #[test]
    fn range_runs_from_the_anchor_forwards_and_backwards() {
        let mut s = snap(5);
        click_on(&mut s, 2, ClickMode::Plain);
        click_on(&mut s, 4, ClickMode::Range);
        assert_eq!(multi(&s), vec![2, 3, 4]);
        // The anchor stays, so the next Shift+click re-ranges from it.
        assert_eq!(s.app.selection.anchor, Some(id(2)));
        click_on(&mut s, 1, ClickMode::Range);
        assert_eq!(multi(&s), vec![1, 2]);
        click_on(&mut s, 2, ClickMode::Range);
        assert_eq!(s.app.selection.message, Some(id(2)));
    }

    #[test]
    fn range_uses_the_open_message_when_there_is_no_anchor() {
        let mut s = snap(4);
        s.app.selection.message = Some(id(1));
        click_on(&mut s, 3, ClickMode::Range);
        assert_eq!(multi(&s), vec![1, 2, 3]);
    }

    #[test]
    fn range_without_a_usable_anchor_is_a_plain_click() {
        let mut s = snap(4);
        click_on(&mut s, 3, ClickMode::Range);
        assert_eq!(s.app.selection.message, Some(id(3)));
        // The anchor row is not in the list any more.
        s.app.selection.message = None;
        s.app.selection.anchor = Some(id(9));
        click_on(&mut s, 2, ClickMode::Range);
        assert_eq!(s.app.selection.message, Some(id(2)));
        assert_eq!(s.app.selection.anchor, Some(id(2)));
    }

    #[test]
    fn range_follows_the_order_of_search_results() {
        let mut s = snap(5);
        reduce(&mut s.app, Action::Search("q".into()));
        reduce(
            &mut s.app,
            Action::SearchResults {
                text: "q".into(),
                ids: vec![id(4), id(1), id(3)],
            },
        );
        reduce(
            &mut s.app,
            Action::SearchSummaries {
                text: "q".into(),
                messages: (1..=5)
                    .map(|u| summary("a", u, NOW - i64::from(u) * 60, "s"))
                    .collect(),
            },
        );
        click_on(&mut s, 4, ClickMode::Plain);
        click_on(&mut s, 3, ClickMode::Range);
        // 2 is not a hit; the range is 4, 1, 3 in result order.
        assert_eq!(s.app.selection.multi, vec![id(4), id(1), id(3)]);
    }

    #[test]
    fn select_all_cases() {
        let empty = snap(0);
        assert_eq!(select_all(&empty), None);

        let mut one = snap(1);
        all_on(&mut one);
        assert_eq!(one.app.selection.message, Some(id(1)));

        let mut s = snap(3);
        all_on(&mut s);
        assert_eq!(multi(&s), vec![1, 2, 3]);
        // No anchor yet: the first row.
        assert_eq!(s.app.selection.anchor, Some(id(1)));

        // A visible anchor is kept.
        click_on(&mut s, 2, ClickMode::Plain);
        all_on(&mut s);
        assert_eq!(s.app.selection.anchor, Some(id(2)));

        // An anchor that is not shown falls back to the first row.
        s.app.selection.anchor = Some(id(9));
        all_on(&mut s);
        assert_eq!(s.app.selection.anchor, Some(id(1)));
    }

    #[test]
    fn menu_acts_on_the_selection_only_for_rows_inside_it() {
        let mut s = snap(4);
        assert_eq!(menu_targets(&s, &id(2)), vec![id(2)]);
        click_on(&mut s, 1, ClickMode::Plain);
        click_on(&mut s, 3, ClickMode::Toggle);
        assert_eq!(menu_targets(&s, &id(3)), vec![id(1), id(3)]);
        assert_eq!(menu_targets(&s, &id(1)), vec![id(1), id(3)]);
        // Outside the selection: just that row, selection unchanged.
        assert_eq!(menu_targets(&s, &id(4)), vec![id(4)]);
        assert_eq!(multi(&s), vec![1, 3]);
    }
}
