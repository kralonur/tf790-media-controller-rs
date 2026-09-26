use std::{
    fs::{File, OpenOptions},
    io,
    os::fd::AsRawFd,
    ptr::NonNull,
};

use iced_fbdev_experiment::app::MIN_BRIGHTNESS_PERCENT;
use iced_renderer::Renderer;
use iced_runtime::{
    core::{
        Color, Font, Pixels, Size, clipboard, event, mouse,
        renderer::{self, Headless},
    },
    user_interface::{self, UserInterface},
};
use iced_widget::Theme;

use crate::{App, Message, layer::DisplayLayer};

// The TF790 panel's geometry, used only when FBIOGET_VSCREENINFO is unavailable.
const DEFAULT_WIDTH: u32 = 1600;
const DEFAULT_HEIGHT: u32 = 600;
// The TF790 exposes its panel through the primary Linux framebuffer node.
const FRAMEBUFFER_DEVICE: &str = "/dev/fb0";
// The TF790 framebuffer exposes two 32-bit panel buffers in its shared-memory window.
const FRAMEBUFFER_BUFFER_COUNT: usize = 2;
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
    renderer: Renderer,
    cache: user_interface::Cache,
    brightness: Option<DisplayBrightness>,
}

impl Panel {
    pub fn open() -> io::Result<Self> {
        let device = OpenOptions::new()
            .read(true)
            .write(true)
            .open(FRAMEBUFFER_DEVICE)?;
        let (width, height) = query_screen_resolution(&device);
        if width != DEFAULT_WIDTH || height != DEFAULT_HEIGHT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "expected TF790 framebuffer {DEFAULT_WIDTH}x{DEFAULT_HEIGHT}, found {width}x{height}"
                ),
            ));
        }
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
            renderer: Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0)),
            cache: user_interface::Cache::new(),
            brightness: DisplayBrightness::open().ok(),
        })
    }

    pub fn size(&self) -> Size<u32> {
        Size::new(self.width, self.height)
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

    fn layout_size(&self) -> Size<f32> {
        Size::new(self.width as f32, self.height as f32)
    }

    pub fn update(
        &mut self,
        app: &App,
        events: &[event::Event],
        cursor: mouse::Cursor,
    ) -> Vec<Message> {
        let cache = std::mem::replace(&mut self.cache, user_interface::Cache::new());
        let mut ui =
            UserInterface::build(app.view(), self.layout_size(), cache, &mut self.renderer);
        let mut clipboard = clipboard::Null;
        let mut messages = Vec::new();
        let _ = ui.update(
            events,
            cursor,
            &mut self.renderer,
            &mut clipboard,
            &mut messages,
        );
        self.cache = ui.into_cache();
        messages
    }

    fn blit_rgba(&mut self, rgba: &[u8]) -> io::Result<()> {
        let width = usize::try_from(self.width).map_err(|_| invalid_frame())?;
        let height = usize::try_from(self.height).map_err(|_| invalid_frame())?;
        let expected_bytes = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(invalid_frame)?;
        if rgba.len() != expected_bytes {
            return Err(invalid_frame());
        }

        for y in 0..height {
            for x in 0..width {
                let source = (y * width + x) * 4;
                // TF790's framebuffer uses 0xAARRGGBB words.
                let pixel = (u32::from(rgba[source + 3]) << 24)
                    | (u32::from(rgba[source]) << 16)
                    | (u32::from(rgba[source + 1]) << 8)
                    | u32::from(rgba[source + 2]);
                // The display engine scans the buffer transposed and vertically flipped.
                let destination = x * height + (height - 1 - y);
                // SAFETY: bounds above ensure `destination < width * height`, which is the
                // first of the two mapped panel buffers; the map is u32-aligned by mmap.
                unsafe { self.pixels.as_ptr().add(destination).write(pixel) };
            }
        }
        Ok(())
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
    panel.render(app, mouse::Cursor::Unavailable)
}

impl Panel {
    pub fn render(&mut self, app: &App, cursor: mouse::Cursor) -> io::Result<()> {
        let cache = std::mem::replace(&mut self.cache, user_interface::Cache::new());
        let mut ui =
            UserInterface::build(app.view(), self.layout_size(), cache, &mut self.renderer);
        ui.draw(
            &mut self.renderer,
            &Theme::Dark,
            &renderer::Style::default(),
            cursor,
        );
        self.cache = ui.into_cache();
        let rgba = self.renderer.screenshot(self.size(), 1.0, Color::BLACK);
        self.blit_rgba(&rgba)
    }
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

fn query_screen_resolution(device: &File) -> (u32, u32) {
    let mut screen = std::mem::MaybeUninit::<FbVarScreeninfo>::zeroed();
    // SAFETY: `FbVarScreeninfo` has the Linux UAPI layout through the fields we read and
    // padding for the remaining fields; ioctl initializes the complete struct on success.
    let result =
        unsafe { libc::ioctl(device.as_raw_fd(), FBIOGET_VSCREENINFO, screen.as_mut_ptr()) };
    if result == 0 {
        // SAFETY: the successful ioctl wrote a complete `FbVarScreeninfo` above.
        let screen = unsafe { screen.assume_init() };
        if screen.xres > 0 && screen.yres > 0 {
            return (screen.xres, screen.yres);
        }
    }

    (DEFAULT_WIDTH, DEFAULT_HEIGHT)
}

fn invalid_frame() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "framebuffer image does not match the panel geometry",
    )
}
