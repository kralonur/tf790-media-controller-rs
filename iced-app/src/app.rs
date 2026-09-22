use iced_renderer::Renderer;
use iced_runtime::core::{Alignment, Color, Element, Font, Length};
use iced_widget::{Column, Container, Text, Theme};
use media_model::MediaState;

#[derive(Default)]
pub struct App {
    state: MediaState,
}

impl App {
    pub fn view(&self) -> Element<'_, (), Theme, Renderer> {
        let (status, title, artist) = match self.state.current_track.as_ref() {
            Some(track) => ("NOW PLAYING", track.title.as_str(), track.artist.as_str()),
            None => (
                "WAITING FOR MEDIA",
                "Nothing playing",
                "Open a player on your PC",
            ),
        };

        let content = Column::new()
            .spacing(16)
            .align_x(Alignment::Center)
            .push(
                Text::new("TF / MEDIA")
                    .font(Font::with_name("Fira Sans"))
                    .size(28)
                    .color(Color::from_rgb8(164, 230, 199)),
            )
            .push(
                Text::new(status)
                    .font(Font::with_name("Fira Sans"))
                    .size(22)
                    .color(Color::from_rgb8(164, 230, 199)),
            )
            .push(
                Text::new(title)
                    .font(Font::with_name("Fira Sans"))
                    .size(54)
                    .color(Color::WHITE),
            )
            .push(
                Text::new(artist)
                    .font(Font::with_name("Fira Sans"))
                    .size(30)
                    .color(Color::from_rgb8(158, 173, 185)),
            );

        Container::new(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(|_| {
                iced_widget::container::Style::default().background(Color::from_rgb8(12, 20, 29))
            })
            .into()
    }
}
