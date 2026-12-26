use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirmwareScreen {
    Confirm(String),
    Writing,
    Failed,
    Stopped(String),
    Verified,
}

impl App {
    pub fn set_firmware_screen(&mut self, screen: Option<FirmwareScreen>) -> DamageSet {
        self.cancel_interaction();
        self.firmware_screen = screen;
        DamageSet::full()
    }
}

// Input includes any letterbox margins. Anchor the prompt to the logical origin too.
const CANCEL: Rectangle = Rectangle {
    x: 220.0,
    y: 420.0,
    width: 480.0,
    height: 120.0,
};
const INSTALL: Rectangle = Rectangle {
    x: 760.0,
    width: 620.0,
    ..CANCEL
};
const HOLD: Duration = Duration::from_secs(2);

impl FirmwareScreen {
    pub(super) fn view(&self) -> Element<'_, Message, Theme, Renderer> {
        let (title, note) = match self {
            Self::Confirm(_) => (
                "Firmware update from paired PC",
                "Compare this SHA-256 prefix with the one on your PC:",
            ),
            Self::Writing => (
                "Installing firmware",
                "Keep power on until the panel restarts.",
            ),
            Self::Failed => (
                "Firmware update failed",
                "Do not reboot or disconnect power. Recovery is required.",
            ),
            Self::Stopped(note) => ("Update stopped", note.as_str()),
            Self::Verified => (
                "Firmware verified. Restarting…",
                "If this screen stays on for 30 seconds, turn power off and back on.",
            ),
        };
        let mut content = Column::new()
            .align_x(Alignment::Center)
            .spacing(14)
            .push(label(title, TITLE_SIZE).font(title_font()))
            .push(label(note, 32));
        if matches!(self, Self::Stopped(_)) {
            content = content.push(label("Tap to return to the player.", 28));
        }
        let panel = if let Self::Confirm(prefix) = self {
            content = content
                .push(
                    label(prefix, 48)
                        .font(title_font())
                        .color(color(133, 217, 255)),
                )
                .push(label(
                    "Backup saved. This update overwrites the only root filesystem.",
                    30,
                ))
                .push(
                    label(
                        "Power loss during installation can prevent the panel from booting.",
                        30,
                    )
                    .color(color(255, 195, 112)),
                );
            let action = |text, bounds: Rectangle, fill| {
                Container::new(label(text, 32).font(title_font()))
                    .center_x(bounds.width)
                    .center_y(bounds.height)
                    .style(move |_| iced_widget::container::Style::default().background(fill))
            };
            let actions = Row::new()
                .spacing(INSTALL.x - CANCEL.x - CANCEL.width)
                .push(action("Cancel", CANCEL, color(46, 68, 90)))
                .push(action(
                    "Hold to install (2 seconds)",
                    INSTALL,
                    color(164, 66, 27),
                ));
            Container::new(
                Column::new()
                    .push(
                        Container::new(content)
                            .center_x(Screen::CANVAS_WIDTH as f32)
                            .center_y(CANCEL.y),
                    )
                    .push(
                        Row::new()
                            .push(iced_widget::Space::new().width(CANCEL.x))
                            .push(actions),
                    ),
            )
            .width(Length::Fill)
            .height(Length::Fill)
        } else {
            Container::new(content)
                .center_x(Length::Fill)
                .center_y(Length::Fill)
        };
        panel
            .style(|_| iced_widget::container::Style::default().background(color(12, 24, 39)))
            .into()
    }
}

#[derive(Default)]
pub struct FirmwareGesture {
    down: Option<(Rectangle, Instant)>,
}

impl FirmwareGesture {
    /// Only a release can decide. Leaving the original button disarms the entire touch.
    pub fn touch(&mut self, point: Point, pressed: Option<bool>, now: Instant) -> Option<bool> {
        if pressed == Some(true) {
            self.down = [CANCEL, INSTALL]
                .into_iter()
                .find(|bounds| bounds.contains(point))
                .map(|bounds| (bounds, now));
            return None;
        }
        let (bounds, start) = self.down.take()?;
        if !bounds.contains(point) {
            return None;
        }
        if pressed.is_none() {
            self.down = Some((bounds, start));
            None
        } else if bounds == CANCEL {
            Some(false)
        } else {
            (now.saturating_duration_since(start) >= HOLD).then_some(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_requires_a_full_hold_and_a_fresh_release() {
        let mut gesture = FirmwareGesture::default();
        let start = Instant::now();
        let end = start + HOLD;
        let inside = INSTALL.center();
        assert_eq!(gesture.touch(inside, Some(false), end), None);
        assert_eq!(gesture.touch(inside, Some(true), start), None);
        assert_eq!(
            gesture.touch(inside, Some(false), end - Duration::from_millis(1)),
            None
        );
        assert_eq!(gesture.touch(inside, Some(false), end), None);
        assert_eq!(gesture.touch(inside, Some(true), start), None);
        assert_eq!(gesture.touch(inside, None, end), None);
        assert_eq!(gesture.touch(inside, Some(false), end), Some(true));
        assert_eq!(gesture.touch(inside, Some(false), end), None);
    }

    #[test]
    fn dragging_cannot_arm_or_switch_buttons() {
        let mut gesture = FirmwareGesture::default();
        let start = Instant::now();
        let install = INSTALL.center();
        let cancel = CANCEL.center();
        for down in [Point::ORIGIN, cancel, install] {
            gesture.touch(down, Some(true), start);
            assert_eq!(gesture.touch(Point::ORIGIN, None, start), None);
            assert_eq!(gesture.touch(install, Some(false), start + HOLD), None);
        }
        gesture.touch(install, Some(true), start);
        assert_eq!(gesture.touch(cancel, Some(false), start + HOLD), None);
        assert_eq!(gesture.touch(cancel, Some(true), start), None);
        assert_eq!(gesture.touch(cancel, Some(false), start), Some(false));
    }
}
