use data::appearance::theme::{FontStyle, nickname_color};
use data::config::display::nickname::Metadata;
use data::target::Query;
use data::{Config, User, metadata};
use iced::advanced::text::highlighter;
use iced::{Color, font};

use super::Theme;

#[derive(Debug, Clone, Copy)]
pub struct NickStyle {
    pub color: Color,
    pub font_style: Option<FontStyle>,
}

pub fn inline(
    user: &User,
    registry: &dyn metadata::Registry,
    config: &Config,
    theme: &Theme,
) -> NickStyle {
    NickStyle {
        color: color(user, registry, config, theme),
        font_style: theme.styles().buffer.nickname.font_style,
    }
}

fn color(
    user: &User,
    registry: &dyn metadata::Registry,
    config: &Config,
    theme: &Theme,
) -> Color {
    if let Some(color) = config
        .buffer
        .nickname
        .color_override(user.nickname().as_str())
    {
        return color;
    }

    config
        .display
        .nickname
        .contains(&Metadata::Color)
        .then(|| registry.color(&Query::from(user)))
        .flatten()
        .map_or_else(
            || {
                nickname_color(
                    theme.styles().buffer.nickname.color,
                    &config.buffer.nickname.color,
                    Some(user.seed()),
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

impl From<NickStyle> for highlighter::Style {
    fn from(style: NickStyle) -> Self {
        highlighter::Style {
            color: Some(style.color),
            style: style.font_style.map(|font_style| match font_style {
                FontStyle::Italic | FontStyle::ItalicBold => {
                    font::Style::Italic
                }
                FontStyle::Normal | FontStyle::Bold => font::Style::Normal,
            }),
        }
    }
}
