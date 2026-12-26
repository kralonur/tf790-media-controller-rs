use std::{
    io::{self, ErrorKind},
    path::PathBuf,
    thread,
    time::Duration,
};

use evdev::{AbsoluteAxisCode, Device, EventType, KeyCode, SynchronizationCode};
use tokio::sync::mpsc::{self, Receiver, Sender};
use tracing::warn;

use crate::InputUpdate;

// One queued input event bounds stale touch input while the render loop catches up.
const INPUT_EVENT_QUEUE_CAPACITY: usize = 1;
// The TF790 exposes touch on event0 and its AXP2101 power key on event1.
const DEFAULT_INPUT_PATH: &str = "/dev/input/event0";
const DEFAULT_POWER_BUTTON_PATH: &str = "/dev/input/event1";
// How often to look for a device that stopped working; there is no other way to get touch back.
const REOPEN_INTERVAL: Duration = Duration::from_secs(2);
const POWER_BUTTON_INPUT_ENV: &str = "TF790_POWER_INPUT";

#[derive(Clone, Copy)]
struct AxisRange {
    minimum: i32,
    maximum: i32,
}

struct TouchReader {
    device: Device,
    x_range: AxisRange,
    y_range: AxisRange,
    width: u32,
    height: u32,
    raw_x: i32,
    raw_y: i32,
}

impl TouchReader {
    fn open(width: u32, height: u32) -> io::Result<Self> {
        if width == 0 || height == 0 {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "touch input requires nonzero screen dimensions",
            ));
        }

        let path = std::env::var_os("TF790_INPUT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_INPUT_PATH));
        let device = Device::open(&path).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("open touch input {}: {error}", path.display()),
            )
        })?;
        let (x_range, raw_x) = axis_range(&device, AbsoluteAxisCode::ABS_X, "X")?;
        let (y_range, raw_y) = axis_range(&device, AbsoluteAxisCode::ABS_Y, "Y")?;
        device.set_nonblocking(false)?;

        Ok(Self {
            device,
            x_range,
            y_range,
            width,
            height,
            raw_x,
            raw_y,
        })
    }

    fn read_events(&mut self, sender: &Sender<InputUpdate>) -> io::Result<()> {
        let Self {
            device,
            x_range,
            y_range,
            width,
            height,
            raw_x,
            raw_y,
        } = self;
        let mut pressed = false;
        let mut next_pressed = None;
        let mut position_changed = false;

        loop {
            // Preserve press/release edges per SYN_REPORT, even when a whole tap arrives in
            // one read. Redundant motion may be dropped; button transitions must never be.
            for event in device.fetch_events()? {
                match event.event_type() {
                    EventType::ABSOLUTE if event.code() == AbsoluteAxisCode::ABS_X.0 => {
                        *raw_x = event.value();
                        position_changed = true;
                    }
                    EventType::ABSOLUTE if event.code() == AbsoluteAxisCode::ABS_Y.0 => {
                        *raw_y = event.value();
                        position_changed = true;
                    }
                    EventType::KEY if event.code() == KeyCode::BTN_TOUCH.0 => {
                        next_pressed = Some(event.value() != 0);
                    }
                    EventType::SYNCHRONIZATION
                        if event.code() == SynchronizationCode::SYN_REPORT.0 =>
                    {
                        let state_changed = next_pressed.is_some_and(|value| value != pressed);
                        if state_changed || (pressed && position_changed) {
                            let input = InputUpdate::TouchFrame {
                                x: map_axis(*raw_x, *x_range, *width),
                                y: map_axis(*raw_y, *y_range, *height),
                                pressed: next_pressed.filter(|value| *value != pressed),
                            };
                            if state_changed {
                                if sender.blocking_send(input).is_err() {
                                    return Ok(());
                                }
                            } else if matches!(
                                sender.try_send(input),
                                Err(mpsc::error::TrySendError::Closed(_))
                            ) {
                                return Ok(());
                            }
                        }
                        if let Some(value) = next_pressed.take() {
                            pressed = value;
                        }
                        position_changed = false;
                    }
                    _ => {}
                }
            }
        }
    }
}

struct PowerButtonReader {
    device: Device,
}

impl PowerButtonReader {
    fn open() -> io::Result<Self> {
        let path = std::env::var_os(POWER_BUTTON_INPUT_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_POWER_BUTTON_PATH));
        let mut device = Device::open(&path).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("open power-button input {}: {error}", path.display()),
            )
        })?;
        let has_power_key = device
            .supported_keys()
            .is_some_and(|keys| keys.contains(KeyCode::KEY_POWER));
        if !has_power_key {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "power-button input {} does not emit KEY_POWER",
                    path.display()
                ),
            ));
        }
        device.set_nonblocking(false)?;
        // Own the key while the UI runs so vendor userspace cannot toggle the screen twice.
        device.grab()?;

        Ok(Self { device })
    }

    fn read_events(&mut self, sender: &Sender<InputUpdate>) -> io::Result<()> {
        loop {
            for event in self.device.fetch_events()? {
                // EV_KEY value 1 is a press; ignore release and autorepeat events.
                if event.event_type() == EventType::KEY
                    && event.code() == KeyCode::KEY_POWER.0
                    && event.value() == 1
                    && sender
                        .blocking_send(InputUpdate::ScreenPowerPressed)
                        .is_err()
                {
                    return Ok(());
                }
            }
        }
    }
}

// Pass a device's events on until the panel stops listening, reopening the device when it fails.
fn forward<R>(
    mut reader: Option<R>,
    open: impl Fn() -> io::Result<R>,
    read_events: impl Fn(&mut R, &Sender<InputUpdate>) -> io::Result<()>,
    sender: &Sender<InputUpdate>,
) {
    loop {
        if let Some(mut device) = reader {
            let Err(error) = read_events(&mut device, sender) else {
                return;
            };
            // Release any exclusive grab before attempting to open the same device again.
            drop(device);
            if sender
                .blocking_send(InputUpdate::Error(error.to_string()))
                .is_err()
            {
                return;
            }
        }
        thread::sleep(REOPEN_INTERVAL);
        if sender.is_closed() {
            return;
        }
        reader = open().ok();
    }
}

pub fn start(width: u32, height: u32) -> io::Result<Receiver<InputUpdate>> {
    let touch_reader = TouchReader::open(width, height)?;
    let power_button_reader = match PowerButtonReader::open() {
        Ok(reader) => Some(reader),
        Err(error) => {
            warn!(%error, "power key unavailable; touchscreen control remains active");
            None
        }
    };
    let (sender, receiver) = mpsc::channel(INPUT_EVENT_QUEUE_CAPACITY);

    let touch_sender = sender.clone();
    drop(
        thread::Builder::new()
            .name("tf790-touch".to_owned())
            .spawn(move || {
                forward(
                    Some(touch_reader),
                    || TouchReader::open(width, height),
                    TouchReader::read_events,
                    &touch_sender,
                );
            })?,
    );

    drop(
        thread::Builder::new()
            .name("tf790-power-button".to_owned())
            .spawn(move || {
                forward(
                    power_button_reader,
                    PowerButtonReader::open,
                    PowerButtonReader::read_events,
                    &sender,
                );
            })?,
    );

    Ok(receiver)
}

fn axis_range(device: &Device, axis: AbsoluteAxisCode, name: &str) -> io::Result<(AxisRange, i32)> {
    let info = device
        .get_absinfo()?
        .find_map(|(code, info)| (code == axis).then_some(info))
        .ok_or_else(|| {
            io::Error::new(
                ErrorKind::InvalidInput,
                format!("touch device has no {name} axis"),
            )
        })?;
    if info.maximum() <= info.minimum() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("touch device has an invalid {name} axis range"),
        ));
    }

    Ok((
        AxisRange {
            minimum: info.minimum(),
            maximum: info.maximum(),
        },
        info.value(),
    ))
}

fn map_axis(value: i32, range: AxisRange, extent: u32) -> u32 {
    let span = (i64::from(range.maximum) - i64::from(range.minimum)) as u64;
    let offset =
        (i64::from(value.clamp(range.minimum, range.maximum)) - i64::from(range.minimum)) as u64;
    let pixel = offset * u64::from(extent - 1) / span;
    pixel as u32
}
