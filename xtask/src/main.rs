//! `cargo xtask <task>`: developer automation for Tailbox.
//!
//! Process-spawning glue only; the testable logic lives in [`rules`] and is
//! excluded-from-coverage-free. This file itself is excluded from the coverage gate.
#![allow(clippy::print_stdout, clippy::print_stderr)]

mod package;
mod rules;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const HELP: &str = "\
cargo xtask <task>

  ci        everything CI runs: fmt, clippy, typos, deps rule, nextest+coverage, deny, docs
  fmt       cargo fmt --check
  lint      cargo clippy -D warnings
  test      cargo nextest run (fast unit suite)
  coverage  nextest under llvm-cov, fail under 90 % lines (HTML report in target/llvm-cov/html)
  deps      verify the internal dependency rule (DESIGN.md 2.2)
  deny      cargo deny check
  doc       cargo doc with warnings denied
  bench     criterion benchmarks (search p95 on 100k messages, tailbox-store)
  it        Docker integration tests: Dovecot + GreenMail (tests/it, needs docker + openssl)
  smoke     GTK smoke tests of the app (needs a display or xvfb-run)
  package-check  validate AppStream metainfo, desktop file and packaging consistency (CI-cheap)
  package   package-check, then release build and `cargo deb` (needs cargo-deb; see docs/PACKAGING.md)
  install   package, then (re)install the .deb with `sudo apt install --reinstall` (asks for
            your password; works for a first install and for an update)
  uninstall `sudo apt remove tailbox` (keeps ~/.config/tailbox and ~/.local/share/tailbox)
  bench-startup  release build, 5 runs of `tailbox --demo --bench-startup` (time and RSS)
";

/// Regex of files excluded from the coverage gate: thin GTK widget glue and process glue.
/// Keep in sync with the list in docs/TESTING.md.
const COVERAGE_EXCLUDE: &str =
    r"(crates/tailbox/src/ui/(widgets|search)/|crates/tailbox/src/main\.rs|xtask/src/main\.rs)";

fn main() -> ExitCode {
    let task = std::env::args().nth(1).unwrap_or_default();
    let result = match task.as_str() {
        "ci" => ci(),
        "fmt" => run("cargo", &["fmt", "--all", "--check"]),
        "lint" => lint(),
        "test" => run("cargo", &["nextest", "run", "--no-tests=pass"]),
        "coverage" => coverage(),
        "deps" => deps(),
        "deny" => run("cargo", &["deny", "check"]),
        "doc" => doc(),
        "bench" => run("cargo", &["bench", "-p", "tailbox-store"]),
        "it" => it(),
        "smoke" => smoke(),
        "bench-startup" => bench_startup(),
        "package-check" => package_check(),
        "package" => package(),
        "install" => install(),
        "uninstall" => run("sudo", &["apt", "remove", "tailbox"]),
        _ => {
            print!("{HELP}");
            return if task.is_empty() || task == "help" {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("xtask: {msg}");
            ExitCode::FAILURE
        }
    }
}

/// GTK smoke tests (`crates/tailbox/tests/smoke.rs`): need a display, or `xvfb-run` to fake one.
fn smoke() -> Result<(), String> {
    let has_display =
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    let test = [
        "test",
        "-p",
        "tailbox",
        "--test",
        "smoke",
        "--",
        "--ignored",
        "--test-threads=1",
    ];
    if has_display {
        run("cargo", &test)
    } else {
        let mut args = vec!["-a", "cargo"];
        args.extend(test);
        run("xvfb-run", &args)
    }
}

/// Validate the `AppStream` metainfo and the desktop file with the distro tools, and check that
/// metainfo, workspace version and Flatpak manifest agree.
fn package_check() -> Result<(), String> {
    let root = workspace_root();
    let read = |rel: &str| {
        std::fs::read_to_string(root.join(rel)).map_err(|e| format!("cannot read {rel}: {e}"))
    };
    let problems = package::check_consistency(
        &read("Cargo.toml")?,
        &read("data/pl.foxfactory.Tailbox.metainfo.xml")?,
        &read("packaging/flatpak/pl.foxfactory.Tailbox.yml")?,
    );
    if !problems.is_empty() {
        return Err(format!(
            "packaging files disagree:\n  {}",
            problems.join("\n  ")
        ));
    }
    let stale = package::stale_flatpak_sources(
        &read("Cargo.lock")?,
        &read("packaging/flatpak/cargo-sources.json")?,
    );
    if !stale.is_empty() {
        return Err(format!(
            "packaging/flatpak/cargo-sources.json is out of date for: {}\n  run packaging/flatpak/generate-sources.sh",
            stale.join(", ")
        ));
    }
    // `--no-net`: screenshot URLs only exist once the files are on the default branch.
    run(
        "appstreamcli",
        &[
            "validate",
            "--no-net",
            "data/pl.foxfactory.Tailbox.metainfo.xml",
        ],
    )?;
    run(
        "desktop-file-validate",
        &["data/pl.foxfactory.Tailbox.desktop"],
    )
}

/// Build the `.deb` (`target/debian/*.deb`). For a package that also runs on Ubuntu 24.04 build
/// inside an `ubuntu:24.04` container (`packaging/docker/build-deb.sh`), see docs/PACKAGING.md.
fn package() -> Result<(), String> {
    package_check()?;
    run(
        "cargo",
        &["build", "--release", "--locked", "-p", "tailbox"],
    )?;
    run("cargo", &["deb", "-p", "tailbox", "--no-build", "--locked"])
}

/// Build the `.deb` on this machine and install it over whatever version is installed. The
/// version number usually does not change between builds, so a plain `apt install` would
/// report it as already installed; `--reinstall` replaces it anyway.
fn install() -> Result<(), String> {
    package()?;
    let dir = workspace_root().join("target/debian");
    let entries: Vec<(String, std::time::SystemTime)> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let modified = e.metadata().ok()?.modified().ok()?;
            Some((e.file_name().to_string_lossy().into_owned(), modified))
        })
        .collect();
    let deb = package::newest_deb(&entries)
        .ok_or_else(|| format!("no tailbox_*.deb in {}", dir.display()))?;
    let path = dir.join(deb);
    run(
        "sudo",
        &[
            "apt",
            "install",
            "--reinstall",
            "-y",
            &path.to_string_lossy(),
        ],
    )?;
    println!("installed {deb}; quit any running Tailbox and start it again to use the new build");
    Ok(())
}

/// Startup time and RSS of the release build with three demo accounts (docs/perf/m4.md).
fn bench_startup() -> Result<(), String> {
    run("cargo", &["build", "--release", "-p", "tailbox"])?;
    let bin = workspace_root().join("target/release/tailbox");
    for i in 1..=5 {
        println!("run {i}:");
        let status = Command::new(&bin)
            .args(["--demo", "--bench-startup"])
            .env("GSK_RENDERER", "cairo")
            .status()
            .map_err(|e| format!("cannot start {}: {e}", bin.display()))?;
        if !status.success() {
            return Err(format!("run {i} failed"));
        }
    }
    Ok(())
}

fn run(program: &str, args: &[&str]) -> Result<(), String> {
    println!("$ {program} {}", args.join(" "));
    let status = Command::new(program)
        .args(args)
        .status()
        .map_err(|e| format!("cannot start `{program}`: {e} (is it installed?)"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{program} {}` failed", args.join(" ")))
    }
}

fn run_in(dir: &Path, program: &str, args: &[&str], env: &[(&str, &str)]) -> Result<(), String> {
    println!("$ {program} {}", args.join(" "));
    let status = Command::new(program)
        .args(args)
        .current_dir(dir)
        .envs(env.iter().copied())
        .status()
        .map_err(|e| format!("cannot start `{program}`: {e} (is it installed?)"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{program} {}` failed", args.join(" ")))
    }
}

/// Throw-away CA plus a `localhost` server certificate (PEM for Dovecot, PKCS#12 for `GreenMail`).
fn it_certs(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let ext = dir.join("san.ext");
    std::fs::write(&ext, "subjectAltName=DNS:localhost,IP:127.0.0.1\n")
        .map_err(|e| format!("{}: {e}", ext.display()))?;
    let o = |args: &[&str]| run_in(dir, "openssl", args, &[]);
    o(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-days",
        "2",
        "-subj",
        "/CN=Tailbox IT CA",
        "-keyout",
        "ca.key",
        "-out",
        "ca.crt",
    ])?;
    o(&[
        "req",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-subj",
        "/CN=localhost",
        "-keyout",
        "server.key",
        "-out",
        "server.csr",
    ])?;
    o(&[
        "x509",
        "-req",
        "-in",
        "server.csr",
        "-CA",
        "ca.crt",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-days",
        "2",
        "-extfile",
        "san.ext",
        "-out",
        "server.crt",
    ])?;
    o(&[
        "pkcs12",
        "-export",
        "-in",
        "server.crt",
        "-inkey",
        "server.key",
        "-certfile",
        "ca.crt",
        "-name",
        "greenmail",
        "-passout",
        "pass:changeit",
        "-out",
        "server.p12",
    ])?;
    // The containers run as other users; the key is throw-away test material.
    for f in ["server.key", "server.p12", "server.crt", "ca.crt"] {
        run_in(dir, "chmod", &["0644", f], &[])?;
    }
    Ok(())
}

/// Integration tests against real servers in Docker (tests/it/README.md).
fn it() -> Result<(), String> {
    let root = workspace_root();
    let certs = root.join("target/it/certs");
    it_certs(&certs)?;
    let certs_s = certs.to_string_lossy().into_owned();
    let ca = certs.join("ca.crt").to_string_lossy().into_owned();
    let compose = ["compose", "-f", "tests/it/docker-compose.yml"];
    let env = [("TAILBOX_IT_CERTS", certs_s.as_str())];
    let mut up = compose.to_vec();
    up.extend(["up", "-d", "--wait"]);
    run_in(&root, "docker", &up, &env)?;
    // The app crate (live backend test) needs GTK to build; it is not a default member.
    let mut packages = vec!["-p", "tailbox-sync"];
    if gtk_available() {
        packages.extend(["-p", "tailbox"]);
    } else {
        eprintln!("warning: GTK4/libadwaita dev packages not found; skipping the app's test");
    }
    let mut args = vec!["nextest", "run"];
    args.extend(packages);
    args.extend([
        "--test",
        "it",
        "--run-ignored",
        "only",
        "--test-threads",
        "1",
        "--no-capture",
    ]);
    let result = run_in(
        &root,
        "cargo",
        &args,
        &[
            ("TAILBOX_IT_CA", ca.as_str()),
            // Real servers: allow far more than the unit-test 50 ms budget.
            ("NEXTEST_PROFILE", "it"),
        ],
    );
    let mut down = compose.to_vec();
    down.extend(["down", "-v"]);
    let stopped = run_in(&root, "docker", &down, &env);
    result.and(stopped)
}

/// True when GTK4 and libadwaita development files are visible to pkg-config.
fn gtk_available() -> bool {
    Command::new("pkg-config")
        .args(["--exists", "gtk4", "libadwaita-1"])
        .status()
        .is_ok_and(|s| s.success())
}

/// Workspace scope: the whole workspace when GTK is present, else without the app.
/// On CI (`CI` env var set) a missing GTK is an error, never a silent skip.
fn scope() -> Result<Vec<&'static str>, String> {
    if gtk_available() {
        return Ok(vec!["--workspace"]);
    }
    if std::env::var_os("CI").is_some() {
        return Err("GTK4/libadwaita dev packages missing on CI".into());
    }
    eprintln!(
        "warning: GTK4/libadwaita dev packages not found; skipping the `tailbox` app crate.\n\
         Install: sudo apt install libgtk-4-dev libadwaita-1-dev blueprint-compiler"
    );
    Ok(vec!["--workspace", "--exclude", "tailbox"])
}

fn lint() -> Result<(), String> {
    let mut args = vec!["clippy"];
    args.extend(scope()?);
    args.extend(["--all-targets", "--", "-D", "warnings"]);
    run("cargo", &args)
}

fn doc() -> Result<(), String> {
    // SAFETY-free: env var applies only to the child process below.
    println!("$ RUSTDOCFLAGS=-Dwarnings cargo doc --no-deps");
    let mut args = vec!["doc", "--no-deps"];
    args.extend(scope()?);
    let status = Command::new("cargo")
        .args(&args)
        .env("RUSTDOCFLAGS", "-D warnings")
        .status()
        .map_err(|e| format!("cannot start cargo: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("cargo doc failed".into())
    }
}

fn coverage() -> Result<(), String> {
    let mut args = vec!["llvm-cov", "nextest", "--no-tests=pass"];
    args.extend(scope()?);
    args.extend([
        "--ignore-filename-regex",
        COVERAGE_EXCLUDE,
        "--fail-under-lines",
        "90",
    ]);
    run("cargo", &args)
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn deps() -> Result<(), String> {
    let crates_dir = workspace_root().join("crates");
    let mut graph = BTreeMap::new();
    let entries =
        std::fs::read_dir(&crates_dir).map_err(|e| format!("{}: {e}", crates_dir.display()))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let label = name.clone();
        let manifest = std::fs::read_to_string(entry.path().join("Cargo.toml"))
            .map_err(|e| format!("{name}: {e}"))?;
        graph.insert(
            name,
            rules::internal_deps(&manifest).map_err(|e| format!("{label}: {e}"))?,
        );
    }
    let violations = rules::check_dependency_rule(&graph);
    if violations.is_empty() {
        println!("dependency rule: ok ({} crates)", graph.len());
        Ok(())
    } else {
        Err(format!(
            "dependency rule violated:\n  {}",
            violations.join("\n  ")
        ))
    }
}

type Step = fn() -> Result<(), String>;

fn ci() -> Result<(), String> {
    let steps: [(&str, Step); 7] = [
        ("fmt", || run("cargo", &["fmt", "--all", "--check"])),
        ("clippy", lint),
        ("typos", || run("typos", &[])),
        ("deps rule", deps),
        ("tests + coverage", coverage),
        ("cargo-deny", || run("cargo", &["deny", "check"])),
        ("docs", doc),
    ];
    for (name, step) in steps {
        println!("\n=== {name} ===");
        step().map_err(|e| format!("step `{name}` failed: {e}"))?;
    }
    println!("\ncargo xtask ci: all green");
    Ok(())
}
