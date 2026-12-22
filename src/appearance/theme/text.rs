use data::appearance::theme::{nickname_alpha, nickname_color};
use data::config::buffer;
use data::message;
use data::message::source::server::{Kind, StandardReply};
use iced::Color;
use iced::widget::text::{Catalog, Style, StyleFn};

use super::Theme;

impl Catalog for Theme {
    type Class<'a> = StyleFn<'a, Self>;

    fn selection(&self) -> Color {
        self.styles().buffer.selection
    }

    fn default<'a>() -> Self::Class<'a> {
        Box::new(none)
    }

    fn style(&self, class: &Self::Class<'_>) -> Style {
        class(self)
    }
}

pub fn none(_theme: &Theme) -> Style {
    Style {
        color: None,
        selection: None,
    }
}

pub fn primary(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().text.primary.color),
        selection: None,
    }
}

pub fn secondary(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().text.secondary.color),
        selection: None,
    }
}

pub fn tertiary(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().text.tertiary.color),
        selection: None,
    }
}

pub fn error(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().text.error.color),
        selection: None,
    }
}

pub fn warning(theme: &Theme) -> Style {
    Style {
        color: theme
            .styles()
            .text
            .warning
            .color
            .or_else(|| Some(theme.styles().text.error.color)),
        selection: None,
    }
}

pub fn success(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().text.success.color),
        selection: None,
    }
}

pub fn action(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().buffer.action.color),
        selection: None,
    }
}

pub fn timestamp(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().buffer.timestamp.color),
        selection: None,
    }
}

pub fn topic(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().buffer.topic.color),
        selection: None,
    }
}

pub fn buffer_title_bar(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().buffer.topic.color),
        selection: None,
    }
}

pub fn unread_indicator(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().general.unread_indicator),
        selection: None,
    }
}

pub fn highlight_indicator(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().general.highlight_indicator_or_fallback()),
        selection: None,
    }
}

pub fn backlog(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().backlog_rule_text_or_fallback()),
        selection: None,
    }
}

pub fn date_separator(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().date_rule_text_or_fallback()),
        selection: None,
    }
}

pub fn url(theme: &Theme) -> Style {
    Style {
        color: Some(theme.styles().buffer.url.color),
        selection: None,
    }
}

pub fn nickname(
    theme: &Theme,
    kind: &data::buffer::Color,
    seed: Option<&str>,
    color_override: Option<iced::Color>,
    is_away: Option<buffer::Alpha>,
    is_offline: Option<buffer::nickname::OfflineStyle>,
) -> Style {
    let background = theme.styles().buffer.background;
    let nickname = theme.styles().buffer.nickname;
    let base = color_override
        .unwrap_or_else(|| nickname_color(nickname.color, kind, seed));

    let color = if let Some(style) = is_offline {
        let color = match style.color {
            buffer::nickname::OfflineColor::Theme => {
                theme.styles().buffer.nickname_offline.color.unwrap_or(base)
            }
            buffer::nickname::OfflineColor::Nickname => base,
        };
        nickname_alpha(color, Some(style.alpha), background)
    } else {
        nickname_alpha(base, is_away, background)
    };

    Style {
        color: Some(color),
        selection: None,
    }
}

pub fn server(
    theme: &Theme,
    server: Option<&message::source::Server>,
) -> Style {
    let styles = theme.styles().buffer.server_messages;
    let color = server
        .and_then(|server| match server.kind {
            Kind::Join => styles.join.color,
            Kind::Part => styles.part.color,
            Kind::Quit => styles.quit.color,
            Kind::JoinTopic => styles.join_topic.color,
            Kind::RequestTopic => styles.request_topic.color,
            Kind::ChangeHost => styles.change_host.color,
            Kind::ChangeMode => styles.change_mode.color,
            Kind::ChangeNick => styles.change_nick.color,
            Kind::ChangeTopic => styles.change_topic.color,
            Kind::MonitoredOnline => styles.monitored_online.color,
            Kind::MonitoredOffline => styles.monitored_offline.color,
            Kind::StandardReply(StandardReply::Fail) => styles
                .standard_reply_fail
                .color
                .or_else(|| Some(theme.styles().text.error.color)),
            Kind::StandardReply(StandardReply::Warn) => styles
                .standard_reply_warn
                .color
                .or_else(|| theme.styles().text.warning.color)
                .or_else(|| Some(theme.styles().text.error.color)),
            Kind::StandardReply(StandardReply::Note) => {
                styles.standard_reply_note.color
            }
            Kind::WAllOps => styles.wallops.color,
            Kind::Kick => styles.kick.color,
            Kind::Away => styles.away.color,
            Kind::Invite => styles.invite.color,
        })
        .or(Some(styles.default.color));

    Style {
        color,
        selection: None,
    }
}
