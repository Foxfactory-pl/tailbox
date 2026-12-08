//! The optional sanitized HTML view (`--features webkit`, setting `webkit_view`).
//!
//! The view is created only when a message with HTML is opened and the setting is on, and it is
//! dropped (with its web process) as soon as another message replaces it. Safety rules
//! (DESIGN.md §6): the HTML was already cleaned by `ammonia` in `vm::reader`; JavaScript is off;
//! the session is ephemeral (nothing on disk); no navigation happens inside the view, so a click
//! on a link opens the default browser instead.

use gtk4::prelude::*;
use gtk4::{self as gtk, gio};
use webkit6::prelude::*;
use webkit6::{NavigationType, PolicyDecisionType, Settings, WebView};

/// Height of the view; mail is long, so the view scrolls inside itself.
const VIEW_HEIGHT: i32 = 520;

/// Build a view showing `html`. `allow_remote_images` mirrors `FeatureFlags::remote_images`.
pub(super) fn new(html: &str, allow_remote_images: bool) -> gtk::Widget {
    let settings = Settings::new();
    settings.set_enable_javascript(false);
    settings.set_enable_javascript_markup(false);
    settings.set_enable_media(false);
    settings.set_enable_webgl(false);
    settings.set_enable_page_cache(false);
    settings.set_enable_html5_local_storage(false);
    settings.set_enable_html5_database(false);
    settings.set_auto_load_images(allow_remote_images);

    let session = webkit6::NetworkSession::new_ephemeral();
    let view = WebView::builder()
        .network_session(&session)
        .settings(&settings)
        .build();
    view.set_height_request(VIEW_HEIGHT);
    view.set_hexpand(true);
    view.add_css_class("html-view");

    view.connect_decide_policy(|_, decision, kind| {
        if kind != PolicyDecisionType::NavigationAction
            && kind != PolicyDecisionType::NewWindowAction
        {
            return false; // default handling (responses of the initial load)
        }
        let Some(nav) = decision.downcast_ref::<webkit6::NavigationPolicyDecision>() else {
            return false;
        };
        let action = nav.navigation_action();
        let clicked = action
            .as_ref()
            .is_some_and(|a| a.navigation_type() == NavigationType::LinkClicked);
        if clicked {
            if let Some(uri) = action.and_then(|a| a.request()).and_then(|r| r.uri()) {
                let _ = gio::AppInfo::launch_default_for_uri(&uri, None::<&gio::AppLaunchContext>);
            }
        }
        // Only the initial `load_html` may happen inside the view.
        if clicked || kind == PolicyDecisionType::NewWindowAction {
            decision.ignore();
            return true;
        }
        false
    });
    view.load_html(html, None);
    view.upcast()
}
