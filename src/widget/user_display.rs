use data::buffer::Brackets;
use data::config::buffer::{AccessLevelFormat, Dimmed};
use data::config::display::nickname::Metadata;
use data::target::{Query, TargetRef};
use data::user::AccessLevel;
use data::{Config, User, metadata};
use iced::alignment::Vertical;
use iced::widget::text::Wrapping;
use iced::widget::{container, row};
use iced::{Color, Widget};
use unicode_segmentation::UnicodeSegmentation;

use super::{Element, selectable_text, text};
use crate::widget::TextExt as _;
use crate::{Theme, font, theme, widget};

#[derive(Clone)]
pub struct UserDisplay {
    base: UserDisplayData,
    tooltip: Option<UserDisplayData>,
    color: Option<Color>,
}

impl UserDisplay {
    pub fn new(
        user: &User,
        show_access_levels: AccessLevelFormat,
        show_bot_icon: bool,
        rerouted: bool,
        registry: &dyn metadata::Registry,
        enabled: &[Metadata],
        truncate: Option<u16>,
        truncation_character: char,
        brackets: Option<&Brackets>,
        with_tooltip: bool,
    ) -> Self {
        let query = Query::from(user);

        let color = if enabled.contains(&Metadata::Color) {
            registry.color(&query)
        } else {
            None
        };

        let full = UserDisplayData::new(
            user,
            query,
            show_access_levels,
            show_bot_icon,
            rerouted,
            registry,
            enabled,
        );

        let has_icon = full.bot_icon || full.reroute_icon;

        if let Some(truncated) = truncate.and_then(|truncation_length| {
            full.truncate(truncation_length as usize, truncation_character)
        }) {
            Self {
                base: truncated.bracket(brackets),
                tooltip: with_tooltip.then_some(full),
                color,
            }
        } else if has_icon && brackets.is_some() {
            Self {
                base: full.clone().bracket(brackets),
                tooltip: with_tooltip.then_some(full),
                color,
            }
        } else {
            let tooltip = (with_tooltip && has_icon).then(|| full.clone());

            Self {
                base: full.bracket(brackets),
                tooltip,
                color,
            }
        }
    }

    pub fn into_element<'a, M: 'a>(
        self,
        user: &User,
        is_away: bool,
        is_offline: bool,
        dimmed: Option<(Dimmed, Color)>,
        size: Option<f32>,
        highlight: bool,
        selectable: bool,
        focused: bool,
        theme: &'a Theme,
        config: &'a Config,
    ) -> Element<'a, M> {
        let color = self.color.map(|color| {
            config.display.adapt_metadata_colors.adapt(
                color,
                theme.styles().buffer.nickname.color,
                theme.styles().buffer.background,
            )
        });

        let base = self.base.into_element(
            user,
            color,
            is_away,
            is_offline,
            dimmed,
            size,
            selectable,
            theme,
            config,
            font::line_height(&config.font),
        );

        let base = if highlight {
            let highlight_color = theme.styles().buffer.highlight;
            container(base)
                .style(move |_| iced::widget::container::Style {
                    background: Some(iced::Background::Color(highlight_color)),
                    ..Default::default()
                })
                .boxed()
        } else {
            base
        };

        let base = if let Some(tooltip) = self.tooltip {
            let mut suffix = String::new();

            if tooltip.bot_icon {
                suffix.push_str(" is marked as a bot");
            }

            if tooltip.reroute_icon {
                suffix.push_str(if suffix.is_empty() {
                    " is a rerouted message"
                } else {
                    " and is a rerouted message"
                });
            }

            iced::widget::tooltip(
                base,
                container(if suffix.is_empty() {
                    tooltip.into_element(
                        user,
                        color,
                        false,
                        false,
                        None,
                        None,
                        true,
                        theme,
                        config,
                        iced::widget::text::LineHeight::Relative(1.0),
                    )
                } else {
                    row![
                        tooltip.into_element(
                            user,
                            color,
                            false,
                            false,
                            None,
                            None,
                            true,
                            theme,
                            config,
                            iced::widget::text::LineHeight::Relative(1.0),
                        ),
                        text(suffix).style(theme::text::secondary).line_height(
                            iced::widget::text::LineHeight::Relative(1.0),
                        )
                    ]
                    .spacing(theme::ICON_SPACE)
                    .boxed()
                })
                .style(theme::container::tooltip)
                .padding(8),
            )
            .position(iced::widget::tooltip::Position::Top)
            .delay(iced::time::Duration::ZERO)
            .boxed()
        } else {
            base
        };

        if focused {
            container(base)
                .style(move |_| iced::widget::container::Style {
                    border: theme::focus_border(theme),
                    ..Default::default()
                })
                .boxed()
        } else {
            base
        }
    }

    pub fn width(&self, config: &Config) -> f32 {
        self.base.width(config)
    }
}

#[derive(Clone)]
pub struct UserDisplayData {
    left: String,
    bot_icon: bool,
    reroute_icon: bool,
    right: Option<String>,
}

impl UserDisplayData {
    pub fn new(
        user: &User,
        query: Query,
        show_access_levels: AccessLevelFormat,
        show_bot_icon: bool,
        reroute_icon: bool,
        registry: &dyn metadata::Registry,
        enabled: &[Metadata],
    ) -> Self {
        let access_levels = match show_access_levels {
            AccessLevelFormat::All => {
                let access_levels = user
                    .access_levels()
                    .filter_map(AccessLevel::char)
                    .collect::<String>();

                if access_levels.is_empty() {
                    None
                } else {
                    Some(access_levels)
                }
            }
            AccessLevelFormat::Highest => {
                user.highest_access_level().char().map(String::from)
            }
            AccessLevelFormat::None => None,
        }
        .unwrap_or_default();

        let nickname = user.nickname();

        let bot_icon = user.is_bot() && show_bot_icon;

        let display_name = if enabled.contains(&Metadata::DisplayName)
            && let Some(display_name) =
                registry.display_name(TargetRef::Query(&query))
            && !display_name.is_empty()
        {
            Some(display_name)
        } else {
            None
        };

        let pronouns = if enabled.contains(&Metadata::Pronouns)
            && let Some(pronouns) = registry.pronouns(&query)
            && !pronouns.is_empty()
        {
            Some(pronouns)
        } else {
            None
        };

        if bot_icon {
            let (left, right) = if let Some(display_name) = display_name {
                (
                    format!("{display_name} ({access_levels}{nickname}"),
                    if let Some(pronouns) = pronouns {
                        Some(format!("{pronouns})"))
                    } else {
                        Some(String::from(")"))
                    },
                )
            } else {
                (
                    format!("{access_levels}{nickname}"),
                    pronouns.map(|pronouns| format!(" ({pronouns})")),
                )
            };

            Self {
                left,
                bot_icon,
                reroute_icon,
                right,
            }
        } else {
            let left = match (display_name, pronouns) {
                (Some(display_name), Some(pronouns)) => {
                    format!(
                        "{display_name} ({access_levels}{nickname}, {pronouns})",
                    )
                }
                (Some(display_name), None) => {
                    format!("{display_name} ({access_levels}{nickname})",)
                }
                (None, Some(pronouns)) => {
                    format!("{access_levels}{nickname} ({pronouns})",)
                }
                (None, None) => format!("{access_levels}{nickname}",),
            };

            Self {
                left,
                bot_icon,
                reroute_icon,
                right: None,
            }
        }
    }

    pub fn into_element<'a, M: 'a>(
        self,
        user: &User,
        color: Option<Color>,
        is_away: bool,
        is_offline: bool,
        dimmed: Option<(Dimmed, Color)>,
        size: Option<f32>,
        selectable: bool,
        theme: &'a Theme,
        config: &'a Config,
        line_height: iced::widget::text::LineHeight,
    ) -> Element<'a, M> {
        let style = theme::selectable_text::dimmed(
            theme::selectable_text::nickname(
                theme, config, user, color, is_away, is_offline,
            ),
            theme,
            dimmed,
        );

        self.render(style, is_offline, size, selectable, theme, line_height)
    }

    fn render<'a, M: 'a>(
        self,
        style: crate::widget::selectable_text::Style,
        is_offline: bool,
        size: Option<f32>,
        selectable: bool,
        theme: &'a Theme,
        line_height: iced::widget::text::LineHeight,
    ) -> Element<'a, M> {
        let font =
            theme::font_style::nickname(theme, is_offline).map(font::get);

        // selectable_text carries selection state and handles copy interactions;
        // plain text is used where selection would be undesirable (e.g. input bar)
        let text_piece =
            |content: String, f: Option<font::Font>| -> Element<'a, M> {
                if selectable {
                    selectable_text(content)
                        .style(move |_| style)
                        .font_maybe(f)
                        .size_maybe(size)
                        .line_height(line_height)
                        .wrapping(Wrapping::None)
                        .boxed()
                } else {
                    widget::text(content)
                        .color_maybe(style.color)
                        .font_maybe(f)
                        .size_maybe(size)
                        .line_height(line_height)
                        .wrapping(Wrapping::None)
                        .boxed()
                }
            };

        let icon_piece = |unicode: char| -> Element<'a, M> {
            if selectable {
                selectable_text(unicode.to_string())
                    .line_height(iced::widget::text::LineHeight::Relative(1.0))
                    .font(*font::ICON)
                    .style(move |_| style)
                    .size(theme::ICON_SIZE)
                    .boxed()
            } else {
                widget::text(unicode.to_string())
                    .color_maybe(style.color)
                    .line_height(line_height)
                    .font(*font::ICON)
                    .size(theme::ICON_SIZE)
                    .boxed()
            }
        };

        if self.bot_icon || self.reroute_icon {
            row![
                text_piece(self.left, font.clone()),
                self.bot_icon.then(|| icon_piece('\u{E003}')),
                self.reroute_icon.then(|| icon_piece('\u{E004}')),
                self.right.map(|right| text_piece(right, font)),
            ]
            .spacing(theme::ICON_SPACE)
            .align_y(Vertical::Center)
            .boxed()
        } else {
            text_piece(self.left, font)
        }
    }

    pub fn width(&self, config: &Config) -> f32 {
        let mut width = font::width_from_str(self.left.as_str(), &config.font);

        if self.bot_icon {
            width += theme::ICON_SPACE + theme::ICON_SIZE;
        }

        if let Some(right) = self.right.as_ref() {
            width += theme::ICON_SPACE
                + font::width_from_str(right.as_str(), &config.font);
        }

        if self.reroute_icon {
            width += theme::ICON_SPACE + theme::ICON_SIZE;
        }

        width
    }

    /// Truncates the user display such that the maximum nominal length (in
    /// graphemes) is `truncation_length`.  A bot icon (if present) is treated
    /// as two graphemes.
    pub fn truncate(
        &self,
        truncation_length: usize,
        truncation_character: char,
    ) -> Option<Self> {
        let left_length =
            UnicodeSegmentation::graphemes(self.left.as_str(), true).count();

        if truncation_length < left_length {
            return Some(Self {
                left: format!(
                    "{}{truncation_character}",
                    UnicodeSegmentation::graphemes(self.left.as_str(), true)
                        .take(truncation_length.saturating_sub(1))
                        .collect::<String>()
                ),
                bot_icon: false,
                reroute_icon: self.reroute_icon,
                right: None,
            });
        } else if self.bot_icon {
            if truncation_length < left_length.saturating_add(2) {
                return Some(Self {
                    left: format!(
                        "{}{truncation_character}",
                        self.left.as_str()
                    ),
                    bot_icon: false,
                    reroute_icon: self.reroute_icon,
                    right: None,
                });
            } else {
                let right_length = self
                    .right
                    .as_ref()
                    .map(|right| {
                        UnicodeSegmentation::graphemes(right.as_str(), true)
                            .count()
                    })
                    .unwrap_or_default();

                if truncation_length
                    < left_length.saturating_add(2).saturating_add(right_length)
                {
                    return Some(Self {
                        left: self.left.clone(),
                        bot_icon: true,
                        reroute_icon: self.reroute_icon,
                        right: self.right.as_ref().map(|right| {
                            format!(
                                "{}{truncation_character}",
                                UnicodeSegmentation::graphemes(
                                    right.as_str(),
                                    true
                                )
                                .take(
                                    truncation_length
                                        .saturating_sub(left_length)
                                        .saturating_sub(2)
                                        .saturating_sub(1)
                                )
                                .collect::<String>()
                            )
                        }),
                    });
                }
            }
        }

        None
    }

    pub fn bracket(self, brackets: Option<&Brackets>) -> Self {
        if let Some(brackets) = brackets {
            if self.bot_icon || self.reroute_icon {
                UserDisplayData {
                    left: format!("{}{}", brackets.left, self.left),
                    bot_icon: self.bot_icon,
                    reroute_icon: self.reroute_icon,
                    right: Some(self.right.map_or_else(
                        || brackets.right.clone(),
                        |right| format!("{right}{}", brackets.right),
                    )),
                }
            } else {
                UserDisplayData {
                    left: format!(
                        "{}{}{}",
                        brackets.left, self.left, brackets.right
                    ),
                    bot_icon: false,
                    reroute_icon: self.reroute_icon,
                    right: None,
                }
            }
        } else {
            self
        }
    }
}
