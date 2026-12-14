//! Preferences view-model (DESIGN.md §2.9): which pages, sections and rows the dialog shows,
//! what each toggle does to the [`FeatureFlags`], and which rows are unavailable.
//!
//! Pure: the dialog in `ui/widgets/prefs.rs` renders [`prefs_vm`] and turns a switch flip into
//! [`apply_toggle`] + `Action::SetFeatures`.

use tailbox_core::config::{CacheConfig, ColorScheme, UiConfig};
use tailbox_core::{Account, FeatureFlags};

/// One switch of the dialog; maps to one [`FeatureFlags`] field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Toggle {
    /// Desktop notifications for new mail.
    Notifications,
    /// Sender and subject in notifications.
    NotificationContent,
    /// Full folder tree in the sidebar.
    FolderTree,
    /// Single-key shortcuts.
    SingleKeyShortcuts,
    /// Star / flag messages.
    Star,
    /// Priority header.
    Priority,
    /// Conversation threading.
    Threading,
    /// Sanitized `WebKit` HTML view.
    WebkitView,
    /// Load remote images in the HTML view.
    RemoteImages,
    /// Read-receipt requests.
    ReadReceipts,
    /// HTML compose.
    HtmlCompose,
    /// Signatures.
    Signatures,
}

impl Toggle {
    /// Every toggle in dialog order.
    pub const ALL: [Toggle; 12] = [
        Toggle::Notifications,
        Toggle::NotificationContent,
        Toggle::FolderTree,
        Toggle::SingleKeyShortcuts,
        Toggle::Star,
        Toggle::Priority,
        Toggle::Threading,
        Toggle::WebkitView,
        Toggle::RemoteImages,
        Toggle::ReadReceipts,
        Toggle::HtmlCompose,
        Toggle::Signatures,
    ];

    /// Current value in `flags`.
    pub fn get(self, flags: &FeatureFlags) -> bool {
        match self {
            Toggle::Notifications => flags.notifications,
            Toggle::NotificationContent => flags.notification_content,
            Toggle::FolderTree => flags.folder_tree,
            Toggle::SingleKeyShortcuts => flags.single_key_shortcuts,
            Toggle::Star => flags.star,
            Toggle::Priority => flags.priority,
            Toggle::Threading => flags.threading,
            Toggle::WebkitView => flags.webkit_view,
            Toggle::RemoteImages => flags.remote_images,
            Toggle::ReadReceipts => flags.read_receipts,
            Toggle::HtmlCompose => flags.html_compose,
            Toggle::Signatures => flags.signatures,
        }
    }

    fn set(self, flags: &mut FeatureFlags, on: bool) {
        match self {
            Toggle::Notifications => flags.notifications = on,
            Toggle::NotificationContent => flags.notification_content = on,
            Toggle::FolderTree => flags.folder_tree = on,
            Toggle::SingleKeyShortcuts => flags.single_key_shortcuts = on,
            Toggle::Star => flags.star = on,
            Toggle::Priority => flags.priority = on,
            Toggle::Threading => flags.threading = on,
            Toggle::WebkitView => flags.webkit_view = on,
            Toggle::RemoteImages => flags.remote_images = on,
            Toggle::ReadReceipts => flags.read_receipts = on,
            Toggle::HtmlCompose => flags.html_compose = on,
            Toggle::Signatures => flags.signatures = on,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Toggle::Notifications => "Desktop notifications",
            Toggle::NotificationContent => "Show message details",
            Toggle::FolderTree => "Folder tree",
            Toggle::SingleKeyShortcuts => "Single-key shortcuts",
            Toggle::Star => "Stars",
            Toggle::Priority => "Message priority",
            Toggle::Threading => "Conversation threading",
            Toggle::WebkitView => "Rich HTML view",
            Toggle::RemoteImages => "Load remote images",
            Toggle::ReadReceipts => "Read receipts",
            Toggle::HtmlCompose => "Compose HTML mail",
            Toggle::Signatures => "Signatures",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Toggle::Notifications => "Show a notification when new mail arrives.",
            Toggle::NotificationContent => {
                "Name the sender and subject. Turn off to keep them off the lock screen."
            }
            Toggle::FolderTree => "Show every folder of an account, not only the standard ones.",
            Toggle::SingleKeyShortcuts => {
                "j and k to move, e to archive, # to delete, ! for spam, u to mark unread."
            }
            Toggle::Star => "Show and set stars on messages.",
            Toggle::Priority => "Mark high and low priority messages in the reader.",
            Toggle::Threading => "Group messages into conversations.",
            Toggle::WebkitView => {
                "Show HTML mail formatted instead of as plain text. Sanitized, no scripts."
            }
            Toggle::RemoteImages => {
                "Fetch images from the internet. Senders can see that you opened the mail."
            }
            Toggle::ReadReceipts => "Offer to request a read receipt when you send.",
            Toggle::HtmlCompose => "Write messages with formatting.",
            Toggle::Signatures => "Add a signature per account.",
        }
    }

    /// Whether the feature is implemented in this build. Unimplemented switches are shown
    /// disabled rather than pretending to work.
    fn implemented(self, webkit_built: bool) -> bool {
        match self {
            Toggle::Threading | Toggle::ReadReceipts | Toggle::HtmlCompose | Toggle::Signatures => {
                false
            }
            Toggle::WebkitView | Toggle::RemoteImages => webkit_built,
            _ => true,
        }
    }
}

/// A row with a switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToggleRow {
    /// Which flag it flips.
    pub toggle: Toggle,
    /// Row title.
    pub title: &'static str,
    /// One-line explanation (replaced by the reason when the row is unavailable).
    pub subtitle: String,
    /// Switch position.
    pub active: bool,
    /// The user may flip it.
    pub sensitive: bool,
}

/// Rows under one heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Heading (may be empty).
    pub title: &'static str,
    /// Switches.
    pub rows: Vec<ToggleRow>,
}

/// An account line on the Accounts page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRow {
    /// Display name.
    pub name: String,
    /// Address.
    pub email: String,
}

/// Choices of the colour scheme row, in display order.
pub const SCHEMES: [(ColorScheme, &str); 3] = [
    (ColorScheme::System, "Follow system"),
    (ColorScheme::Light, "Light"),
    (ColorScheme::Dark, "Dark"),
];

/// Choices of the body-cache size row in MiB.
pub const CACHE_CHOICES_MB: [u64; 5] = [100, 250, 500, 1000, 2000];

/// Index of `scheme` in [`SCHEMES`].
pub fn scheme_index(scheme: ColorScheme) -> u32 {
    u32::try_from(SCHEMES.iter().position(|(s, _)| *s == scheme).unwrap_or(0)).unwrap_or(0)
}

/// The scheme at `index` (system when out of range).
pub fn scheme_at(index: u32) -> ColorScheme {
    SCHEMES
        .get(index as usize)
        .map_or(ColorScheme::System, |(s, _)| *s)
}

/// Index of the choice closest to `mb` in [`CACHE_CHOICES_MB`].
pub fn cache_index(mb: u64) -> u32 {
    CACHE_CHOICES_MB
        .iter()
        .enumerate()
        .min_by_key(|(_, c)| c.abs_diff(mb))
        .map_or(0, |(i, _)| u32::try_from(i).unwrap_or(0))
}

/// The cache size at `index` (the default when out of range).
pub fn cache_at(index: u32) -> u64 {
    CACHE_CHOICES_MB
        .get(index as usize)
        .copied()
        .unwrap_or(CacheConfig::default().body_cache_max_mb)
}

/// Label of a cache size ("500 MB", "1 GB").
pub fn cache_label(mb: u64) -> String {
    if mb >= 1000 && mb.is_multiple_of(1000) {
        format!("{} GB", mb / 1000)
    } else {
        format!("{mb} MB")
    }
}

/// Everything the dialog shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefsVm {
    /// Accounts page: configured accounts (the page also offers "Add account").
    pub accounts: Vec<AccountRow>,
    /// Appearance page: colour scheme and animations.
    pub ui: UiConfig,
    /// Appearance page: sections of switches.
    pub appearance: Vec<Section>,
    /// Reading page: sections of switches.
    pub reading: Vec<Section>,
    /// Advanced page: sections of switches.
    pub advanced: Vec<Section>,
    /// Advanced page: body cache limit.
    pub cache: CacheConfig,
}

fn row(t: Toggle, flags: &FeatureFlags, webkit_built: bool) -> ToggleRow {
    let mut sensitive = t.implemented(webkit_built);
    let mut subtitle = t.subtitle().to_owned();
    if !sensitive {
        subtitle = match t {
            Toggle::WebkitView | Toggle::RemoteImages => {
                "Not included in this build (it needs the webkit feature).".into()
            }
            _ => "Not available yet.".into(),
        };
    } else if t == Toggle::RemoteImages && !flags.webkit_view {
        sensitive = false;
        subtitle = "Turn on the rich HTML view first.".into();
    }
    ToggleRow {
        toggle: t,
        title: t.title(),
        subtitle,
        active: t.get(flags),
        sensitive,
    }
}

fn section(title: &'static str, toggles: &[Toggle], flags: &FeatureFlags, wk: bool) -> Section {
    Section {
        title,
        rows: toggles.iter().map(|t| row(*t, flags, wk)).collect(),
    }
}

/// Build the dialog model. `webkit_built` is whether this binary has the `webkit` feature.
pub fn prefs_vm(
    flags: &FeatureFlags,
    accounts: &[Account],
    ui: &UiConfig,
    cache: &CacheConfig,
    webkit_built: bool,
) -> PrefsVm {
    PrefsVm {
        accounts: accounts
            .iter()
            .map(|a| AccountRow {
                name: a.display_name.clone(),
                email: a.email.clone(),
            })
            .collect(),
        ui: ui.clone(),
        appearance: vec![section(
            "Sidebar",
            &[Toggle::FolderTree],
            flags,
            webkit_built,
        )],
        reading: vec![
            section(
                "Messages",
                &[Toggle::Star, Toggle::Priority, Toggle::Threading],
                flags,
                webkit_built,
            ),
            section(
                "HTML mail",
                &[Toggle::WebkitView, Toggle::RemoteImages],
                flags,
                webkit_built,
            ),
        ],
        advanced: vec![
            section(
                "Notifications and keyboard",
                &[
                    Toggle::Notifications,
                    Toggle::NotificationContent,
                    Toggle::SingleKeyShortcuts,
                ],
                flags,
                webkit_built,
            ),
            section(
                "Writing",
                &[
                    Toggle::ReadReceipts,
                    Toggle::HtmlCompose,
                    Toggle::Signatures,
                ],
                flags,
                webkit_built,
            ),
        ],
        cache: cache.clone(),
    }
}

/// The flags after the user flipped `toggle` to `on`. Unavailable switches are ignored
/// (the widget disables them, this keeps the rule testable and safe).
pub fn apply_toggle(
    flags: &FeatureFlags,
    toggle: Toggle,
    on: bool,
    webkit_built: bool,
) -> FeatureFlags {
    let mut next = *flags;
    if !toggle.implemented(webkit_built) {
        return next;
    }
    toggle.set(&mut next, on);
    next
}

/// Whether the reader should show the sanitized HTML view: the setting is on, the build has
/// `WebKit`, and the message has an HTML part.
pub fn html_view_active(flags: &FeatureFlags, webkit_built: bool, has_html: bool) -> bool {
    flags.webkit_view && webkit_built && has_html
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_rows(vm: &PrefsVm) -> Vec<&ToggleRow> {
        [&vm.appearance, &vm.reading, &vm.advanced]
            .into_iter()
            .flatten()
            .flat_map(|s| s.rows.iter())
            .collect()
    }

    fn vm(flags: &FeatureFlags, wk: bool) -> PrefsVm {
        prefs_vm(
            flags,
            &[],
            &UiConfig::default(),
            &CacheConfig::default(),
            wk,
        )
    }

    #[test]
    fn every_toggle_has_exactly_one_row_in_all_pages() {
        let v = vm(&FeatureFlags::default(), true);
        let rows = all_rows(&v);
        assert_eq!(rows.len(), Toggle::ALL.len());
        for t in Toggle::ALL {
            assert_eq!(rows.iter().filter(|r| r.toggle == t).count(), 1, "{t:?}");
        }
    }

    #[test]
    fn rows_mirror_the_flags() {
        let v = vm(&FeatureFlags::default(), true);
        for r in all_rows(&v) {
            let expected = matches!(
                r.toggle,
                Toggle::Notifications | Toggle::NotificationContent | Toggle::FolderTree
            );
            assert_eq!(r.active, expected, "{:?}", r.toggle);
        }
    }

    #[test]
    fn get_and_set_round_trip_for_every_toggle() {
        for t in Toggle::ALL {
            let mut f = FeatureFlags::default();
            let before = t.get(&f);
            t.set(&mut f, !before);
            assert_eq!(t.get(&f), !before, "{t:?}");
            // flipping one toggle changes only that flag
            let changed = Toggle::ALL
                .iter()
                .filter(|o| o.get(&f) != o.get(&FeatureFlags::default()))
                .count();
            assert_eq!(changed, 1, "{t:?}");
        }
    }

    #[test]
    fn unimplemented_features_are_disabled_and_ignored() {
        let v = vm(&FeatureFlags::default(), true);
        for r in all_rows(&v) {
            if matches!(
                r.toggle,
                Toggle::Threading | Toggle::ReadReceipts | Toggle::HtmlCompose | Toggle::Signatures
            ) {
                assert!(!r.sensitive, "{:?}", r.toggle);
                assert!(r.subtitle.contains("Not available"));
                let f = apply_toggle(&FeatureFlags::default(), r.toggle, true, true);
                assert_eq!(f, FeatureFlags::default());
            }
        }
    }

    #[test]
    fn webkit_rows_need_the_build_feature() {
        let v = vm(&FeatureFlags::default(), false);
        let rows = all_rows(&v);
        let w = rows
            .iter()
            .find(|r| r.toggle == Toggle::WebkitView)
            .unwrap();
        assert!(!w.sensitive && w.subtitle.contains("webkit"));
        let f = apply_toggle(&FeatureFlags::default(), Toggle::WebkitView, true, false);
        assert!(!f.webkit_view);
        assert!(!html_view_active(
            &FeatureFlags {
                webkit_view: true,
                ..FeatureFlags::default()
            },
            false,
            true
        ));
    }

    #[test]
    fn remote_images_follow_the_html_view() {
        let off = vm(&FeatureFlags::default(), true);
        let r = all_rows(&off)
            .into_iter()
            .find(|r| r.toggle == Toggle::RemoteImages)
            .unwrap()
            .clone();
        assert!(!r.sensitive && r.subtitle.contains("first"));
        let on_flags = FeatureFlags {
            webkit_view: true,
            ..FeatureFlags::default()
        };
        let on = vm(&on_flags, true);
        let r = all_rows(&on)
            .into_iter()
            .find(|r| r.toggle == Toggle::RemoteImages)
            .unwrap()
            .clone();
        assert!(r.sensitive);
        assert!(html_view_active(&on_flags, true, true));
        assert!(!html_view_active(&on_flags, true, false));
    }

    #[test]
    fn apply_toggle_changes_one_flag() {
        let f = apply_toggle(&FeatureFlags::default(), Toggle::Star, true, true);
        assert!(f.star && f.notifications);
        let f = apply_toggle(&f, Toggle::Notifications, false, true);
        assert!(!f.notifications && f.star);
    }

    #[test]
    fn scheme_and_cache_mapping() {
        for (i, (s, _)) in SCHEMES.iter().enumerate() {
            let i = u32::try_from(i).unwrap();
            assert_eq!(scheme_index(*s), i);
            assert_eq!(scheme_at(i), *s);
        }
        assert_eq!(scheme_at(99), ColorScheme::System);
        assert_eq!(cache_at(cache_index(500)), 500);
        assert_eq!(cache_index(480), 2);
        assert_eq!(cache_index(5000), 4);
        assert_eq!(cache_at(99), 500);
        assert_eq!(cache_label(500), "500 MB");
        assert_eq!(cache_label(2000), "2 GB");
        assert_eq!(cache_label(1500), "1500 MB");
    }

    #[test]
    fn accounts_listed() {
        use tailbox_core::{AccountId, AuthKind, Security, ServerCfg};
        let s = ServerCfg {
            host: "h".into(),
            port: 1,
            security: Security::Tls,
        };
        let a = Account {
            id: AccountId::new("a"),
            display_name: "Work".into(),
            email: "w@example.com".into(),
            imap: s.clone(),
            smtp: s,
            auth: AuthKind::Password,
            special_folders: vec![],
        };
        let v = prefs_vm(
            &FeatureFlags::default(),
            &[a],
            &UiConfig::default(),
            &CacheConfig::default(),
            false,
        );
        assert_eq!(v.accounts[0].name, "Work");
        assert_eq!(v.accounts[0].email, "w@example.com");
    }
}
