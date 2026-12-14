//! Desktop notifications for new mail: the pure decision of what to show (DESIGN.md §2.5).
//!
//! The reducer reports unread arrivals as `Effect::NewMail` (it already honours the
//! notifications switch and skips messages it knew). What it cannot know is whether the user
//! is looking at the mail anyway, so [`plan`] applies the window state:
//!
//! * the window is focused and shows the Unified Inbox or the folder the message arrived in:
//!   no notification for that message (the list shows it);
//! * otherwise one message gets its own notification (sender and subject), several are
//!   grouped into one ("3 new messages" with the senders);
//! * clicking opens the message, or the Unified Inbox for a group.

use tailbox_core::{AccountId, MessageId, MessageSummary, View};

/// Longest title or body line handed to the notification server.
const MAX_LINE: usize = 90;
/// Most senders named in a group notification.
const MAX_NAMED: usize = 3;

/// What the window shows right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowFocus {
    /// The window is the active window of the desktop.
    pub active: bool,
    /// The selected view.
    pub view: View,
}

impl WindowFocus {
    /// True when `m` is already on screen: focused window on the unified inbox or its folder.
    fn is_watching(&self, m: &MessageSummary) -> bool {
        self.active
            && match &self.view {
                View::Unified => true,
                View::Mailbox { account, path } => {
                    *account == m.id.account && *path == m.id.mailbox
                }
            }
    }
}

/// What a click on the notification opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTarget {
    /// One message, in its folder.
    Message(MessageId),
    /// The Unified Inbox.
    Inbox,
}

const SEP: char = '\u{1f}';

impl OpenTarget {
    /// The target as the string parameter of the `app.open-message` action.
    pub fn encode(&self) -> String {
        match self {
            Self::Inbox => "inbox".into(),
            Self::Message(id) => format!(
                "msg{SEP}{}{SEP}{}{SEP}{}{SEP}{}",
                id.account, id.mailbox, id.uidvalidity, id.uid
            ),
        }
    }

    /// Inverse of [`encode`](Self::encode); `None` for anything else.
    pub fn decode(s: &str) -> Option<Self> {
        if s == "inbox" {
            return Some(Self::Inbox);
        }
        let mut it = s.split(SEP);
        if it.next()? != "msg" {
            return None;
        }
        let (account, mailbox) = (it.next()?, it.next()?);
        let uidvalidity = it.next()?.parse().ok()?;
        let uid = it.next()?.parse().ok()?;
        if it.next().is_some() || account.is_empty() || mailbox.is_empty() {
            return None;
        }
        Some(Self::Message(MessageId::new(
            AccountId::new(account),
            mailbox,
            uidvalidity,
            uid,
        )))
    }

    /// The view to select before opening the target.
    pub fn view(&self) -> View {
        match self {
            Self::Inbox => View::Unified,
            Self::Message(id) => View::mailbox(id.account.clone(), id.mailbox.clone()),
        }
    }
}

/// One desktop notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationVm {
    /// Id for `Application::send_notification`; the same id replaces a notification.
    pub id: String,
    /// Bold first line.
    pub title: String,
    /// Second line.
    pub body: String,
    /// What a click opens.
    pub target: OpenTarget,
}

/// Collapse whitespace and control characters and cut to [`MAX_LINE`] characters.
fn tidy(s: &str) -> String {
    let s = tailbox_mime::strip_untrusted_display(s);
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= MAX_LINE {
        return s;
    }
    let cut: String = s.chars().take(MAX_LINE - 1).collect();
    format!("{}…", cut.trim_end())
}

fn sender(m: &MessageSummary) -> String {
    m.from
        .as_ref()
        .map_or_else(|| "Unknown sender".to_owned(), |a| tidy(a.display()))
}

fn subject(m: &MessageSummary) -> String {
    let s = tidy(&m.subject);
    if s.is_empty() {
        "(no subject)".into()
    } else {
        s
    }
}

/// The notification without sender and subject, for when the user keeps message details off
/// the screen (`FeatureFlags::notification_content` off). A group keeps its count.
#[must_use]
pub fn redact(mut vm: NotificationVm) -> NotificationVm {
    if matches!(vm.target, OpenTarget::Message(_)) {
        vm.title = "New message".into();
    }
    vm.body = String::new();
    vm
}

/// Decide the notification for `mail` (unread arrivals, newest or oldest first).
///
/// ```
/// use tailbox::vm::notify::{plan, WindowFocus};
/// use tailbox_core::View;
/// let hidden = WindowFocus { active: false, view: View::Unified };
/// assert!(plan(&[], &hidden).is_none());
/// ```
pub fn plan(mail: &[MessageSummary], focus: &WindowFocus) -> Option<NotificationVm> {
    let mut fresh: Vec<&MessageSummary> = mail.iter().filter(|m| !focus.is_watching(m)).collect();
    fresh.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.id.cmp(&a.id)));
    match fresh.as_slice() {
        [] => None,
        [one] => Some(NotificationVm {
            id: format!("new-mail-{}", one.id.account),
            title: sender(one),
            body: subject(one),
            target: OpenTarget::Message(one.id.clone()),
        }),
        many => {
            let mut names: Vec<String> = Vec::new();
            for m in many {
                let n = sender(m);
                if !names.contains(&n) {
                    names.push(n);
                }
            }
            let shown = names.iter().take(MAX_NAMED).cloned().collect::<Vec<_>>();
            let rest = names.len() - shown.len();
            let mut body = shown.join(", ");
            if rest > 0 {
                body = format!("{body} and {rest} more");
            }
            let accounts: std::collections::BTreeSet<_> =
                many.iter().map(|m| &m.id.account).collect();
            let id = match accounts.iter().next() {
                Some(a) if accounts.len() == 1 => format!("new-mail-{a}"),
                _ => "new-mail".into(),
            };
            Some(NotificationVm {
                id,
                title: format!("{} new messages", many.len()),
                body,
                target: OpenTarget::Inbox,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::summary;
    use tailbox_core::Address;

    fn msg(account: &str, uid: u32, subject: &str, from: &str) -> MessageSummary {
        let mut m = summary(account, uid, i64::from(uid), subject);
        m.from = Some(Address::named(from, "x@example.com"));
        m
    }

    const HIDDEN: WindowFocus = WindowFocus {
        active: false,
        view: View::Unified,
    };

    #[test]
    fn redacted_notification_names_nobody() {
        let one = plan(&[msg("a", 1, "Secret plans", "Ann")], &HIDDEN).unwrap();
        let r = redact(one.clone());
        assert_eq!((r.title.as_str(), r.body.as_str()), ("New message", ""));
        assert_eq!(r.target, one.target);
        let mail = [msg("a", 1, "x", "Ann"), msg("a", 2, "y", "Bob")];
        let r = redact(plan(&mail, &HIDDEN).unwrap());
        assert_eq!((r.title.as_str(), r.body.as_str()), ("2 new messages", ""));
    }

    #[test]
    fn nothing_new_nothing_shown() {
        assert_eq!(plan(&[], &HIDDEN), None);
    }

    #[test]
    fn one_message_names_sender_and_subject() {
        let n = plan(&[msg("a", 1, "Lunch?", "Ann")], &HIDDEN).unwrap();
        assert_eq!(n.title, "Ann");
        assert_eq!(n.body, "Lunch?");
        assert_eq!(n.id, "new-mail-a");
        assert_eq!(n.target, OpenTarget::Message(summary("a", 1, 0, "").id));
    }

    #[test]
    fn missing_sender_and_subject_get_placeholders() {
        let mut m = msg("a", 1, "  ", "Ann");
        m.from = None;
        let n = plan(&[m], &HIDDEN).unwrap();
        assert_eq!(
            (n.title.as_str(), n.body.as_str()),
            ("Unknown sender", "(no subject)")
        );
        let mut m = msg("a", 1, "s", "");
        m.from = Some(Address::new("bob@example.com"));
        assert_eq!(plan(&[m], &HIDDEN).unwrap().title, "bob@example.com");
    }

    #[test]
    fn several_messages_group_with_distinct_senders() {
        let mail = [
            msg("a", 1, "x", "Ann"),
            msg("a", 2, "y", "Bob"),
            msg("a", 3, "z", "Ann"),
        ];
        let n = plan(&mail, &HIDDEN).unwrap();
        assert_eq!(n.title, "3 new messages");
        // newest first, each sender once
        assert_eq!(n.body, "Ann, Bob");
        assert_eq!(n.target, OpenTarget::Inbox);
        assert_eq!(n.id, "new-mail-a");
    }

    #[test]
    fn many_senders_are_abbreviated_and_accounts_share_one_id() {
        let mail: Vec<_> = (1..=6)
            .map(|u| msg(if u % 2 == 0 { "a" } else { "b" }, u, "s", &format!("P{u}")))
            .collect();
        let n = plan(&mail, &HIDDEN).unwrap();
        assert_eq!(n.title, "6 new messages");
        assert_eq!(n.body, "P6, P5, P4 and 3 more");
        assert_eq!(n.id, "new-mail");
    }

    #[test]
    fn focused_window_on_the_inbox_stays_quiet() {
        let mail = [msg("a", 1, "x", "Ann")];
        let unified = WindowFocus {
            active: true,
            view: View::Unified,
        };
        assert_eq!(plan(&mail, &unified), None);
        let folder = WindowFocus {
            active: true,
            view: View::mailbox(AccountId::new("a"), "INBOX"),
        };
        assert_eq!(plan(&mail, &folder), None);
    }

    #[test]
    fn focused_on_another_folder_or_account_still_notifies() {
        let mail = [msg("a", 1, "x", "Ann")];
        let other_folder = WindowFocus {
            active: true,
            view: View::mailbox(AccountId::new("a"), "Sent"),
        };
        assert!(plan(&mail, &other_folder).is_some());
        let other_account = WindowFocus {
            active: true,
            view: View::mailbox(AccountId::new("b"), "INBOX"),
        };
        assert!(plan(&mail, &other_account).is_some());
        // unfocused window on the same folder also notifies
        let unfocused = WindowFocus {
            active: false,
            view: View::mailbox(AccountId::new("a"), "INBOX"),
        };
        assert!(plan(&mail, &unfocused).is_some());
    }

    #[test]
    fn only_unwatched_messages_count() {
        let mail = [msg("a", 1, "x", "Ann"), msg("b", 2, "y", "Bob")];
        let watching_a = WindowFocus {
            active: true,
            view: View::mailbox(AccountId::new("a"), "INBOX"),
        };
        let n = plan(&mail, &watching_a).unwrap();
        assert_eq!((n.title.as_str(), n.body.as_str()), ("Bob", "y"));
    }

    #[test]
    fn text_is_single_line_and_bounded() {
        let long = format!("Re:\n\t{}", "word ".repeat(60));
        let n = plan(&[msg("a", 1, &long, "An\u{7}n")], &HIDDEN).unwrap();
        assert_eq!(n.title, "An n");
        assert!(!n.body.contains('\n'));
        assert!(n.body.chars().count() <= MAX_LINE);
        assert!(n.body.ends_with('…'));
        assert!(n.body.starts_with("Re: word word"));
    }

    #[test]
    fn open_target_round_trips() {
        let id = MessageId::new(AccountId::new("a"), "INBOX/Sub", 7, 42);
        for t in [OpenTarget::Inbox, OpenTarget::Message(id.clone())] {
            assert_eq!(OpenTarget::decode(&t.encode()), Some(t));
        }
        assert_eq!(OpenTarget::Inbox.view(), View::Unified);
        assert_eq!(
            OpenTarget::Message(id).view(),
            View::mailbox(AccountId::new("a"), "INBOX/Sub")
        );
    }

    #[test]
    fn bad_targets_are_rejected() {
        for bad in [
            "",
            "msg",
            "other",
            "msg\u{1f}a\u{1f}INBOX\u{1f}1",
            "msg\u{1f}a\u{1f}INBOX\u{1f}x\u{1f}1",
            "msg\u{1f}a\u{1f}INBOX\u{1f}1\u{1f}-1",
            "msg\u{1f}a\u{1f}INBOX\u{1f}1\u{1f}1\u{1f}9",
            "msg\u{1f}\u{1f}INBOX\u{1f}1\u{1f}1",
        ] {
            assert_eq!(OpenTarget::decode(bad), None, "{bad:?}");
        }
    }
}
