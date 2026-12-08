//! Tailbox entry point: parses options and hands over to the GTK glue.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::time::Instant;
use tailbox::options::Options;

fn main() -> gtk4::glib::ExitCode {
    let started = Instant::now();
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
