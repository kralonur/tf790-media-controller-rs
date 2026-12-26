use super::*;
use iced_runtime::core::text::Renderer as _;

// Five finger-sized rows fit over the cover. Cache only the visible names while the menu is open.
const PAGE_SIZE: usize = 5;

pub(super) fn header_action(state: &State) -> Option<(String, Message)> {
    if let Some(id) = next_player(state) {
        let name = player_label(id, &state.players, 400.0);
        return Some((format!("Switch to {name}"), Message::SelectNextPlayer));
    }
    if state.players.len() <= 2 {
        return None;
    }
    let current = &state.player.as_ref()?.id;
    let index = state.players.iter().position(|id| id == current)?;
    Some((
        format!("Change player ({})", state.players.len()),
        Message::PlayerPage(Some(index / PAGE_SIZE)),
    ))
}

pub(super) struct PlayerPicker {
    page: usize,
    rows: Vec<(String, String)>,
}

impl PlayerPicker {
    pub(super) fn new(state: &State, page: usize) -> Option<Self> {
        if state.players.len() <= 2 {
            return None;
        }
        let rows = state
            .players
            .chunks(PAGE_SIZE)
            .nth(page)?
            .iter()
            .map(|id| (id.clone(), player_label(id, &state.players, 230.0)))
            .collect();
        Some(Self { page, rows })
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.rows.iter().any(|(choice, _)| choice == id)
    }

    pub(super) fn view(
        &self,
        state: &State,
        accent: Accent,
    ) -> Element<'static, Message, Theme, Renderer> {
        let pages = state.players.len().div_ceil(PAGE_SIZE);
        let mut list = Column::new().spacing(6).height(Length::Fill);
        for (id, name) in &self.rows {
            let selected = state.player.as_ref().is_some_and(|p| p.id == *id);
            let mut row = Row::new()
                .align_y(Alignment::Center)
                .push(label(name, PLAYER_NAME_SIZE).width(Length::Fill));
            if selected {
                row = row.push(
                    label(Renderer::CHECKMARK_ICON.to_string(), 22).font(Renderer::ICON_FONT),
                );
            }
            list = list.push(
                Button::new(Container::new(row).center_y(Length::Fill))
                    .width(Length::Fill)
                    .height(if pages == 1 {
                        Length::Fill
                    } else {
                        Length::Fixed(52.0)
                    })
                    .padding([0, 18])
                    .style(move |_, status| {
                        use iced_widget::button;
                        let background = if status == button::Status::Pressed {
                            color(56, 75, 98)
                        } else if selected {
                            accent.color_at(0.36)
                        } else {
                            color(29, 47, 71)
                        };
                        button::Style {
                            background: Some(background.into()),
                            border: iced_runtime::core::border::rounded(14),
                            ..Default::default()
                        }
                    })
                    .on_press(Message::SelectPlayer(id.clone())),
            );
        }
        if pages > 1 {
            let nav = |name, page: Option<usize>| {
                control(
                    name,
                    18,
                    116.0,
                    48.0,
                    false,
                    false,
                    None,
                    accent,
                    page.map(|page| Message::PlayerPage(Some(page))),
                )
            };
            list = list.push(Container::new("").height(Length::Fill)).push(
                Row::new()
                    .align_y(Alignment::Center)
                    .push(nav("Previous", self.page.checked_sub(1)))
                    .push(
                        Container::new(secondary(format!("{} / {pages}", self.page + 1), 18))
                            .center_x(Length::Fill),
                    )
                    .push(nav(
                        "Next",
                        (self.page + 1 < pages).then_some(self.page + 1),
                    )),
            );
        }
        card(list)
            .padding(14)
            .width(Length::Fill)
            .height(Length::Fill)
            .id("tf790.players")
            .into()
    }
}
