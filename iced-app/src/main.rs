mod app;
mod preview;

use std::error::Error;

const USAGE: &str = "usage: iced-fbdev-experiment --preview <output.ppm>";

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--preview")) {
        return Err(USAGE.into());
    }

    let Some(output) = args.next() else {
        return Err(USAGE.into());
    };
    if args.next().is_some() {
        return Err(USAGE.into());
    }

    preview::write_ppm(&app::App::default(), output)
}
