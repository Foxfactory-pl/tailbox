//! Compiles `data/tailbox.gresource.xml` into the binary.
fn main() {
    glib_build_tools::compile_resources(
        &["../../data"],
        "../../data/tailbox.gresource.xml",
        "tailbox.gresource",
    );
}
