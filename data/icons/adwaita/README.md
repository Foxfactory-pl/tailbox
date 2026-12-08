# Bundled Adwaita symbolic icons

Copied unchanged from the GNOME `adwaita-icon-theme` (symbolic set) and compiled into the
GResource, so the UI has these icons even when the user's icon theme lacks them (or is not
installed) and GTK cannot fall back to Adwaita.

Artwork © the GNOME Project, licensed under the GNU LGPL v3 or CC-BY-SA 3.0 (United States),
at your option. See <https://gitlab.gnome.org/GNOME/adwaita-icon-theme>.

To add one: copy `/usr/share/icons/Adwaita/symbolic/*/NAME-symbolic.svg` here and list it in
`data/tailbox.gresource.xml`. Icons built into GTK itself (`gresource list libgtk-4.so.1`) need
no copy.
