//! Compiles the Blueprint templates in `data/ui/*.blp` to GTK XML and bundles them, together
//! with the CSS, into the `GResource` (`data/tailbox.gresource.xml`).
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

fn main() {
    let data = Path::new("../../data");
    let ui_dir = data.join("ui");
    println!("cargo:rerun-if-changed={}", ui_dir.display());
    println!(
        "cargo:rerun-if-changed={}",
        data.join("style.css").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        data.join("tailbox.gresource.xml").display()
    );

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by cargo"));
    let out_ui = out.join("ui");
    fs::create_dir_all(&out_ui).expect("create output dir for compiled UI files");

    let blueprints: Vec<PathBuf> = fs::read_dir(&ui_dir)
        .expect("data/ui exists")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "blp"))
        .collect();
    let status = Command::new("blueprint-compiler")
        .arg("batch-compile")
        .arg(&out_ui)
        .arg(&ui_dir)
        .args(&blueprints)
        .status()
        .expect("blueprint-compiler not found: sudo apt install blueprint-compiler");
    assert!(status.success(), "blueprint-compiler failed");

    glib_build_tools::compile_resources(
        &[
            data.to_str().expect("utf-8 path"),
            out.to_str().expect("utf-8 path"),
        ],
        "../../data/tailbox.gresource.xml",
        "tailbox.gresource",
    );
}
