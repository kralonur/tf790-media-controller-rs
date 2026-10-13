use std::{
    error::Error,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

use iced_renderer::Renderer;
use iced_runtime::{
    core::{Font, Pixels, mouse},
    user_interface,
};
use media_controller::app::{App, DamageSet, FrameBuffer, draw};

/// Use exactly the panel's compositing path, including artwork-driven backgrounds and colours.
pub fn write_ppm(app: &App, path: impl AsRef<Path>) -> Result<(), Box<dyn Error>> {
    let geometry = app.geometry();
    let mut frame = FrameBuffer::new(geometry);
    let mut renderer = Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0));
    let _ = draw(
        app,
        user_interface::Cache::new(),
        &mut renderer,
        &mut frame,
        &mut |_, _, _, _, _| {},
        mouse::Cursor::Unavailable,
        DamageSet::full(),
    );
    let mut output = BufWriter::new(File::create(path)?);
    write!(output, "P6\n{} {}\n255\n", geometry.width, geometry.height)?;
    // One write per scanline, instead of a write call for each of the 960,000 pixels.
    let mut row = Vec::with_capacity(geometry.width as usize * 3);
    for pixels in frame.pixels().chunks_exact(geometry.width as usize) {
        row.clear();
        for &pixel in pixels {
            row.extend_from_slice(&[(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8]);
        }
        output.write_all(&row)?;
    }
    output.flush()?;
    Ok(())
}
