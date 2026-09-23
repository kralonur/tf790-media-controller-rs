use std::{
    error::Error,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

use iced_renderer::Renderer;
use iced_runtime::{
    core::{
        Color, Font, Pixels, Size, mouse,
        renderer::{self, Headless},
    },
    user_interface::{self, UserInterface},
};
use iced_widget::Theme;

use iced_fbdev_experiment::app::App;

// Use a standard 16:9 desktop canvas while prototyping the layout.
const SCREEN_WIDTH: u32 = 1280;
const SCREEN_HEIGHT: u32 = 720;

pub fn write_ppm(app: &App, path: impl AsRef<Path>) -> Result<(), Box<dyn Error>> {
    let screen = Size::new(SCREEN_WIDTH as f32, SCREEN_HEIGHT as f32);
    let mut renderer = Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0));
    let mut ui = UserInterface::build(
        app.view(),
        screen,
        user_interface::Cache::new(),
        &mut renderer,
    );
    ui.draw(
        &mut renderer,
        &Theme::Dark,
        &renderer::Style::default(),
        mouse::Cursor::Unavailable,
    );

    let rgba = renderer.screenshot(
        Size::new(SCREEN_WIDTH, SCREEN_HEIGHT),
        1.0,
        Color::TRANSPARENT,
    );
    let mut output = BufWriter::new(File::create(path)?);
    write!(output, "P6\n{SCREEN_WIDTH} {SCREEN_HEIGHT}\n255\n")?;
    for pixel in rgba.as_chunks::<4>().0 {
        output.write_all(&pixel[..3])?;
    }
    output.flush()?;
    Ok(())
}
