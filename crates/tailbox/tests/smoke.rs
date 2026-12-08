//! GTK smoke tests: start the real app against the demo backend and check that it gets as far as
//! showing a populated list and rendering screenshots.
//!
//! These need a display (X11/Wayland, or `xvfb-run`), so they are `#[ignore]`d and run with
//! `cargo xtask smoke`. They are outside the fast unit suite and the coverage gate.

use std::process::Command;

fn tailbox() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_tailbox"));
    c.env("GSK_RENDERER", "cairo");
    c
}

#[test]
#[ignore = "needs a display; run with `cargo xtask smoke`"]
fn demo_app_shows_a_populated_list() {
    let out = tailbox()
        .args(["--demo", "--bench-startup"])
        .output()
        .expect("start tailbox");
    assert!(out.status.success(), "exit status: {:?}", out.status);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("startup: first populated list in"),
        "unexpected output: {stdout}"
    );
}

#[test]
#[ignore = "needs a display; run with `cargo xtask smoke`"]
fn demo_app_renders_screenshots() {
    let dir = std::env::temp_dir().join(format!("tailbox-smoke-{}", std::process::id()));
    let out = tailbox()
        .args(["--demo", "--color-scheme", "light", "--screenshots"])
        .arg(&dir)
        .output()
        .expect("start tailbox");
    assert!(out.status.success(), "exit status: {:?}", out.status);
    for name in [
        "main-light.png",
        "setup-email-light.png",
        "setup-servers-light.png",
        "compose-light.png",
        "delete-light.png",
        "undo-light.png",
    ] {
        let size = std::fs::metadata(dir.join(name)).map_or(0, |m| m.len());
        assert!(size > 10_000, "{name} missing or too small ({size} bytes)");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
