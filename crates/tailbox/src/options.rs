//! Command line and environment options.

use std::path::PathBuf;

/// Colour scheme forced by `--color-scheme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scheme {
    /// Follow the system.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

/// What the user asked for on the command line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)] // one bool per command-line switch
pub struct Options {
    /// Use the in-memory demo backend (`--demo` or `TAILBOX_DEMO=1`).
    pub demo: bool,
    /// Real accounts, but keep all data in a temp directory and secrets in memory, and remove
    /// everything on exit (`--ephemeral`). Ignored with `--demo`, which saves nothing anyway.
    pub ephemeral: bool,
    /// Print the time to the first populated list and the RSS, then quit (`--bench-startup`).
    pub bench_startup: bool,
    /// Write screenshots of the main window and account setup into this directory, then quit
    /// (`--screenshots DIR`). Used to produce the pictures in the README.
    pub screenshots: Option<PathBuf>,
    /// Forced colour scheme (`--color-scheme light|dark`).
    pub scheme: Scheme,
    /// Open the account setup dialog at startup (`--open-setup`).
    pub open_setup: bool,
    /// Print the version and exit (`--version`, `-V`).
    pub version: bool,
    /// Print the usage and exit (`--help`, `-h`).
    pub help: bool,
    /// Unknown arguments (reported, then ignored; GTK may consume its own).
    pub unknown: Vec<String>,
}

/// The text of `--help`.
pub const USAGE: &str = "\
Usage: tailbox [OPTIONS]

  --demo                 use fake in-memory accounts (no network, nothing is saved)
  --ephemeral            use real accounts, but save nothing (no keyring, temp data
                         removed on exit)
  --color-scheme S       force light, dark or system
  --open-setup           open the account setup dialog at startup
  --screenshots DIR      write screenshots to DIR, then quit
  --bench-startup        print startup time and memory, then quit
  -V, --version          print the version
  -h, --help             print this help
";

/// The text of `--version`.
pub fn version_line() -> String {
    format!("tailbox {}", env!("CARGO_PKG_VERSION"))
}

impl Options {
    /// Parse `args` (without the program name) and the value of `TAILBOX_DEMO`.
    ///
    /// ```
    /// use tailbox::options::Options;
    /// let o = Options::parse(["--demo", "--bench-startup"].map(String::from), None);
    /// assert!(o.demo && o.bench_startup);
    /// assert!(Options::parse([], Some("1")).demo);
    /// ```
    pub fn parse(args: impl IntoIterator<Item = String>, demo_env: Option<&str>) -> Self {
        let mut o = Self {
            demo: matches!(demo_env, Some("1" | "true" | "yes")),
            ..Self::default()
        };
        let mut args = args.into_iter();
        while let Some(a) = args.next() {
            match a.as_str() {
                "--demo" => o.demo = true,
                "--ephemeral" => o.ephemeral = true,
                "--bench-startup" => o.bench_startup = true,
                "--open-setup" => o.open_setup = true,
                "--version" | "-V" => o.version = true,
                "--help" | "-h" => o.help = true,
                "--screenshots" => match args.next() {
                    Some(dir) => o.screenshots = Some(PathBuf::from(dir)),
                    None => o.unknown.push(a),
                },
                "--color-scheme" => match args.next().as_deref() {
                    Some("light") => o.scheme = Scheme::Light,
                    Some("dark") => o.scheme = Scheme::Dark,
                    Some("system") => o.scheme = Scheme::System,
                    _ => o.unknown.push(a),
                },
                _ => o.unknown.push(a),
            }
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str], env: Option<&str>) -> Options {
        Options::parse(args.iter().map(|s| (*s).to_owned()), env)
    }

    #[test]
    fn version_and_help() {
        assert!(parse(&["--version"], None).version);
        assert!(parse(&["-V"], None).version);
        assert!(parse(&["-h"], None).help);
        assert!(parse(&["--help"], None).help);
        assert!(version_line().starts_with("tailbox 0."));
        assert!(USAGE.contains("--demo"));
        assert!(USAGE.contains("--ephemeral"));
    }

    #[test]
    fn defaults_are_off() {
        assert_eq!(parse(&[], None), Options::default());
        assert!(!parse(&[], Some("0")).demo);
    }

    #[test]
    fn flags() {
        let o = parse(
            &[
                "--demo",
                "--bench-startup",
                "--open-setup",
                "--ephemeral",
                "--screenshots",
                "/tmp/x",
                "--color-scheme",
                "dark",
            ],
            None,
        );
        assert!(o.demo && o.bench_startup && o.open_setup && o.ephemeral);
        assert_eq!(o.screenshots, Some(PathBuf::from("/tmp/x")));
        assert_eq!(o.scheme, Scheme::Dark);
        assert!(o.unknown.is_empty());
    }

    #[test]
    fn environment_enables_demo() {
        for v in ["1", "true", "yes"] {
            assert!(parse(&[], Some(v)).demo);
        }
    }

    #[test]
    fn schemes_and_unknowns() {
        assert_eq!(
            parse(&["--color-scheme", "light"], None).scheme,
            Scheme::Light
        );
        assert_eq!(
            parse(&["--color-scheme", "system"], None).scheme,
            Scheme::System
        );
        let o = parse(&["--color-scheme", "pink", "--wat", "--screenshots"], None);
        assert_eq!(o.unknown, vec!["--color-scheme", "--wat", "--screenshots"]);
    }
}
