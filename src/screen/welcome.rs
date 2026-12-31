use data::Config;
use data::environment::WIKI_WEBSITE;
use iced::widget::{button, column, container, image, row, space, text};
use iced::{Length, Widget, alignment};

use crate::widget::Renderer;
use crate::{Theme, font, open_url, theme};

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
pub struct Welcome {
    logo: image::Handle,
}

impl Welcome {
    pub fn new() -> Self {
        // Create initial config file.
        Config::create_initial_config();

        let logo_bytes = include_bytes!("../../assets/logo-256.png").to_vec();
        let logo = image::Handle::from_bytes(logo_bytes);

        Welcome { logo }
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
        theme: &Theme,
    ) -> impl Widget<Message, Theme, Renderer> + 'a {
        let config_dir = String::from(Config::config_dir().to_string_lossy());

        let config_button = button(
            container(text(config_dir))
                .align_x(alignment::Horizontal::Center)
                .width(Length::Shrink),
        )
        .padding([5, 20])
        .width(Length::Shrink)
        .style(|theme, status| theme::button::secondary(theme, status, false))
        .on_press(Message::OpenConfigurationDirectory);

        let documentation_button = button(
            container(text("Open Documentation Website"))
                .align_x(alignment::Horizontal::Center)
                .width(Length::Fill),
        )
        .padding(5)
        .width(Length::Fill)
        .style(|theme, status| theme::button::secondary(theme, status, false))
        .on_press(Message::OpenWikiWebsite);

        let reload_button = button(
            container(text("Reload Config File"))
                .align_x(alignment::Horizontal::Center)
                .width(Length::Fill),
        )
        .padding(5)
        .width(Length::Fill)
        .style(|theme, status| theme::button::secondary(theme, status, false))
        .on_press(Message::RefreshConfiguration);

        let content = column![
            image(self.logo.clone()).width(128),
            space::vertical().height(10),
            text("Welcome to Halloy!").font(font::PRIMARY_BOLD.clone()),
            space::vertical().height(4),
            text("Halloy is configured through a config file."),
            row![
                text("You can find the "),
                text("config.toml").style(theme::text::action).font_maybe(
                    theme::font_style::action(theme).map(font::get)
                ),
                text(" file at the following path:"),
            ],
            space::vertical().height(8),
            config_button,
            space::vertical().height(10),
            text("To begin and view config options, see below."),
            space::vertical().height(10),
            column![documentation_button, reload_button,]
                .width(250)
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

impl Default for Welcome {
    fn default() -> Self {
        Self::new()
    }
}
