use serde::{Deserialize, Serialize};

/// Optional behaviours that the user can switch on in Settings.
///
/// The `Default` implementation is the contract from DESIGN.md §1.1: only desktop
/// notifications and the folder tree are on; everything else stays hidden until
/// the user enables it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)] // one bool per independent user toggle
pub struct FeatureFlags {
    /// Group messages into conversations.
    pub threading: bool,
    /// Single-key shortcuts (`j/k e # !`).
    pub single_key_shortcuts: bool,
    /// Star / flag messages.
    pub star: bool,
    /// Show and set the priority header.
    pub priority: bool,
    /// Offer read-receipt requests.
    pub read_receipts: bool,
    /// Compose HTML mail.
    pub html_compose: bool,
    /// Load remote images automatically.
    pub remote_images: bool,
    /// Render HTML mail in a sanitized `WebKit` view.
    pub webkit_view: bool,
    /// Per-account signatures.
    pub signatures: bool,
    /// Desktop notifications for new mail.
    pub notifications: bool,
    /// Name the sender and subject in notifications (off: "New message" only, so nothing shows
    /// on a lock screen or a shared screen).
    pub notification_content: bool,
    /// Show the full folder tree in the sidebar.
    pub folder_tree: bool,
}

impl Default for FeatureFlags {
    fn default() -> Self {
        Self {
            threading: false,
            single_key_shortcuts: false,
            star: false,
            priority: false,
            read_receipts: false,
            html_compose: false,
            remote_images: false,
            webkit_view: false,
            signatures: false,
            notifications: true,
            notification_content: true,
            folder_tree: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FeatureFlags;

    #[test]
    fn defaults_match_design_table() {
        let f = FeatureFlags::default();
        assert!(f.notifications && f.folder_tree);
        assert!(!f.threading && !f.single_key_shortcuts && !f.star && !f.priority);
        assert!(!f.read_receipts && !f.html_compose && !f.remote_images);
        assert!(!f.webkit_view && !f.signatures);
    }

    /// Snapshot of the whole default (DESIGN.md §1.1, M7 acceptance): every optional feature is
    /// off; only desktop notifications and the folder tree are on. Adding a flag forces whoever
    /// adds it to decide its default here.
    #[test]
    fn default_snapshot() {
        assert_eq!(
            FeatureFlags::default(),
            FeatureFlags {
                threading: false,
                single_key_shortcuts: false,
                star: false,
                priority: false,
                read_receipts: false,
                html_compose: false,
                remote_images: false,
                webkit_view: false,
                signatures: false,
                notifications: true,
                notification_content: true,
                folder_tree: true,
            }
        );
        let toml = toml::to_string_pretty(&FeatureFlags::default()).unwrap();
        assert_eq!(
            toml,
            "threading = false\nsingle_key_shortcuts = false\nstar = false\npriority = false\n\
             read_receipts = false\nhtml_compose = false\nremote_images = false\n\
             webkit_view = false\nsignatures = false\nnotifications = true\n\
             notification_content = true\nfolder_tree = true\n"
        );
    }
}
