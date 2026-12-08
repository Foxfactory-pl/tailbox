use super::*;
use crate::motion::consts::{COLLAPSE_MS, DELETE_SLIDE_MS, MARK_READ_MS, NEW_MAIL_EXPAND_MS};
use crate::motion::{Tint, TintKind};
use tailbox_core::AccountId;

fn id(uid: u32) -> MessageId {
    MessageId::new(AccountId::new("a"), "INBOX", 1, uid)
}

fn row(uid: u32) -> RowVm {
    RowVm {
        id: id(uid),
        sender: format!("s{uid}"),
        subject: String::new(),
        preview: String::new(),
        time: String::new(),
        unread: true,
        starred: false,
        has_attachment: false,
        stripe: None,
        selected: false,
        subject_markup: None,
        preview_markup: None,
    }
}

fn rows(uids: &[u32]) -> Vec<RowVm> {
    uids.iter().map(|&u| row(u)).collect()
}

fn uids(m: &ListMotion) -> Vec<u32> {
    m.shown().iter().map(|r| r.id.uid).collect()
}

fn t(ms: i64) -> Timestamp {
    Timestamp::from_millis(1_000_000 + ms)
}

const LEAVE_TOTAL: i64 = (DELETE_SLIDE_MS + COLLAPSE_MS) as i64;

/// A list showing `uids` in the unified view.
fn shown(uids: &[u32]) -> ListMotion {
    let mut m = ListMotion::new(MotionPrefs::ENABLED);
    let s = m.update(&View::Unified, &rows(uids), t(0));
    assert_eq!(s.insert.len(), uids.len());
    m
}

#[test]
fn first_load_and_view_change_do_not_animate() {
    let mut m = shown(&[3, 2, 1]);
    assert_eq!(uids(&m), vec![3, 2, 1]);
    assert!(!m.is_animating());
    let other = View::mailbox(AccountId::new("a"), "Sent");
    let s = m.update(&other, &rows(&[9]), t(1));
    assert_eq!((s.remove, s.insert), (0..3, 0..1));
    assert!(!m.is_animating());
    // An empty list, then rows: still the first load of this view.
    let mut e = ListMotion::default();
    e.update(&View::Unified, &[], t(0));
    e.update(&View::Unified, &rows(&[2, 1]), t(1));
    assert!(!e.is_animating());
}

#[test]
fn deleted_row_stays_until_the_collapse_finishes() {
    let mut m = shown(&[3, 2, 1]);
    m.leave(LeaveKind::Delete, &[id(2)], t(0));
    let s = m.update(&View::Unified, &rows(&[3, 1]), t(0));
    assert!(s.is_noop(), "the row is held");
    assert_eq!(uids(&m), vec![3, 2, 1]);
    assert!(m.is_animating());
    let v = m.visual(&id(2), t(i64::from(DELETE_SLIDE_MS)));
    assert!((v.translate_x_frac + 1.0).abs() < 1e-9);
    assert_eq!(v.tint.kind, TintKind::Delete);
    assert!(m.tick(t(LEAVE_TOTAL - 1)).is_noop());
    let s = m.tick(t(LEAVE_TOTAL));
    assert_eq!((s.remove, s.insert), (1..2, 1..1));
    assert_eq!(uids(&m), vec![3, 1]);
    assert_eq!(m.next_deadline(), None);
}

#[test]
fn undo_mid_animation_springs_back_without_duplicates() {
    let mut m = shown(&[3, 2, 1]);
    m.leave(LeaveKind::Archive, &[id(2)], t(0));
    m.update(&View::Unified, &rows(&[3, 1]), t(0));
    // Undo at 100 ms: the row is back in the snapshot.
    let s = m.update(&View::Unified, &rows(&[3, 2, 1]), t(100));
    assert!(s.is_noop());
    assert_eq!(uids(&m), vec![3, 2, 1]);
    assert!(matches!(m.set.phase(&id(2)), Some(Phase::Undoing { .. })));
    let end = m.next_deadline().unwrap();
    m.tick(end);
    assert_eq!(m.visual(&id(2), end), RowVisual::REST);
    assert!(!m.is_animating());
}

#[test]
fn undo_after_removal_re_expands_from_the_tombstone() {
    let mut m = shown(&[3, 2, 1]);
    m.leave(LeaveKind::Delete, &[id(2)], t(0));
    m.update(&View::Unified, &rows(&[3, 1]), t(0));
    m.tick(t(LEAVE_TOTAL));
    assert_eq!(uids(&m), vec![3, 1]);
    let s = m.update(&View::Unified, &rows(&[3, 2, 1]), t(LEAVE_TOTAL + 500));
    assert_eq!((s.remove, s.insert), (1..1, 1..2));
    let v = m.visual(&id(2), t(LEAVE_TOTAL + 500));
    assert!(v.height_frac < 1e-9, "starts collapsed");
    assert!(m.is_animating());
}

#[test]
fn rapid_deletes_keep_every_leaving_row_in_place() {
    let mut m = shown(&[4, 3, 2, 1]);
    m.leave(LeaveKind::Delete, &[id(3)], t(0));
    m.update(&View::Unified, &rows(&[4, 2, 1]), t(0));
    m.leave(LeaveKind::Delete, &[id(2)], t(50));
    m.update(&View::Unified, &rows(&[4, 1]), t(50));
    // Deleting the same row again is ignored by the motion set.
    m.leave(LeaveKind::Delete, &[id(2)], t(60));
    assert_eq!(uids(&m), vec![4, 3, 2, 1]);
    m.tick(t(LEAVE_TOTAL));
    assert_eq!(uids(&m), vec![4, 2, 1]);
    m.tick(t(LEAVE_TOTAL + 50));
    assert_eq!(uids(&m), vec![4, 1]);
}

#[test]
fn held_row_at_the_top_stays_first() {
    let mut m = shown(&[3, 2, 1]);
    m.leave(LeaveKind::Spam, &[id(3)], t(0));
    m.update(&View::Unified, &rows(&[2, 1]), t(0));
    assert_eq!(uids(&m), vec![3, 2, 1]);
    let v = m.visual(&id(3), t(200));
    assert!(v.scale < 1.0 && v.opacity < 1.0);
}

#[test]
fn new_mail_at_the_top_enters_with_a_highlight() {
    let mut m = shown(&[3, 2]);
    m.update(&View::Unified, &rows(&[5, 4, 3, 2, 1]), t(10));
    assert_eq!(uids(&m), vec![5, 4, 3, 2, 1]);
    let v = m.visual(&id(5), t(10));
    assert!(v.height_frac < 1e-9);
    let v = m.visual(&id(4), t(10 + i64::from(NEW_MAIL_EXPAND_MS)));
    assert_eq!(v.tint.kind, TintKind::Highlight);
    // Older back-fill at the bottom does not animate.
    assert_eq!(m.visual(&id(1), t(10)), RowVisual::REST);
    let end = m.next_deadline().unwrap();
    m.tick(end);
    assert!(!m.is_animating());
}

#[test]
fn rows_removed_by_the_server_go_at_once() {
    let mut m = shown(&[3, 2, 1]);
    let s = m.update(&View::Unified, &rows(&[3, 1]), t(5));
    assert_eq!((s.remove, s.insert), (1..2, 1..1));
    // Also when the row was entering.
    let mut m = shown(&[3]);
    m.update(&View::Unified, &rows(&[4, 3]), t(5));
    m.update(&View::Unified, &rows(&[3]), t(6));
    assert_eq!(uids(&m), vec![3]);
    assert!(!m.is_animating());
}

#[test]
fn mark_read_transitions_dot_and_weight() {
    let mut m = shown(&[1]);
    assert_eq!(m.read_visual(&id(1), true, t(0)), ReadVisual::UNREAD);
    let mut read = rows(&[1]);
    read[0].unread = false;
    let s = m.update(&View::Unified, &read, t(0));
    assert_eq!((s.remove, s.insert), (0..1, 0..1), "row is rebound");
    let mid = m.read_visual(&id(1), false, t(i64::from(MARK_READ_MS) / 2));
    assert!(mid.dot_opacity > 0.0 && mid.dot_opacity < 1.0);
    assert!(m.is_animating());
    assert_eq!(m.next_deadline(), Some(t(i64::from(MARK_READ_MS))));
    m.tick(t(i64::from(MARK_READ_MS)));
    assert_eq!(m.read_visual(&id(1), false, t(999)), ReadVisual::READ);
    // And back to unread.
    m.update(&View::Unified, &rows(&[1]), t(1000));
    let v = m.read_visual(&id(1), true, t(1000 + i64::from(MARK_READ_MS)));
    assert_eq!(v, ReadVisual::UNREAD);
}

#[test]
fn reduced_motion_finishes_everything_in_one_tick() {
    let mut m = ListMotion::new(MotionPrefs::REDUCED);
    m.update(&View::Unified, &rows(&[3, 2, 1]), t(0));
    m.leave(LeaveKind::Delete, &[id(2)], t(0));
    m.update(&View::Unified, &rows(&[3, 1]), t(0));
    let s = m.tick(t(0));
    assert_eq!((s.remove, s.insert), (1..2, 1..1));
    assert!(!m.is_animating());
    let mut read = rows(&[3, 1]);
    read[0].unread = false;
    m.update(&View::Unified, &read, t(0));
    assert_eq!(m.read_visual(&id(3), false, t(0)), ReadVisual::READ);
    m.tick(t(0));
    assert!(!m.is_animating());
}

#[test]
fn turning_motion_off_mid_animation_completes_it() {
    let mut m = shown(&[3, 2, 1]);
    m.leave(LeaveKind::Delete, &[id(2)], t(0));
    m.update(&View::Unified, &rows(&[3, 1]), t(0));
    let mut read = rows(&[3, 1]);
    read[0].unread = false;
    m.update(&View::Unified, &read, t(1));
    m.set_prefs(MotionPrefs::REDUCED);
    assert_eq!(m.prefs(), MotionPrefs::REDUCED);
    m.tick(t(2));
    assert_eq!(uids(&m), vec![3, 1]);
    assert!(!m.is_animating());
    m.set_prefs(MotionPrefs::ENABLED);
    assert!(m.prefs().enabled);
}

#[test]
fn leave_without_snapshot_change_settles_at_rest() {
    let mut m = shown(&[2, 1]);
    m.leave(LeaveKind::Delete, &[id(2)], t(0));
    let s = m.tick(t(LEAVE_TOTAL));
    assert!(s.is_noop());
    assert_eq!(uids(&m), vec![2, 1]);
    assert_eq!(m.visual(&id(2), t(LEAVE_TOTAL)), RowVisual::REST);
}

#[test]
fn swipe_left_past_the_threshold_commits_delete() {
    let mut m = shown(&[2, 1]);
    m.swipe_update(&id(2), -100.0, 400.0, t(0));
    assert_eq!(m.swipe_armed(&id(2), t(0)), None);
    let v = m.visual(&id(2), t(0));
    assert!((v.translate_x_frac + 0.25).abs() < 1e-9);
    assert_eq!(v.tint.kind, TintKind::Delete);
    m.swipe_update(&id(2), -100.0, 400.0, t(10));
    assert_eq!(m.swipe_armed(&id(2), t(10)), Some(LeaveKind::Delete));
    assert_eq!(m.swipe_armed(&id(1), t(10)), None);
    assert!(m.swipe_release(&id(2), t(10), true));
    // The leave continues from half way.
    let v = m.visual(&id(2), t(10));
    assert!((v.translate_x_frac + 0.5).abs() < 1e-9);
    m.update(&View::Unified, &rows(&[1]), t(10));
    assert_eq!(uids(&m), vec![2, 1]);
    // A leaving row ignores further scrolling.
    m.swipe_update(&id(2), 50.0, 400.0, t(20));
    assert_eq!(m.swipe_armed(&id(2), t(20)), None);
}

#[test]
fn swipe_below_the_threshold_springs_back() {
    let mut m = shown(&[2, 1]);
    m.swipe_update(&id(1), 80.0, 400.0, t(0));
    assert!(!m.swipe_release(&id(1), t(0), true));
    assert!(m.is_animating());
    let end = m.next_deadline().unwrap();
    m.tick(end);
    assert_eq!(m.visual(&id(1), end), RowVisual::REST);
    assert!(!m.is_animating());
    // Releasing with nothing tracked, or another row, does nothing.
    assert!(!m.swipe_release(&id(1), end, true));
    m.swipe_update(&id(1), 10.0, 400.0, end);
    assert!(!m.swipe_release(&id(2), end, true));
}

#[test]
fn armed_swipe_that_may_not_commit_springs_back() {
    let mut m = shown(&[2, 1]);
    m.swipe_update(&id(2), 300.0, 400.0, t(0));
    assert_eq!(m.swipe_armed(&id(2), t(0)), Some(LeaveKind::Archive));
    assert!(!m.swipe_release(&id(2), t(0), false));
    let v = m.visual(&id(2), t(0));
    assert_eq!(v.tint.kind, TintKind::Archive);
    assert!(m.is_animating());
    m.set_prefs(MotionPrefs::REDUCED);
    m.tick(t(1));
    assert_eq!(m.visual(&id(2), t(1)), RowVisual::REST);
}

#[test]
fn swiping_another_row_replaces_the_swipe_and_unknown_rows_are_ignored() {
    let mut m = shown(&[2, 1]);
    m.swipe_update(&id(2), -50.0, 400.0, t(0));
    m.swipe_update(&id(1), -50.0, 400.0, t(1));
    assert_eq!(m.visual(&id(2), t(1)), RowVisual::REST);
    assert!(m.visual(&id(1), t(1)).translate_x_frac < 0.0);
    m.swipe_update(&id(9), -50.0, 400.0, t(2));
    assert_eq!(m.visual(&id(9), t(2)).tint, Tint::NONE);
}
