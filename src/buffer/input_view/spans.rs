use std::ops::Range;

use data::isupport::CaseMap;
use data::user::Nick;
use data::{Config, User, message, metadata};
use iced::widget::text;

use crate::{Theme, theme};

pub fn style(
    nick: &Nick,
    registry: &dyn metadata::Registry,
    config: &Config,
    theme: &Theme,
) -> text::highlighter::Style {
    theme::nickname::inline(&User::from(nick.clone()), registry, config, theme)
        .into()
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
    type Output = Nick;
    type Iterator<'a> = std::vec::IntoIter<(Range<usize>, Nick)>;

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

        message::find_nicks(line, nicks, self.settings.casemapping).into_iter()
    }

    fn current_line(&self) -> usize {
        self.current_line
    }
}
