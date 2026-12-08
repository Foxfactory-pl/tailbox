use super::*;
use crate::motion::consts::{COLLAPSE_MS, NEW_MAIL_EXPAND_MS, NEW_MAIL_HIGHLIGHT_MS};
use tailbox_core::testing::FakeClock;
use tailbox_core::{AccountId, Clock};

const ON: MotionPrefs = MotionPrefs::ENABLED;

fn t(ms: i64) -> Timestamp {
    Timestamp::from_millis(ms)
}

fn id(uid: u32) -> MessageId {
    MessageId::new(AccountId::new("a"), "INBOX", 1, uid)
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

fn undo_ms() -> i64 {
    i64::from(UNDO_SPRING.settle_ms())
}

/// Fake clock + set, with helpers to advance time and collect events.
struct Rig {
    clock: FakeClock,
    set: MotionSet,
}

impl Rig {
    fn new(prefs: MotionPrefs) -> Self {
        Self {
            clock: FakeClock::at(t(1_000)),
            set: MotionSet::new(prefs),
        }
    }
    fn now(&self) -> Timestamp {
        self.clock.now()
    }
    fn advance(&mut self, ms: i64) -> Vec<MotionEvent> {
        self.clock.advance(ms);
        self.set.tick(self.clock.now())
    }
    fn visual(&self, uid: u32) -> RowVisual {
        self.set.visual(&id(uid), self.now())
    }
}

// ------------------------------------------------------------- LeaveKind ----

#[test]
fn leave_kind_mapping() {
    assert_eq!(LeaveKind::from_op(&OpKind::Delete), Some(LeaveKind::Delete));
    assert_eq!(
        LeaveKind::from_op(&OpKind::Archive),
        Some(LeaveKind::Archive)
    );
    assert_eq!(LeaveKind::from_op(&OpKind::Spam), Some(LeaveKind::Spam));
    assert_eq!(LeaveKind::from_op(&OpKind::MarkRead(true)), None);
    assert_eq!(LeaveKind::Spam.leave_ms(), 200);
    assert_eq!(LeaveKind::Archive.leave_ms(), 180);
    assert_eq!(LeaveKind::Archive.tint(), TintKind::Archive);
    assert_eq!(RowMotion::default(), RowMotion::idle());
}

#[test]
fn gone_visuals() {
    let d = RowVisual::gone(LeaveKind::Delete);
    assert!(close(d.translate_x_frac, -1.0) && close(d.height_frac, 0.0));
    assert_eq!(d.tint.kind, TintKind::Delete);
    assert!(close(d.tint.alpha, TINT_MAX_ALPHA));
    let a = RowVisual::gone(LeaveKind::Archive);
    assert!(close(a.translate_x_frac, 1.0));
    let s = RowVisual::gone(LeaveKind::Spam);
    assert!(close(s.translate_x_frac, 0.0));
    assert!(close(s.scale, SPAM_END_SCALE) && close(s.opacity, SPAM_END_OPACITY));
    assert_eq!(s.tint.kind, TintKind::Spam);
}

// ------------------------------------------------------- full timelines ----

#[test]
fn delete_slides_left_then_collapses_then_removed() {
    let mut r = Rig::new(ON);
    let t0 = r.now();
    assert!(r.set.start(LeaveKind::Delete, &id(1), t0));
    assert!(r.set.holds_row(&id(1)));
    assert!(r.set.is_animating());
    assert_eq!(r.set.next_deadline(), Some(t0.plus_millis(180)));
    assert_eq!(r.visual(1), RowVisual::REST);

    assert!(r.advance(90).is_empty());
    let v = r.visual(1);
    assert!(
        close(v.translate_x_frac, -0.875),
        "ease-out-cubic at half time"
    );
    assert!(close(v.height_frac, 1.0));
    assert!(close(v.tint.alpha, TINT_MAX_ALPHA * 0.875));

    assert!(r.advance(90).is_empty());
    assert!(matches!(
        r.set.phase(&id(1)),
        Some(Phase::Collapsing { .. })
    ));
    assert_eq!(r.set.next_deadline(), Some(t0.plus_millis(340)));
    assert!(close(r.visual(1).translate_x_frac, -1.0));
    assert!(close(r.visual(1).height_frac, 1.0));

    assert!(r.advance(80).is_empty());
    assert!(close(r.visual(1).height_frac, 0.125));

    assert_eq!(r.advance(80), vec![MotionEvent::Removed(id(1))]);
    assert!(matches!(r.set.phase(&id(1)), Some(Phase::Removed { .. })));
    assert!(!r.set.holds_row(&id(1)));
    assert!(!r.set.is_animating());
    assert_eq!(r.set.next_deadline(), None);
    assert_eq!(r.visual(1), RowVisual::gone(LeaveKind::Delete));
    assert!(r.advance(16).is_empty(), "Removed is reported once");
}

#[test]
fn archive_slides_right_with_green() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Archive, &id(1), r.now());
    r.advance(90);
    let v = r.visual(1);
    assert!(close(v.translate_x_frac, 0.875));
    assert_eq!(v.tint.kind, TintKind::Archive);
    assert_eq!(r.advance(250), vec![MotionEvent::Removed(id(1))]);
}

#[test]
fn spam_fades_and_shrinks_over_200ms() {
    let mut r = Rig::new(ON);
    let t0 = r.now();
    r.set.start(LeaveKind::Spam, &id(1), t0);
    assert_eq!(r.set.next_deadline(), Some(t0.plus_millis(200)));
    r.advance(100);
    let v = r.visual(1);
    assert!(close(v.translate_x_frac, 0.0));
    assert!(close(v.scale, 1.0 - 0.04 * 0.875));
    assert!(close(v.opacity, 1.0 - 0.5 * 0.875));
    assert_eq!(v.tint.kind, TintKind::Spam);
    assert!(r.advance(100).is_empty());
    assert!(matches!(
        r.set.phase(&id(1)),
        Some(Phase::Collapsing { .. })
    ));
    assert_eq!(r.advance(160), vec![MotionEvent::Removed(id(1))]);
}

#[test]
fn one_coarse_tick_replays_whole_timeline() {
    let mut r = Rig::new(ON);
    let t0 = r.now();
    r.set.start(LeaveKind::Delete, &id(1), t0);
    assert_eq!(r.advance(10_000), vec![MotionEvent::Removed(id(1))]);
    assert_eq!(
        r.set.phase(&id(1)),
        Some(&Phase::Removed {
            kind: LeaveKind::Delete,
            at: t0.plus_millis(340)
        }),
        "removal instant is exact, not the tick time"
    );
}

#[test]
fn tombstone_expires() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Delete, &id(1), r.now());
    r.advance(340);
    assert_eq!(r.set.len(), 1);
    r.advance(TOMBSTONE_MS - 1);
    assert_eq!(r.set.len(), 1);
    r.advance(1);
    assert!(r.set.is_empty());
}

// ------------------------------------------------------------------ undo ----

#[test]
fn undo_mid_leaving_springs_back_from_current_position() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Delete, &id(1), r.now());
    r.advance(90);
    let before = r.visual(1);
    assert!(r.set.undo(&id(1), r.now()));
    assert!(!r.set.holds_row(&id(1)));
    assert_eq!(r.visual(1), before, "no jump when undo starts");
    assert_eq!(r.set.next_deadline(), Some(r.now().plus_millis(undo_ms())));
    r.advance(40);
    assert!(r.visual(1).translate_x_frac > before.translate_x_frac);
    // Underdamped: at some point it overshoots past rest (to the right for delete).
    let start = r.now();
    let overshoots =
        (0..undo_ms()).any(|ms| r.set.visual(&id(1), start.plus_millis(ms)).translate_x_frac > 0.0);
    assert!(overshoots);
    let ev = r.advance(undo_ms());
    assert_eq!(ev, vec![MotionEvent::Settled(id(1))]);
    assert_eq!(r.set.phase(&id(1)), None);
    assert_eq!(r.visual(1), RowVisual::REST);
}

#[test]
fn undo_mid_collapsing_reexpands() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Archive, &id(1), r.now());
    r.advance(260);
    let h = r.visual(1).height_frac;
    assert!(h > 0.0 && h < 1.0);
    assert!(r.set.undo(&id(1), r.now()));
    assert!(close(r.visual(1).height_frac, h));
    assert!(close(r.visual(1).translate_x_frac, 1.0));
    r.advance(60);
    assert!(r.visual(1).height_frac > h);
    assert_eq!(r.advance(undo_ms()), vec![MotionEvent::Settled(id(1))]);
}

#[test]
fn undo_after_removed_reinserts_from_gone() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Delete, &id(1), r.now());
    r.advance(400);
    assert!(r.set.undo(&id(1), r.now()));
    assert_eq!(r.visual(1), RowVisual::gone(LeaveKind::Delete));
    assert!(r.set.is_animating());
    r.advance(50);
    let v = r.visual(1);
    assert!(v.height_frac > 0.0 && v.translate_x_frac > -1.0);
    assert_eq!(r.advance(undo_ms()), vec![MotionEvent::Settled(id(1))]);
}

#[test]
fn undo_of_unknown_row_just_reexpands() {
    let mut r = Rig::new(ON);
    assert!(r.set.undo(&id(9), r.now()));
    let v = r.visual(9);
    assert!(close(v.height_frac, 0.0));
    assert!(close(v.translate_x_frac, 0.0));
    assert!(close(v.tint.alpha, 0.0));
    assert_eq!(r.advance(undo_ms()), vec![MotionEvent::Settled(id(9))]);
}

#[test]
fn revert_on_op_failed_is_an_undo() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Spam, &id(1), r.now());
    r.advance(100);
    assert!(r.set.revert(&id(1), r.now()));
    assert!(matches!(r.set.phase(&id(1)), Some(Phase::Undoing { .. })));
    assert!(!r.set.revert(&id(1), r.now()), "second revert ignored");
    r.advance(30);
    let v = r.visual(1);
    assert!(v.scale > 1.0 - 0.04 * 0.875 && v.opacity > 0.5);
    assert_eq!(r.advance(undo_ms()), vec![MotionEvent::Settled(id(1))]);
}

#[test]
fn undo_then_delete_again_leaves_from_where_it_is() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Delete, &id(1), r.now());
    r.advance(120);
    r.set.undo(&id(1), r.now());
    r.advance(20);
    let x = r.visual(1).translate_x_frac;
    assert!(r.set.start(LeaveKind::Delete, &id(1), r.now()));
    assert!(close(r.visual(1).translate_x_frac, x));
    assert_eq!(r.advance(340), vec![MotionEvent::Removed(id(1))]);
}

#[test]
fn undo_then_other_action_starts_slide_from_zero() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Delete, &id(1), r.now());
    r.advance(120);
    r.set.undo(&id(1), r.now());
    r.advance(20);
    assert!(r.set.start(LeaveKind::Archive, &id(1), r.now()));
    assert!(close(r.visual(1).translate_x_frac, 0.0));
}

// ------------------------------------------------------------ idempotency ----

#[test]
fn second_action_on_leaving_row_is_ignored() {
    let mut r = Rig::new(ON);
    let t0 = r.now();
    r.set.start(LeaveKind::Delete, &id(1), t0);
    r.advance(50);
    assert!(!r.set.start(LeaveKind::Archive, &id(1), r.now()));
    assert!(!r.set.start(LeaveKind::Delete, &id(1), r.now()));
    assert!(matches!(
        r.set.phase(&id(1)),
        Some(Phase::Leaving {
            kind: LeaveKind::Delete,
            ..
        })
    ));
    r.advance(150);
    assert!(
        !r.set.start(LeaveKind::Delete, &id(1), r.now()),
        "collapsing"
    );
    r.advance(200);
    assert!(!r.set.start(LeaveKind::Delete, &id(1), r.now()), "removed");
}

#[test]
fn rapid_actions_on_many_rows_finish_independently() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Delete, &id(1), r.now());
    r.advance(30);
    r.set.start(LeaveKind::Archive, &id(2), r.now());
    r.advance(30);
    r.set.start(LeaveKind::Spam, &id(3), r.now());
    // id1 ends at 340, id2 at 370, id3 at 60 + 360 = 420 after start.
    assert_eq!(r.advance(280), vec![MotionEvent::Removed(id(1))]);
    assert_eq!(r.advance(30), vec![MotionEvent::Removed(id(2))]);
    assert!(r.advance(49).is_empty());
    assert_eq!(r.advance(1), vec![MotionEvent::Removed(id(3))]);
}

#[test]
fn events_in_one_tick_are_ordered_by_id() {
    let mut r = Rig::new(ON);
    for uid in [3, 1, 2] {
        r.set.start(LeaveKind::Delete, &id(uid), r.now());
    }
    assert_eq!(
        r.advance(400),
        vec![
            MotionEvent::Removed(id(1)),
            MotionEvent::Removed(id(2)),
            MotionEvent::Removed(id(3))
        ]
    );
}

#[test]
fn undo_while_entering_or_undoing_is_ignored() {
    let mut row = RowMotion::idle();
    assert!(row.insert(t(0)));
    assert!(!row.undo(t(10), ON));
    assert!(!row.insert(t(10)), "already entering");
    let mut row = RowMotion::idle();
    assert!(row.undo(t(0), ON));
    assert!(!row.undo(t(10), ON));
}

// --------------------------------------------------------------- new mail ----

#[test]
fn new_mail_expands_then_highlight_fades() {
    let mut r = Rig::new(ON);
    let t0 = r.now();
    assert!(r.set.insert(&id(1), t0));
    assert!(!r.set.holds_row(&id(1)));
    let v = r.visual(1);
    assert!(close(v.height_frac, 0.0));
    assert_eq!(v.tint.kind, TintKind::Highlight);
    assert!(close(v.tint.alpha, HIGHLIGHT_MAX_ALPHA));
    assert_eq!(r.set.next_deadline(), Some(t0.plus_millis(820)));

    r.advance(110);
    assert!(close(r.visual(1).height_frac, 0.875));
    assert!(close(r.visual(1).tint.alpha, HIGHLIGHT_MAX_ALPHA));
    r.advance(110);
    assert!(close(r.visual(1).height_frac, 1.0));
    assert!(close(r.visual(1).tint.alpha, HIGHLIGHT_MAX_ALPHA));
    r.advance(300);
    let a = r.visual(1).tint.alpha;
    assert!(a > 0.0 && a < HIGHLIGHT_MAX_ALPHA * 0.5);
    assert!(r.advance(299).is_empty());
    assert_eq!(r.advance(1), vec![MotionEvent::Settled(id(1))]);
    assert_eq!(r.visual(1), RowVisual::REST);
    assert_eq!(
        i64::from(NEW_MAIL_EXPAND_MS + NEW_MAIL_HIGHLIGHT_MS),
        820,
        "sanity"
    );
}

#[test]
fn new_mail_deleted_while_entering_leaves_from_partial_height() {
    let mut r = Rig::new(ON);
    r.set.insert(&id(1), r.now());
    r.advance(55);
    let h = r.visual(1).height_frac;
    assert!(h > 0.0 && h < 1.0);
    assert!(r.set.start(LeaveKind::Delete, &id(1), r.now()));
    let v = r.visual(1);
    assert!(close(v.height_frac, h));
    assert_eq!(v.tint, Tint::NONE, "highlight dropped");
    assert!(r.advance(180).is_empty());
    assert_eq!(r.visual(1).tint.kind, TintKind::Delete);
    assert!(close(r.visual(1).height_frac, h));
    r.advance(80);
    assert!(close(r.visual(1).height_frac, h * 0.125));
    assert_eq!(r.advance(80), vec![MotionEvent::Removed(id(1))]);
}

#[test]
fn insert_over_tombstone_reenters() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Archive, &id(1), r.now());
    r.advance(400);
    assert!(r.set.insert(&id(1), r.now()));
    assert!(matches!(r.set.phase(&id(1)), Some(Phase::Entering { .. })));
    assert!(!r.set.insert(&id(1), r.now()));
}

// -------------------------------------------------------- sync removals ----

#[test]
fn sync_removal_without_animation_is_instant() {
    let mut r = Rig::new(ON);
    assert_eq!(r.set.sync_removed(&id(1)), Removal::Instant);
    assert!(r.set.is_empty());
}

#[test]
fn sync_removal_of_leaving_row_is_deferred_until_collapse() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Delete, &id(1), r.now());
    assert_eq!(r.set.sync_removed(&id(1)), Removal::Deferred);
    r.advance(200);
    assert_eq!(r.set.sync_removed(&id(1)), Removal::Deferred);
    assert_eq!(r.advance(200), vec![MotionEvent::Removed(id(1))]);
    assert_eq!(r.set.sync_removed(&id(1)), Removal::Instant);
    assert_eq!(r.set.len(), 1, "tombstone kept for undo");
}

#[test]
fn sync_removal_of_entering_or_undoing_row_drops_state() {
    let mut r = Rig::new(ON);
    r.set.insert(&id(1), r.now());
    r.set.undo(&id(2), r.now());
    assert_eq!(r.set.sync_removed(&id(1)), Removal::Instant);
    assert_eq!(r.set.sync_removed(&id(2)), Removal::Instant);
    assert!(r.set.is_empty());
    assert!(r.advance(1000).is_empty());
}

#[test]
fn forget_and_clear() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Delete, &id(1), r.now());
    r.set.start(LeaveKind::Delete, &id(2), r.now());
    r.set.forget(&id(1));
    assert_eq!(r.set.len(), 1);
    r.set.clear();
    assert!(r.set.is_empty());
    assert_eq!(r.visual(2), RowVisual::REST);
}

// --------------------------------------------------------- swipe hand-off ----

#[test]
fn committed_swipe_continues_from_reveal() {
    let mut r = Rig::new(ON);
    assert!(
        r.set
            .start_from_swipe(LeaveKind::Delete, &id(1), r.now(), -0.5)
    );
    assert!(close(r.visual(1).translate_x_frac, -0.5));
    r.advance(90);
    assert!(close(r.visual(1).translate_x_frac, -(0.5 + 0.5 * 0.875)));
    // Out-of-range reveals are clamped.
    assert!(
        r.set
            .start_from_swipe(LeaveKind::Archive, &id(2), r.now(), 3.0)
    );
    assert!(close(r.visual(2).translate_x_frac, 1.0));
}

// ---------------------------------------------------------- reduced motion ----

#[test]
fn reduced_motion_completes_everything_on_the_same_tick() {
    let mut r = Rig::new(MotionPrefs::REDUCED);
    let now = r.now();
    r.set.start(LeaveKind::Delete, &id(1), now);
    r.set.start(LeaveKind::Spam, &id(2), now);
    r.set.insert(&id(3), now);
    r.set.undo(&id(4), now);
    assert_eq!(r.set.next_deadline(), Some(now));
    assert_eq!(
        r.set.tick(now),
        vec![
            MotionEvent::Removed(id(1)),
            MotionEvent::Removed(id(2)),
            MotionEvent::Settled(id(3)),
            MotionEvent::Settled(id(4)),
        ]
    );
    assert!(!r.set.is_animating());
    assert_eq!(
        r.set.visual(&id(1), now),
        RowVisual::gone(LeaveKind::Delete)
    );
    assert_eq!(r.set.visual(&id(3), now), RowVisual::REST);
    // Undo after removal is instant too.
    r.set.undo(&id(1), now);
    assert_eq!(r.set.visual(&id(1), now), RowVisual::REST);
    assert_eq!(r.set.tick(now), vec![MotionEvent::Settled(id(1))]);
}

#[test]
fn reduced_motion_visuals_are_final_before_tick() {
    let mut row = RowMotion::idle();
    let p = MotionPrefs::REDUCED;
    row.start(LeaveKind::Archive, t(0), 0.0, p);
    let v = row.visual(t(0), p);
    assert!(
        close(v.translate_x_frac, 1.0),
        "leave phase jumps to its end"
    );
    let mut row = RowMotion::idle();
    row.insert(t(0));
    let v = row.visual(t(0), p);
    assert!(close(v.height_frac, 1.0));
    assert_eq!(v.tint, Tint::NONE);
}

#[test]
fn turning_motion_off_mid_animation_finishes_on_next_tick() {
    let mut r = Rig::new(ON);
    r.set.start(LeaveKind::Delete, &id(1), r.now());
    r.advance(20);
    r.set.set_prefs(MotionPrefs::REDUCED);
    assert_eq!(r.set.prefs(), MotionPrefs::REDUCED);
    assert_eq!(r.set.tick(r.now()), vec![MotionEvent::Removed(id(1))]);
}

// -------------------------------------------------------------- RowMotion ----

#[test]
fn row_deadlines_and_steps() {
    let mut row = RowMotion::idle();
    assert_eq!(row.deadline(ON), None);
    assert_eq!(row.step(t(5), ON), None);
    assert!(!row.is_animating());
    row.start(LeaveKind::Delete, t(0), 0.0, ON);
    assert_eq!(row.deadline(ON), Some(t(180)));
    assert_eq!(row.step(t(179), ON), None);
    assert_eq!(row.step(t(180), ON), None);
    assert_eq!(
        *row.phase(),
        Phase::Collapsing {
            kind: LeaveKind::Delete,
            start: t(180),
            height_from: 1.0
        }
    );
    assert_eq!(row.deadline(ON), Some(t(180 + i64::from(COLLAPSE_MS))));
    assert_eq!(row.step(t(340), ON), Some(RowEvent::Removed));
    assert_eq!(row.deadline(ON), None);
}

#[test]
fn clock_going_backwards_reads_as_zero_elapsed() {
    let mut row = RowMotion::idle();
    row.start(LeaveKind::Delete, t(1000), 0.0, ON);
    assert_eq!(row.visual(t(500), ON), row.visual(t(1000), ON));
    assert_eq!(elapsed(t(0), t(i64::MAX)), u32::MAX);
}

// ------------------------------------------------------------- invariants ----

/// Tiny deterministic PRNG (no proptest dependency in this crate).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        u32::try_from(self.0 >> 33).unwrap_or(0)
    }
}

fn check_visual(v: RowVisual) {
    assert!((0.0..=1.0).contains(&v.height_frac), "{v:?}");
    assert!((0.0..=1.0).contains(&v.opacity), "{v:?}");
    assert!((0.0..=1.0).contains(&v.tint.alpha), "{v:?}");
    assert!(v.translate_x_frac.abs() <= 1.05, "{v:?}");
    assert!(v.scale > 0.9 && v.scale < 1.05, "{v:?}");
}

#[test]
fn random_sequences_stay_in_range_and_never_get_stuck() {
    let bound = 340 + undo_ms() + 820;
    for seed in 0..40 {
        let mut rng = Lcg(seed);
        let mut r = Rig::new(if seed % 5 == 0 {
            MotionPrefs::REDUCED
        } else {
            ON
        });
        for _ in 0..60 {
            let uid = rng.next() % 4;
            let now = r.now();
            match rng.next() % 7 {
                0 => {
                    let _ = r.set.start(LeaveKind::Delete, &id(uid), now);
                }
                1 => {
                    let _ = r.set.start(LeaveKind::Archive, &id(uid), now);
                }
                2 => {
                    let _ = r.set.start(LeaveKind::Spam, &id(uid), now);
                }
                3 => {
                    let _ = r.set.undo(&id(uid), now);
                }
                4 => {
                    let _ = r.set.insert(&id(uid), now);
                }
                5 => {
                    let _ = r.set.sync_removed(&id(uid));
                }
                _ => {}
            }
            r.advance(i64::from(rng.next() % 120));
            for u in 0..4 {
                check_visual(r.visual(u));
                if let Some(d) = r.set.phase(&id(u)).and(r.set.next_deadline()) {
                    assert!(d.as_millis() <= r.now().as_millis() + bound);
                }
            }
        }
        // Whatever happened, everything settles within the longest chain.
        r.advance(bound);
        assert!(!r.set.is_animating(), "seed {seed} stuck");
        assert_eq!(r.set.next_deadline(), None);
        for u in 0..4 {
            assert!(matches!(
                r.set.phase(&id(u)),
                None | Some(Phase::Removed { .. })
            ));
        }
    }
}

#[test]
fn leave_progress_is_monotone() {
    for kind in [LeaveKind::Delete, LeaveKind::Archive, LeaveKind::Spam] {
        let mut row = RowMotion::idle();
        row.start(kind, t(0), 0.0, ON);
        let mut prev_h = 1.0;
        let mut prev_a = 0.0;
        for ms in 0..400 {
            row.step(t(ms), ON);
            let v = row.visual(t(ms), ON);
            assert!(v.height_frac <= prev_h + 1e-12);
            assert!(v.tint.alpha >= prev_a - 1e-12);
            prev_h = v.height_frac;
            prev_a = v.tint.alpha;
        }
        assert!(close(prev_h, 0.0));
    }
}
