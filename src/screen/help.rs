use data::environment::WIKI_WEBSITE;
use data::{Config, config};
use iced::widget::{button, column, container, space, text};
use iced::{Length, Widget, alignment};

use crate::widget::{self, Renderer};
use crate::{Theme, font, icon, open_url, theme};

#[derive(Debug, Clone)]
pub enum Message {
    RefreshConfiguration,
    OpenConfigurationDirectory,
    OpenWikiWebsite,
}

#[derive(Debug, Clone)]
pub enum Event {
    RefreshConfiguration,
}

#[derive(Debug, Clone)]
pub struct Help {
    error: config::Error,
}

impl Help {
    pub fn new(error: config::Error) -> Self {
        Help { error }
    }

    pub fn update(&mut self, message: Message) -> Option<Event> {
        match message {
            Message::RefreshConfiguration => Some(Event::RefreshConfiguration),
            Message::OpenConfigurationDirectory => {
                let _ = open_url::open(Config::config_dir());

                None
            }
            Message::OpenWikiWebsite => {
                let _ = open_url::open(WIKI_WEBSITE);

                None
            }
        }
    }

    pub fn view<'a>(
        &self,
        font_config: &config::Font,
        theme: &Theme,
    ) -> impl Widget<Message, Theme, Renderer> + 'a {
        let config_button = button(
            container(text("Open Config Directory"))
                .align_x(alignment::Horizontal::Center)
                .width(Length::Fill),
        )
        .padding(5)
        .width(Length::Fill)
        .style(|theme, status| theme::button::secondary(theme, status, false))
        .on_press(Message::OpenConfigurationDirectory);

        let wiki_button = button(
            container(text("Open Wiki Website"))
                .align_x(alignment::Horizontal::Center)
                .width(Length::Fill),
        )
        .padding(5)
        .width(Length::Fill)
        .style(|theme, status| theme::button::secondary(theme, status, false))
        .on_press(Message::OpenWikiWebsite);

        let refresh_button = button(
            container(text("Refresh Halloy"))
                .align_x(alignment::Horizontal::Center)
                .width(Length::Fill),
        )
        .padding(5)
        .width(Length::Fill)
        .style(|theme, status| theme::button::secondary(theme, status, false))
        .on_press(Message::RefreshConfiguration);

        let content = column![
            icon::error().style(theme::text::error).size(35),
            space::vertical().height(10),
            text("Error reading configuration file"),
            space::vertical().height(10),
            text(self.error.to_string())
                .style(theme::text::error)
                .font_maybe(
                    theme::font_style::error(theme).map(font::get_code),
                ),
            space::vertical().height(10),
            column![config_button, wiki_button, refresh_button,]
                .width(widget::modal::button_width(font_config))
                .spacing(4),
        ]
        .align_x(iced::Alignment::Center);

        container(content)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Center)
            .width(Length::Fill)
            .height(Length::Fill)
    }
}
