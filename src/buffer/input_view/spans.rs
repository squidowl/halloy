use std::ops::Range;

use data::input::draft::Kind;
use data::isupport::CaseMap;
use data::user::Nick;
use data::{Config, User, message, metadata, target};
use iced::widget::text;

use crate::Theme;

pub fn style(
    kind: &Kind,
    registry: &dyn metadata::Registry,
    config: &Config,
    theme: &Theme,
) -> text::highlighter::Style {
    match kind {
        Kind::Mention(nick) => text::highlighter::Style {
            color: Some(mention_color(nick, registry, config, theme)),
            style: None,
        },
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub mentions: Vec<Vec<Nick>>,
    pub casemapping: CaseMap,
}

pub struct Parser {
    settings: Settings,
    current_line: usize,
}

impl text::Parser for Parser {
    type Settings = Settings;
    type Output = Kind;
    type Iterator<'a> = std::vec::IntoIter<(Range<usize>, Kind)>;

    fn new(settings: &Self::Settings) -> Self {
        Self {
            settings: settings.clone(),
            current_line: 0,
        }
    }

    fn update(&mut self, new_settings: &Self::Settings) {
        self.settings = new_settings.clone();
        self.current_line = 0;
    }

    fn change_line(&mut self, line: usize) {
        self.current_line = line;
    }

    fn parse_line(&mut self, line: &str) -> Self::Iterator<'_> {
        let current_line = self.current_line;
        self.current_line += 1;

        // receivers style every occurrence of a mentioned nickname, so the
        // input does too
        let Some(nicks) = self.settings.mentions.get(current_line) else {
            return vec![].into_iter();
        };

        message::find_nicks(line, nicks, self.settings.casemapping)
            .into_iter()
            .map(|(range, nick)| (range, Kind::Mention(nick)))
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn current_line(&self) -> usize {
        self.current_line
    }
}

pub fn mention_color(
    nick: &Nick,
    registry: &dyn metadata::Registry,
    config: &Config,
    theme: &Theme,
) -> iced::Color {
    if let Some(color) = config.buffer.nickname.color_override(nick.as_str()) {
        return color;
    }

    config
        .display
        .nickname
        .contains(&data::config::display::nickname::Metadata::Color)
        .then(|| {
            registry.color(&target::Query::from(&User::from(nick.clone())))
        })
        .flatten()
        .map_or_else(
            || {
                data::appearance::theme::nickname_color(
                    theme.styles().buffer.nickname.color,
                    &config.buffer.nickname.color,
                    Some(nick.seed()),
                )
            },
            |color| {
                config.display.adapt_metadata_colors.adapt(
                    color,
                    theme.styles().buffer.nickname.color,
                    theme.styles().buffer.background,
                )
            },
        )
}
