//! Tailbox entry point: parses options and hands over to the GTK glue.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::time::Instant;
use tailbox::options::Options;

/// Log to stderr: `TAILBOX_LOG` (then `RUST_LOG`) sets the filter, default `warn`.
fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("TAILBOX_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new("warn"));
    // A second subscriber (never the case here) is not an error worth reporting.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

fn main() -> gtk4::glib::ExitCode {
    let started = Instant::now();
    init_logging();
    let demo_env = std::env::var("TAILBOX_DEMO").ok();
    let options = Options::parse(std::env::args().skip(1), demo_env.as_deref());
    if options.version {
        println!("{}", tailbox::options::version_line());
        return gtk4::glib::ExitCode::SUCCESS;
    }
    if options.help {
        print!("{}", tailbox::options::USAGE);
        return gtk4::glib::ExitCode::SUCCESS;
    }
    for arg in &options.unknown {
        eprintln!("tailbox: ignoring unknown argument `{arg}`");
    }
    tailbox::ui::widgets::run(&options, started)
}
