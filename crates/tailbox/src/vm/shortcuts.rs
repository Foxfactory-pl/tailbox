//! Keyboard shortcuts of the main window (DESIGN.md §2.8): a pure mapping from a key press to
//! an intent, so the rules are tested without a display.
//!
//! | Keys | Intent | When |
//! |---|---|---|
//! | `Ctrl+N`, `Ctrl+R`, `Ctrl+Shift+R`, `Ctrl+L` | compose, reply, reply all, forward | always (not while a dialog is open) |
//! | `Delete` | delete | not while a text field has focus |
//! | `Ctrl+Z` | undo the newest undoable action | not while a text field has focus (it undoes typing there) |
//! | `Ctrl+A` | select every loaded message | not while a text field or the message body has focus (it selects text there) |
//! | `e`, `#`, `!`, `u` | archive, delete, spam, mark unread | only with [`FeatureFlags::single_key_shortcuts`](tailbox_core::FeatureFlags), not in a text field |
//! | `j`, `k`, `/` | next, previous message, search | same as above |
//!
//! `F5` (refresh) and `Alt+Up` / `Alt+Down` stay application accelerators.

use super::actions::MailAction;
use super::compose::ComposeCommand;

/// The key part of a key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// A printable character (as produced by the keyboard layout, so `#` and `!` arrive as such).
    Char(char),
    /// The `Delete` key.
    Delete,
    /// Anything else.
    Other,
}

/// A key press with its modifiers.
#[allow(clippy::struct_excessive_bools)] // one bool per modifier
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyPress {
    /// The key.
    pub key: Key,
    /// `Ctrl` held.
    pub ctrl: bool,
    /// `Shift` held.
    pub shift: bool,
    /// `Alt` held.
    pub alt: bool,
    /// `Super` held.
    pub logo: bool,
}

impl KeyPress {
    /// A key without modifiers.
    pub const fn plain(key: Key) -> Self {
        Self {
            key,
            ctrl: false,
            shift: false,
            alt: false,
            logo: false,
        }
    }

    /// The key with `Ctrl` held.
    pub const fn ctrl(key: Key) -> Self {
        Self {
            ctrl: true,
            ..Self::plain(key)
        }
    }
}

/// Where the key press happens.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyContext {
    /// `FeatureFlags::single_key_shortcuts`.
    pub single_key: bool,
    /// A text entry or text view has the keyboard focus.
    pub text_focus: bool,
    /// The reader's message body (the HTML view or a selectable label) has the keyboard focus: `Ctrl+A` selects its
    /// text there, for copying.
    pub body_focus: bool,
    /// A dialog (compose, setup, confirmation) is open over the window.
    pub dialog_open: bool,
}

/// What a shortcut asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// A message action on the selection.
    Mail(MailAction),
    /// Undo the newest undoable action.
    Undo,
    /// Open the compose dialog.
    Compose(ComposeCommand),
    /// Select every loaded message of the list.
    SelectAll,
    /// Open the message `n` rows away.
    Select(i32),
    /// Focus the search.
    Search,
}

/// Map a key press to an intent, or `None` to let GTK handle it.
pub fn intent(press: KeyPress, ctx: KeyContext) -> Option<Intent> {
    if ctx.dialog_open || press.alt || press.logo {
        return None;
    }
    if press.ctrl {
        let Key::Char(c) = press.key else {
            return None;
        };
        if let Some(cmd) = ComposeCommand::from_shortcut(true, press.shift, c) {
            return Some(Intent::Compose(cmd));
        }
        if c.eq_ignore_ascii_case(&'f') && !press.shift {
            return Some(Intent::Search);
        }
        if c.eq_ignore_ascii_case(&'a') && !press.shift && !ctx.text_focus && !ctx.body_focus {
            return Some(Intent::SelectAll);
        }
        let undo = c.eq_ignore_ascii_case(&'z') && !press.shift && !ctx.text_focus;
        return undo.then_some(Intent::Undo);
    }
    if ctx.text_focus {
        return None;
    }
    match press.key {
        Key::Delete => Some(Intent::Mail(MailAction::Delete)),
        Key::Char(c) if ctx.single_key => single_key(c),
        _ => None,
    }
}

const fn single_key(c: char) -> Option<Intent> {
    Some(match c {
        'e' => Intent::Mail(MailAction::Archive),
        '#' => Intent::Mail(MailAction::Delete),
        '!' => Intent::Mail(MailAction::Spam),
        'u' => Intent::Mail(MailAction::MarkUnread),
        'j' => Intent::Select(1),
        'k' => Intent::Select(-1),
        '/' => Intent::Search,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: KeyContext = KeyContext {
        single_key: true,
        text_focus: false,
        body_focus: false,
        dialog_open: false,
    };
    const OFF: KeyContext = KeyContext {
        single_key: false,
        text_focus: false,
        body_focus: false,
        dialog_open: false,
    };

    fn ch(c: char) -> KeyPress {
        KeyPress::plain(Key::Char(c))
    }

    #[test]
    fn always_on_shortcuts() {
        let del = KeyPress::plain(Key::Delete);
        assert_eq!(intent(del, OFF), Some(Intent::Mail(MailAction::Delete)));
        assert_eq!(
            intent(KeyPress::ctrl(Key::Char('z')), OFF),
            Some(Intent::Undo)
        );
        assert_eq!(
            intent(KeyPress::ctrl(Key::Char('n')), OFF),
            Some(Intent::Compose(ComposeCommand::New))
        );
        assert_eq!(
            intent(KeyPress::ctrl(Key::Char('r')), OFF),
            Some(Intent::Compose(ComposeCommand::Reply))
        );
        let reply_all = KeyPress {
            shift: true,
            ..KeyPress::ctrl(Key::Char('R'))
        };
        assert_eq!(
            intent(reply_all, OFF),
            Some(Intent::Compose(ComposeCommand::ReplyAll))
        );
        assert_eq!(
            intent(KeyPress::ctrl(Key::Char('l')), OFF),
            Some(Intent::Compose(ComposeCommand::Forward))
        );
    }

    #[test]
    fn ctrl_a_selects_all_outside_text_fields() {
        for ctx in [ON, OFF] {
            assert_eq!(
                intent(KeyPress::ctrl(Key::Char('a')), ctx),
                Some(Intent::SelectAll)
            );
        }
        let shifted = KeyPress {
            shift: true,
            ..KeyPress::ctrl(Key::Char('A'))
        };
        assert_eq!(intent(shifted, OFF), None);
        assert_eq!(intent(ch('a'), ON), None);
        // In the message body Ctrl+A keeps selecting its text; other shortcuts are unaffected.
        let body = KeyContext {
            body_focus: true,
            ..ON
        };
        assert_eq!(intent(KeyPress::ctrl(Key::Char('a')), body), None);
        assert_eq!(
            intent(KeyPress::ctrl(Key::Char('z')), body),
            Some(Intent::Undo)
        );
    }

    #[test]
    fn single_keys_need_the_flag() {
        for c in ['e', '#', '!', 'u', 'j', 'k', '/'] {
            assert_eq!(intent(ch(c), OFF), None, "{c} fired with the flag off");
            assert!(intent(ch(c), ON).is_some(), "{c} did not fire");
        }
        assert_eq!(intent(ch('e'), ON), Some(Intent::Mail(MailAction::Archive)));
        assert_eq!(intent(ch('#'), ON), Some(Intent::Mail(MailAction::Delete)));
        assert_eq!(intent(ch('!'), ON), Some(Intent::Mail(MailAction::Spam)));
        assert_eq!(
            intent(ch('u'), ON),
            Some(Intent::Mail(MailAction::MarkUnread))
        );
        assert_eq!(intent(ch('j'), ON), Some(Intent::Select(1)));
        assert_eq!(intent(ch('k'), ON), Some(Intent::Select(-1)));
        assert_eq!(intent(ch('/'), ON), Some(Intent::Search));
        // Ctrl+F always searches, even while typing and with single keys off
        let ctrl_f = KeyPress {
            ctrl: true,
            ..ch('f')
        };
        assert_eq!(intent(ctrl_f, OFF), Some(Intent::Search));
        let shifted = KeyPress {
            shift: true,
            ..ctrl_f
        };
        assert_eq!(intent(shifted, OFF), None);
        assert_eq!(intent(ch('x'), ON), None);
        assert_eq!(intent(KeyPress::plain(Key::Other), ON), None);
        // `#` and `!` are typed with Shift on most layouts.
        let hash = KeyPress {
            shift: true,
            ..ch('#')
        };
        assert_eq!(intent(hash, ON), Some(Intent::Mail(MailAction::Delete)));
    }

    #[test]
    fn nothing_but_compose_fires_in_a_text_field() {
        let typing = KeyContext {
            text_focus: true,
            ..ON
        };
        for c in ['e', '#', '!', 'u', 'j', 'k', '/'] {
            assert_eq!(intent(ch(c), typing), None);
        }
        assert_eq!(intent(KeyPress::plain(Key::Delete), typing), None);
        assert_eq!(intent(KeyPress::ctrl(Key::Char('z')), typing), None);
        assert_eq!(intent(KeyPress::ctrl(Key::Char('a')), typing), None);
        assert_eq!(
            intent(KeyPress::ctrl(Key::Char('n')), typing),
            Some(Intent::Compose(ComposeCommand::New))
        );
    }

    #[test]
    fn dialogs_and_other_modifiers_block_everything() {
        let dialog = KeyContext {
            dialog_open: true,
            ..ON
        };
        assert_eq!(intent(KeyPress::ctrl(Key::Char('n')), dialog), None);
        assert_eq!(intent(KeyPress::plain(Key::Delete), dialog), None);
        let alt = KeyPress {
            alt: true,
            ..ch('e')
        };
        assert_eq!(intent(alt, ON), None);
        let logo = KeyPress {
            logo: true,
            ..KeyPress::plain(Key::Delete)
        };
        assert_eq!(intent(logo, ON), None);
        // Ctrl with a non-character key, Ctrl+Shift+Z and unknown Ctrl chords do nothing.
        assert_eq!(intent(KeyPress::ctrl(Key::Delete), ON), None);
        let redo = KeyPress {
            shift: true,
            ..KeyPress::ctrl(Key::Char('Z'))
        };
        assert_eq!(intent(redo, ON), None);
        assert_eq!(intent(KeyPress::ctrl(Key::Char('e')), ON), None);
        // Ctrl+single key is not the single key.
        assert_eq!(intent(KeyPress::ctrl(Key::Char('j')), ON), None);
    }
}
