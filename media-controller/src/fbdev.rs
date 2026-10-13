use std::{
    fs::{File, OpenOptions},
    io,
    os::fd::AsRawFd,
    ptr::NonNull,
};

use iced_renderer::Renderer;
use iced_runtime::{
    core::{Font, Pixels, mouse},
    user_interface,
};
use media_controller::app::{
    self, App, DamageSet, FrameBuffer, MIN_BRIGHTNESS_PERCENT, PanelGeometry,
};

use crate::layer::DisplayLayer;

// The TF790 panel's geometry, used only when FBIOGET_VSCREENINFO is unavailable.
const DEFAULT_WIDTH: u32 = 1600;
const DEFAULT_HEIGHT: u32 = 600;
// The TF790 exposes its panel through the primary Linux framebuffer node.
const FRAMEBUFFER_DEVICE: &str = "/dev/fb0";
// The TF790 framebuffer exposes two 32-bit panel buffers in its shared-memory window.
const FRAMEBUFFER_BUFFER_COUNT: usize = 2;
// 16x16 tiles keep both sides of the transpose cache-local; native copy benchmarks favour
// this size over the original full-height stride and 8/32/64-pixel alternatives.
const BLIT_TILE_SIZE: usize = 16;
// FBIOGET_VSCREENINFO from the Linux framebuffer UAPI.
const FBIOGET_VSCREENINFO: libc::Ioctl = 0x4600;
// LCD brightness ioctl command IDs from the Allwinner display-engine UAPI.
const DISP_LCD_SET_BRIGHTNESS: libc::Ioctl = 0x102;
const DISP_LCD_GET_BRIGHTNESS: libc::Ioctl = 0x103;
// The vendor brightness ioctl uses raw 0..=255; zero requests backlight-off (device effect unverified).
const SCREEN_OFF_BRIGHTNESS_RAW: u32 = 0;

#[repr(C)]
struct FbVarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    _remaining_fields: [u8; 132],
}

pub struct Panel {
    _display_layer: DisplayLayer,
    _device: File,
    pixels: NonNull<u32>,
    bytes: usize,
    width: u32,
    height: u32,
    brightness: Option<DisplayBrightness>,
}

impl Panel {
    pub fn open() -> io::Result<Self> {
        let device = OpenOptions::new()
            .read(true)
            .write(true)
            .open(FRAMEBUFFER_DEVICE)
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("open framebuffer {FRAMEBUFFER_DEVICE}: {error}"),
                )
            })?;
        let (width, height) = query_screen_resolution(&device)?;
        let bytes = usize::try_from(width)
            .ok()
            .and_then(|width| width.checked_mul(usize::try_from(height).ok()?))
            .and_then(|pixels| pixels.checked_mul(std::mem::size_of::<u32>()))
            .and_then(|buffer| buffer.checked_mul(FRAMEBUFFER_BUFFER_COUNT))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid panel geometry"))?;
        let display_layer = DisplayLayer::activate()?;

        // SAFETY: `device` is an open framebuffer node and `bytes` covers the two 32-bit
        // TF790 panel buffers. The mapping is kept alive with `device` and unmapped in Drop.
        let mapping = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                device.as_raw_fd(),
                0,
            )
        };
        if mapping == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let Some(pixels) = NonNull::new(mapping.cast::<u32>()) else {
            // SAFETY: `mapping` is the mapping returned above, and no `Panel` owns it yet.
            unsafe { libc::munmap(mapping, bytes) };
            return Err(io::Error::other("mmap returned a null framebuffer pointer"));
        };

        Ok(Self {
            _display_layer: display_layer,
            _device: device,
            pixels,
            bytes,
            width,
            height,
            brightness: DisplayBrightness::open().ok(),
        })
    }

    pub fn geometry(&self) -> PanelGeometry {
        PanelGeometry::new(self.width, self.height)
    }

    pub fn brightness_percent(&self) -> Option<u32> {
        self.brightness
            .as_ref()
            .map(|brightness| brightness_percent_from_raw(brightness.original_raw))
    }

    pub fn set_brightness_percent(&mut self, percent: u32) -> io::Result<()> {
        if let Some(brightness) = &mut self.brightness {
            brightness.set_percent(percent.clamp(MIN_BRIGHTNESS_PERCENT, 100))?;
        }
        Ok(())
    }

    pub fn screen_is_off(&self) -> bool {
        self.brightness
            .as_ref()
            .is_some_and(DisplayBrightness::screen_is_off)
    }

    pub fn toggle_screen_power(&mut self) -> io::Result<()> {
        self.brightness
            .as_mut()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "LCD brightness control is unavailable",
                )
            })?
            .toggle_screen_power()
    }

    // Copy one screen-coordinate rectangle from the offscreen UI buffer into fb0.
    pub fn blit_screen_region(
        &mut self,
        pixels: &[u32],
        x0: usize,
        y0: usize,
        x1: usize,
        y1: usize,
    ) {
        let width = self.width as usize;
        let height = self.height as usize;
        let x0 = x0.min(width);
        let y0 = y0.min(height);
        let x1 = x1.min(width);
        let y1 = y1.min(height);
        // SAFETY: the mmap owns two width*height u32 buffers; this exclusive borrow covers
        // only the first. The panel cannot be accessed elsewhere during this method call.
        let destination =
            unsafe { std::slice::from_raw_parts_mut(self.pixels.as_ptr(), width * height) };
        transpose_region(pixels, destination, width, height, (x0, y0, x1, y1));
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        // SAFETY: this is the pointer and exact length returned by mmap in `open`.
        unsafe { libc::munmap(self.pixels.as_ptr().cast(), self.bytes) };
    }
}

pub fn write(app: &App) -> io::Result<()> {
    let mut panel = Panel::open()?;
    let geometry = app.geometry();
    if geometry != panel.geometry() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "fixture geometry does not match the framebuffer",
        ));
    }
    let mut renderer = Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0));
    let mut frame = FrameBuffer::new(geometry);
    let _ = app::draw(
        app,
        user_interface::Cache::new(),
        &mut renderer,
        &mut frame,
        &mut |pixels, x0, y0, x1, y1| panel.blit_screen_region(pixels, x0, y0, x1, y1),
        mouse::Cursor::Unavailable,
        DamageSet::full(),
    );
    Ok(())
}

struct DisplayBrightness {
    device: File,
    original_raw: u32,
    wake_raw: u32,
    screen_is_off: bool,
}

impl DisplayBrightness {
    fn open() -> io::Result<Self> {
        let device = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/disp")?;
        let original_raw = get_brightness_raw(&device)?;
        // If started with brightness zero, use the UI's existing 5% minimum as the wake fallback.
        let wake_raw = original_raw.max(brightness_raw_from_percent(MIN_BRIGHTNESS_PERCENT));
        Ok(Self {
            device,
            original_raw,
            wake_raw,
            screen_is_off: original_raw == SCREEN_OFF_BRIGHTNESS_RAW,
        })
    }

    fn set_percent(&mut self, percent: u32) -> io::Result<()> {
        let raw = brightness_raw_from_percent(percent);
        if !self.screen_is_off {
            set_brightness_raw(&self.device, raw)?;
        }
        self.wake_raw = raw;
        Ok(())
    }

    fn toggle_screen_power(&mut self) -> io::Result<()> {
        if self.screen_is_off {
            set_brightness_raw(&self.device, self.wake_raw)?;
            self.screen_is_off = false;
        } else {
            let current_raw = get_brightness_raw(&self.device)?;
            if current_raw != SCREEN_OFF_BRIGHTNESS_RAW {
                self.wake_raw = current_raw;
            }
            set_brightness_raw(&self.device, SCREEN_OFF_BRIGHTNESS_RAW)?;
            self.screen_is_off = true;
        }
        Ok(())
    }

    fn screen_is_off(&self) -> bool {
        self.screen_is_off
    }
}

impl Drop for DisplayBrightness {
    fn drop(&mut self) {
        let _ = set_brightness_raw(&self.device, self.original_raw);
    }
}

fn get_brightness_raw(device: &File) -> io::Result<u32> {
    let mut args = [0 as libc::c_ulong; 4];
    // SAFETY: the display ioctl accepts a four-word argument array, matching the device UAPI.
    let result = unsafe {
        libc::ioctl(
            device.as_raw_fd(),
            DISP_LCD_GET_BRIGHTNESS,
            args.as_mut_ptr(),
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    u32::try_from(result)
        .ok()
        .filter(|value| *value <= 255)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid LCD brightness"))
}

fn set_brightness_raw(device: &File, raw: u32) -> io::Result<()> {
    if raw > 255 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "LCD brightness must be between 0 and 255",
        ));
    }
    let mut args = [0 as libc::c_ulong; 4];
    args[1] = libc::c_ulong::from(raw);
    // SAFETY: the display ioctl reads the four-word argument array per the device UAPI.
    let result = unsafe {
        libc::ioctl(
            device.as_raw_fd(),
            DISP_LCD_SET_BRIGHTNESS,
            args.as_mut_ptr(),
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn brightness_raw_from_percent(percent: u32) -> u32 {
    (percent.min(100) * 255 + 50) / 100
}

fn brightness_percent_from_raw(raw: u32) -> u32 {
    ((raw.min(255) * 100 + 127) / 255).clamp(MIN_BRIGHTNESS_PERCENT, 100)
}

fn query_screen_resolution(device: &File) -> io::Result<(u32, u32)> {
    let mut screen = std::mem::MaybeUninit::<FbVarScreeninfo>::zeroed();
    // SAFETY: `FbVarScreeninfo` has the Linux UAPI layout through the fields we read and
    // padding for the remaining fields; ioctl initializes the complete struct on success.
    let result =
        unsafe { libc::ioctl(device.as_raw_fd(), FBIOGET_VSCREENINFO, screen.as_mut_ptr()) };
    if result == 0 {
        // SAFETY: the successful ioctl wrote a complete `FbVarScreeninfo` above.
        let screen = unsafe { screen.assume_init() };
        if screen.xres == 0 || screen.yres == 0 || screen.bits_per_pixel != 32 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "framebuffer requires nonzero dimensions and 32-bit pixels",
            ));
        }
        return Ok((screen.xres, screen.yres));
    }

    Ok((DEFAULT_WIDTH, DEFAULT_HEIGHT))
}

fn transpose_region(
    source: &[u32],
    destination: &mut [u32],
    width: usize,
    height: usize,
    (x0, y0, x1, y1): (usize, usize, usize, usize),
) {
    // The display scans the image transposed and vertically flipped. Tile both reads and
    // writes instead of touching a new destination cache line for each source pixel.
    for tile_y in (y0..y1).step_by(BLIT_TILE_SIZE) {
        for tile_x in (x0..x1).step_by(BLIT_TILE_SIZE) {
            for x in tile_x..(tile_x + BLIT_TILE_SIZE).min(x1) {
                for y in tile_y..(tile_y + BLIT_TILE_SIZE).min(y1) {
                    destination[x * height + height - 1 - y] = source[y * width + x];
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Wrong transpose bounds corrupt scanout. Test odd dimensions and partial edge tiles
    // against the original scalar mapping without needing access to fb0.
    #[test]
    fn tiled_blit_matches_scanout_mapping() {
        let (width, height) = (53, 37);
        let source: Vec<u32> = (0..width * height).map(|index| index as u32).collect();
        for (x0, y0, x1, y1) in [
            (0, 0, width, height),
            (3, 7, 52, 36),
            (52, 36, 53, 37),
            (9, 9, 9, 9),
        ] {
            let mut reference = vec![u32::MAX; width * height];
            let mut actual = reference.clone();
            for y in y0..y1 {
                for x in x0..x1 {
                    reference[x * height + height - 1 - y] = source[y * width + x];
                }
            }
            transpose_region(&source, &mut actual, width, height, (x0, y0, x1, y1));
            assert_eq!(actual, reference);
        }
    }
}
