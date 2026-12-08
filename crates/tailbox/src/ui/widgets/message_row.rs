//! One row of the message list.

use crate::vm::RowVm;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

mod imp {
    use super::*;

    #[derive(Debug, Default, gtk4::CompositeTemplate)]
    #[template(resource = "/pl/foxfactory/Tailbox/ui/message-row.ui")]
    pub struct MessageRow {
        #[template_child]
        pub stripe: TemplateChild<gtk4::Box>,
        #[template_child]
        pub unread_dot: TemplateChild<gtk4::Image>,
        #[template_child]
        pub sender: TemplateChild<gtk4::Label>,
        #[template_child]
        pub star: TemplateChild<gtk4::Image>,
        #[template_child]
        pub attachment: TemplateChild<gtk4::Image>,
        #[template_child]
        pub time: TemplateChild<gtk4::Label>,
        #[template_child]
        pub subject: TemplateChild<gtk4::Label>,
        #[template_child]
        pub preview: TemplateChild<gtk4::Label>,
        pub color_class: std::cell::RefCell<Option<String>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageRow {
        const NAME: &'static str = "TailboxMessageRow";
        type Type = super::MessageRow;
        type ParentType = gtk4::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessageRow {}
    impl WidgetImpl for MessageRow {}
    impl BoxImpl for MessageRow {}
}

glib::wrapper! {
    /// Row widget bound to a [`RowVm`].
    pub struct MessageRow(ObjectSubclass<imp::MessageRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl MessageRow {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Show `row`.
    pub fn bind(&self, row: &RowVm) {
        let imp = self.imp();
        imp.sender.set_text(&row.sender);
        imp.subject.set_text(&row.subject);
        imp.preview.set_text(&row.preview);
        imp.time.set_text(&row.time);
        imp.star.set_visible(row.starred);
        imp.attachment.set_visible(row.has_attachment);
        imp.stripe.set_visible(true);
        set_class(self, "unread", row.unread);
        set_class(self, "selected", row.selected);
        set_class(self, "has-stripe", row.stripe.is_some());
        let mut current = imp.color_class.borrow_mut();
        if let Some(old) = current.take() {
            self.remove_css_class(&old);
        }
        if let Some(color) = row.stripe {
            let class = format!("account-color-{color}");
            self.add_css_class(&class);
            *current = Some(class);
        }
    }
}

fn set_class(w: &impl IsA<gtk4::Widget>, class: &str, on: bool) {
    if on {
        w.add_css_class(class);
    } else {
        w.remove_css_class(class);
    }
}
