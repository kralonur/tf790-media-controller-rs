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

// Match the TF790 panel's native aspect ratio in local UI previews.
pub(super) const SCREEN_WIDTH: u32 = 1600;
pub(super) const SCREEN_HEIGHT: u32 = 600;

pub fn write_ppm(app: &App, path: impl AsRef<Path>) -> Result<(), Box<dyn Error>> {
    let size = Size::new(SCREEN_WIDTH, SCREEN_HEIGHT);
    let rgba = render_rgba(app, size, 1.0, Color::TRANSPARENT);
    let mut output = BufWriter::new(File::create(path)?);
    write!(output, "P6\n{SCREEN_WIDTH} {SCREEN_HEIGHT}\n255\n")?;
    for pixel in rgba.as_chunks::<4>().0 {
        output.write_all(&pixel[..3])?;
    }
    output.flush()?;
    Ok(())
}

pub fn render_rgba(app: &App, output_size: Size<u32>, scale: f32, background: Color) -> Vec<u8> {
    let screen = Size::new(
        output_size.width as f32 / scale,
        output_size.height as f32 / scale,
    );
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

    renderer.screenshot(output_size, scale, background)
}
