use std::iter;

use data::buffer::{self, RightAlignmentWidths};
use data::config::buffer::nickname::ShownStatus;
use data::config::buffer::{CondensationIcon, Dimmed, MessageLayout};
use data::config::preview::HideUrlCondition;
use data::isupport::{CaseMap, PrefixMap};
use data::message::{self, Searchable, Temporal};
use data::preview::{self, Previews};
use data::redaction::Redaction;
use data::server::Server;
use data::user::{ChannelUsers, Nick};
use data::{Config, Preview, User, history, metadata, target};
use hashbrown::{HashMap, HashSet};
use iced::Length::Fit;
use iced::advanced::widget::Tree;
use iced::advanced::{Layout, Shell, Widget as _};
use iced::overlay::Side;
use iced::widget::text::LineHeight;
use iced::widget::{
    Space, button, center, column, container, mouse_area, right, row, rule,
    space, stack, text,
};
use iced::{
    Color, ContentFit, Event, Length, Rectangle, Widget, alignment, keyboard,
    mouse, padding,
};
use jiff::{SignedDuration, Timestamp};

use crate::buffer::context_menu::{self, Context, UrlContext, UserContext};
use crate::buffer::message_focus::{
    FocusMenu, FocusedComponent, focus_menu_overlay, focus_outline,
};
use crate::buffer::scroll_view::keyed::{self, keyed};
use crate::buffer::scroll_view::{LayoutMessage, Message};
use crate::widget::anchored_overlay::{self, anchored_overlay};
use crate::widget::preview::preview_card_parts;
use crate::widget::reaction_row::{has_visible_reactions, reaction_row};
use crate::widget::user_display::UserDisplay;
use crate::widget::{
    Column, Element, Marker, Renderer, bubble, decorate, message_content,
    message_marker, notify_visibility, preview_content, reply_preview_content,
    selectable_text, tooltip,
};
use crate::{Theme, font, icon, theme};

const HIDE_BUTTON_WIDTH: f32 = 22.0;

#[derive(Clone, Copy)]
pub enum TargetInfo<'a> {
    Channel {
        channel: &'a target::Channel,
        our_user: Option<&'a User>,
        users: Option<&'a ChannelUsers>,
    },
    Query {
        query: &'a target::Query,
    },
}

impl<'a> TargetInfo<'a> {
    fn users(&self) -> Option<&'a ChannelUsers> {
        match self {
            TargetInfo::Channel { users, .. } => *users,
            TargetInfo::Query { .. } => None,
        }
    }

    fn our_user(&self) -> Option<&'a User> {
        match self {
            TargetInfo::Channel { our_user, .. } => *our_user,
            TargetInfo::Query { .. } => None,
        }
    }

    fn channel(&self) -> Option<&'a target::Channel> {
        match self {
            TargetInfo::Channel { channel, .. } => Some(channel),
            TargetInfo::Query { .. } => None,
        }
    }

    fn is_channel(&self) -> bool {
        matches!(self, TargetInfo::Channel { .. })
    }

    fn as_targetref(&self) -> target::TargetRef<'a> {
        match self {
            TargetInfo::Channel { channel, .. } => channel.as_targetref(),
            TargetInfo::Query { query } => query.as_targetref(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct ChannelQueryLayout<'a> {
    pub config: &'a Config,
    pub chantypes: &'a [char],
    pub casemapping: CaseMap,
    pub prefix: &'a [PrefixMap],
    pub registry: &'a dyn metadata::Registry,
    pub confirm_message_delivery: bool,
    pub message_delivery_failed_after: i64,
    pub can_send_replies: bool,
    pub can_send_reactions: bool,
    pub can_send_unreactions: bool,
    pub can_redact: bool,
    pub our_nick: Option<&'a Nick>,
    pub connected: bool,
    pub server: &'a Server,
    pub theme: &'a Theme,
    pub previews: Previews<'a>,
    pub target: TargetInfo<'a>,
}

impl<'a> ChannelQueryLayout<'a> {
    fn anchor_focus_menu(
        &self,
        base: Element<'a, Message>,
        focus_menu: &'a FocusMenu,
        message: &'a message::MessageDisplay,
        channels_context: &'a dyn context_menu::ChannelsContext,
    ) -> Element<'a, Message> {
        let (entries, context) = match focus_menu.link() {
            Some(link) => (
                self.link_entries(message, link, channels_context, false),
                self.link_context(message, link, channels_context),
            ),
            None => (
                self.message_entries(message),
                Some(context_menu::Context::Message {
                    message: &message.inner,
                }),
            ),
        };

        if let Some(context) = context {
            anchored_overlay(
                base,
                focus_menu_overlay(
                    focus_menu,
                    entries,
                    context,
                    self.theme,
                    self.config,
                ),
                anchored_overlay::Anchor::BelowTopCentered,
                0.0,
                Some(Box::new(|| Message::ExitFocus)),
            )
            .boxed()
        } else {
            base
        }
    }

    fn reply_nick_to_strip<'m>(
        &self,
        message: &'m message::MessageDisplay,
    ) -> Option<&'m str> {
        if self.config.buffer.reply.hide_redundant_nicks {
            message
                .reply_preview
                .as_ref()
                .and_then(|reply_preview| reply_preview.user.as_ref())
                .map(User::as_str)
        } else {
            None
        }
    }

    fn previews_enabled(&self, message: &message::Message) -> bool {
        !self.not_sent(message) && message.redaction.is_none()
    }

    fn preview_hidden_for_url(
        &self,
        message: &message::Message,
        url: &str,
    ) -> Option<bool> {
        if self.not_sent(message) {
            return None;
        }

        let parsed = url::Url::parse(url).ok()?;
        self.previews
            .is_hidden_for_url(message, &parsed, &self.config.preview)
    }

    fn can_redact_message(&self, message: &message::MessageDisplay) -> bool {
        self.can_redact && message.inner.is_redactable()
    }

    fn condensation_marker(
        &self,
        expanded: bool,
        has_condensed: bool,
    ) -> Marker {
        let marker = if expanded {
            if has_condensed {
                Marker::Contract
            } else {
                Marker::None
            }
        } else if has_condensed {
            Marker::Expand
        } else {
            Marker::Dot
        };

        if !has_condensed {
            return marker;
        }

        match self.config.buffer.server_messages.condense.icon {
            CondensationIcon::None => Marker::None,
            CondensationIcon::Chevron => marker,
            CondensationIcon::Dot => Marker::Dot,
        }
    }

    fn format_timestamp(
        &self,
        message: &'a message::MessageDisplay,
        hide_timestamp: bool,
    ) -> Option<Element<'a, Message>> {
        let date_time = match &message.inner.source {
            message::Source::Internal(
                message::source::Internal::Condensed(end_timestamp),
            ) => self
                .config
                .buffer
                .server_messages
                .condense
                .timestamp
                .primary(&message.time().utc, end_timestamp),
            _ => Some(&message.time().utc),
        }?;

        self.config
            .buffer
            .format_timestamp(date_time)
            .map(|timestamp| {
                if hide_timestamp {
                    let width =
                        font::width_from_str(&timestamp, &self.config.font);

                    return Space::new().width(width).boxed();
                }

                context_menu::timestamp(
                    selectable_text(timestamp)
                        .style(theme::selectable_text::timestamp)
                        .font_maybe(
                            theme::font_style::timestamp(self.theme)
                                .map(font::get),
                        ),
                    date_time,
                    self.config,
                    self.theme,
                )
                .map(Message::ContextMenu)
                .boxed()
            })
    }

    fn format_range_end_timestamp(
        &self,
        end_time: &'a Timestamp,
        hide_timestamp: bool,
    ) -> Option<Element<'a, Message>> {
        self.config.buffer.format_range_end_timestamp(end_time).map(
            |(dash, end_timestamp)| {
                if hide_timestamp {
                    let width = font::width_from_str(
                        &format!("{dash}{end_timestamp}"),
                        &self.config.font,
                    );

                    return Space::new().width(width).boxed();
                }

                row![
                    selectable_text(dash)
                        .style(theme::selectable_text::timestamp)
                        .font_maybe(
                            theme::font_style::timestamp(self.theme)
                                .map(font::get),
                        ),
                    context_menu::timestamp(
                        selectable_text(end_timestamp)
                            .style(theme::selectable_text::timestamp)
                            .font_maybe(
                                theme::font_style::timestamp(self.theme)
                                    .map(font::get),
                            ),
                        end_time,
                        self.config,
                        self.theme,
                    )
                    .map(Message::ContextMenu),
                ]
                .boxed()
            },
        )
    }

    fn format_prefixes(
        &self,
        message: &'a message::MessageDisplay,
    ) -> Option<Element<'a, Message>> {
        message.inner.target.prefixes().map(|prefixes| {
            selectable_text(format!(
                "{} ",
                self.config
                    .buffer
                    .status_message_prefix
                    .brackets
                    .format(String::from_iter(prefixes))
            ))
            .style(theme::selectable_text::tertiary)
            .font_maybe(theme::font_style::tertiary(self.theme).map(font::get))
            .boxed()
        })
    }

    fn not_sent(&self, message: &message::Message) -> bool {
        if let message::Direction::Sent { command, at } = &message.direction
            && command.is_some() // Prevent messages migrated from older history format from appearing as not sent
            && self.confirm_message_delivery
            && Timestamp::now().duration_since(at.unwrap_or(message.time.utc))
                > SignedDuration::from_secs(self.message_delivery_failed_after)
        {
            true
        } else {
            false
        }
    }

    fn not_sent_row(
        &self,
        message: &'a message::Message,
    ) -> Option<Element<'a, Message>> {
        if !self.not_sent(message) {
            return None;
        }

        let font_size =
            0.85 * self.config.font.size.map_or(theme::TEXT_SIZE, f32::from);
        let icon_size = theme::line_height(&self.config.font)
            .to_absolute(font_size)
            .0;

        Some(
            context_menu::not_sent_message(
                button(
                    row![
                        icon::not_sent()
                            .style(theme::text::error)
                            .height(icon_size)
                            .width(Length::Shrink)
                            .content_fit(ContentFit::Contain),
                        text(" Message failed to send")
                            .line_height(LineHeight::Relative(1.0))
                            .style(theme::text::error)
                            .size(font_size)
                    ]
                    .align_y(alignment::Vertical::Center),
                )
                .style(theme::button::bare)
                .padding(padding::top(self.config.buffer.line_spacing)),
                message.time(),
                message.history_id(),
                message.has_command() && self.connected,
                self.config,
                self.theme,
            )
            .map(Message::ContextMenu)
            .boxed(),
        )
    }

    fn reaction_row(
        &self,
        message: &'a message::Message,
    ) -> Option<Element<'a, Message>> {
        if !(self.config.buffer.channel.message.show_emoji_reacts
            && has_visible_reactions(message))
        {
            return None;
        }

        let mut on_react = None;
        let mut on_unreact = None;
        let mut on_open_picker = None;

        if let Some(msgid) = message.id.as_ref() {
            if self.can_send_reactions {
                on_react = Some(|text: &'a str| Message::Reacted {
                    msgid: msgid.clone(),
                    text: text.to_owned().into(),
                });

                on_open_picker = Some(Message::ContextMenu(
                    context_menu::Message::OpenReactionModal(
                        msgid.clone(),
                        *message.time(),
                    ),
                ));
            }
            if self.can_send_unreactions {
                on_unreact = Some(|text: &'a str| Message::Unreacted {
                    msgid: msgid.clone(),
                    text: text.to_owned().into(),
                });
            }
        }

        Some(reaction_row(
            message,
            self.our_nick,
            self.config.font.size.map_or(theme::TEXT_SIZE, f32::from),
            self.config.font.only_emojis_size.map(f32::from),
            self.config.buffer.channel.message.max_reaction_display,
            on_react,
            on_unreact,
            on_open_picker,
            self.config.tooltips.show_for_buttons(),
            self.target.users(),
            self.casemapping,
            self.config,
            self.registry,
            self.theme,
        ))
    }

    fn preview_row(
        &self,
        message: &'a message::MessageDisplay,
        preview: &'a Preview,
        url: &'a url::Url,
        index: usize,
        is_hovered: bool,
        selected: bool,
    ) -> Element<'a, Message> {
        let content = match preview {
            data::Preview::Card(card) => {
                let (title, description, image) = preview_card_parts(
                    card,
                    self.config,
                    self.theme,
                    Some(Message::AnimatePreview),
                );

                let mut card_content = column![title, description]
                    .spacing(8)
                    .width(Fit.max(self.config.preview.card.max_width));

                if let Some(image) = image {
                    card_content = card_content.push(
                        button(image)
                            .on_press(match self.config.preview.card.image_action
                            {
                                data::config::preview::CardImageAction::OpenUrl => {
                                    Message::Link(message::Link::Url(
                                        url.to_string(),
                                    ))
                                }
                                data::config::preview::CardImageAction::OpenImageUrl => {
                                    Message::OpenUrl(card.image.url.to_string())
                                }
                                data::config::preview::CardImageAction::Preview => {
                                    Message::ImagePreview(card.image.clone())
                                }
                            })
                            .padding(0)
                            .style(theme::button::bare).boxed(),
                    );
                }

                keyed(
                    keyed::Key::Preview(*message.history_id(), index),
                    button(container(card_content).padding(8))
                        .style(theme::button::preview_card)
                        .on_press(Message::Link(message::Link::Url(
                            url.to_string(),
                        ))),
                )
            }
            data::Preview::Image(img) => {
                let inner = preview_content(
                    preview,
                    self.config,
                    self.theme,
                    Some(Message::AnimatePreview),
                );

                let image = button(inner)
                    .on_press(match self.config.preview.image.action {
                        data::config::preview::ImageAction::OpenUrl => {
                            Message::OpenUrl(img.url.to_string())
                        }
                        data::config::preview::ImageAction::Preview => {
                            Message::ImagePreview(img.clone())
                        }
                    })
                    .padding(0)
                    .style(theme::button::bare);

                keyed(
                    keyed::Key::Preview(*message.history_id(), index),
                    open_in_browser_action(
                        image.boxed(),
                        &img.url,
                        matches!(
                            self.config.preview.image.action,
                            data::config::preview::ImageAction::Preview
                        ),
                    ),
                )
            }
        };

        let content = context_menu::preview(
            content,
            url.as_str(),
            message,
            self.message_entries(message),
            self.config,
            self.theme,
        );

        let hide_button = if is_hovered {
            container(tooltip(
                button(center(icon::cancel()))
                    .padding(5)
                    .width(HIDE_BUTTON_WIDTH)
                    .height(HIDE_BUTTON_WIDTH)
                    .on_press(Message::HidePreview(
                        *message.history_id(),
                        *message.time(),
                        url.clone(),
                    ))
                    .style(|theme, status| {
                        theme::button::secondary(theme, status, false)
                    }),
                self.config
                    .tooltips
                    .show_for_buttons()
                    .then_some("Hide preview"),
                tooltip::Position::Top,
                self.theme,
            ))
            .boxed()
        } else {
            container(
                space::horizontal().width(Length::Fixed(HIDE_BUTTON_WIDTH)),
            )
            .boxed()
        };

        // Iced hack: using a stack with right-aligned hide_button ensures the button always stays visible
        // at the edge of the content, even when the parent container is resized to a smaller width.
        let stack = stack![
            container(content).padding(padding::right(HIDE_BUTTON_WIDTH + 2.0)),
            right(hide_button),
        ];

        let content = container(stack)
            .align_y(alignment::Vertical::Top)
            .width(Length::Fill)
            .padding(padding::top(4).bottom(4));

        let content: Element<'a, Message> = if selected {
            focus_outline(content.boxed())
        } else {
            content.boxed()
        };

        mouse_area(content)
            .on_enter(Message::PreviewHovered(*message.history_id(), index))
            .on_exit(Message::PreviewUnhovered(*message.history_id(), index))
            .boxed()
    }

    fn format_user_message(
        &self,
        message: &'a message::MessageDisplay,
        hidden_fragments: &[usize],
        right_alignment_middle_width: Option<f32>,
        user: &'a User,
        hide_nickname: bool,
        nick_prefix_to_strip: Option<&str>,
        channels_context: &'a dyn context_menu::ChannelsContext,
        focused_component: Option<&FocusedComponent>,
        bubbled: bool,
    ) -> (
        Option<Element<'a, Message>>,
        Element<'a, Message>,
        Vec<Element<'a, Message>>,
    ) {
        let not_sent_row = self.not_sent_row(&message.inner);

        let dimmed = (not_sent_row.is_some()
            || message.inner.redaction.is_some())
        .then_some(Dimmed::new(None));
        let dimmed_background_tuple = dimmed
            .map(|dimmed| (dimmed, self.theme.styles().buffer.background));

        let user_in_channel =
            self.target.users().and_then(|users| users.resolve(user));
        let rerouted_message = message.inner.is_rerouted();
        let is_user_away = match self.config.buffer.nickname.shown_status {
            ShownStatus::Current => user_in_channel.unwrap_or(user),
            ShownStatus::Historical => user,
        }
        .is_away();
        let is_user_offline = if rerouted_message || message.inner.is_relayed()
        {
            false
        } else {
            match self.config.buffer.nickname.shown_status {
                ShownStatus::Current => {
                    self.target.is_channel() && user_in_channel.is_none()
                }
                ShownStatus::Historical => false,
            }
        };

        let user_display = UserDisplay::new(
            user,
            self.config.buffer.nickname.show_access_levels,
            self.config.buffer.nickname.show_bot_icon,
            rerouted_message,
            self.registry,
            &self.config.display.nickname,
            self.config.buffer.nickname.truncate,
            self.config.display.truncation_character,
            Some(&self.config.buffer.nickname.brackets),
            true,
        );

        let focused_user_component =
            focused_component.is_some_and(|focused_component| {
                matches!(focused_component, FocusedComponent::User)
            });

        let nick_element: Element<_> =
            if hide_nickname && !focused_user_component {
                let width = if let Some(right_alignment_middle_width) =
                    right_alignment_middle_width
                {
                    right_alignment_middle_width
                } else {
                    user_display.width(self.config)
                };

                Space::new().width(width).boxed()
            } else {
                let mut nick_text = user_display.into_element(
                    user,
                    is_user_away,
                    is_user_offline,
                    dimmed_background_tuple,
                    None,
                    false,
                    true,
                    focused_user_component,
                    self.theme,
                    self.config,
                );

                if let Some(width) = right_alignment_middle_width {
                    nick_text = container(nick_text)
                        .width(width)
                        .align_x(text::Alignment::Right)
                        .boxed();
                }

                if rerouted_message && user_in_channel.is_none() {
                    context_menu::rerouted_message_user(
                        nick_text,
                        self.server,
                        self.prefix,
                        self.registry,
                        self.previews.collection(),
                        user,
                        self.config,
                        self.theme,
                        &self.config.actions.buffer.click_username,
                    )
                    .map(Message::ContextMenu)
                    .boxed()
                } else {
                    context_menu::user(
                        nick_text,
                        self.server,
                        self.prefix,
                        self.target.channel(),
                        self.registry,
                        self.previews.collection(),
                        user,
                        user_in_channel,
                        self.target.our_user(),
                        message.inner.relayed_by.as_ref(),
                        self.config,
                        self.theme,
                        &self.config.actions.buffer.click_username,
                    )
                    .map(Message::ContextMenu)
                    .boxed()
                }
            };

        let formatter = *self;
        let is_ours = message.inner.is_ours();

        let message_style = move |message_theme: &Theme| {
            theme::selectable_text::dimmed(
                if rerouted_message {
                    theme::selectable_text::tertiary(message_theme)
                } else if is_ours {
                    theme::selectable_text::self_message(message_theme)
                } else {
                    theme::selectable_text::default(message_theme)
                },
                message_theme,
                dimmed_background_tuple,
            )
        };

        let message_font_style = move |message_theme: &Theme| {
            if is_ours {
                theme::font_style::self_message(message_theme)
            } else {
                theme::font_style::primary(message_theme)
            }
        };

        let color_transformation = dimmed.map(|dimmed| {
            move |color: Color| -> Color {
                dimmed.transform_color(
                    color,
                    formatter.theme.styles().buffer.background,
                )
            }
        });

        let redaction_message =
            message.inner.redaction.as_ref().map(Redaction::message);

        let (message_content, after_content) =
            if self.config.buffer.redaction.display.is_redacted()
                && !message.expanded
                && let Some(redaction_message) = redaction_message
            {
                (
                    button(
                        selectable_text(redaction_message)
                            .font_maybe(
                                message_font_style(self.theme).map(font::get),
                            )
                            .style(message_style),
                    )
                    .style(theme::button::bare)
                    .padding(0)
                    .on_press(Message::Link(message::Link::ExpandMessage(
                        *message.time(),
                        *message.history_id(),
                        None,
                    )))
                    .boxed(),
                    vec![],
                )
            } else {
                (
                    tooltip(
                        message_content::with_context(
                            &message.inner.content,
                            hidden_fragments,
                            self.server,
                            self.registry,
                            self.chantypes,
                            self.casemapping,
                            self.theme,
                            Message::Link,
                            Message::OpenUrl,
                            None,
                            message_style,
                            message_font_style,
                            color_transformation,
                            move |link| {
                                formatter.link_entries(
                                    message,
                                    link,
                                    channels_context,
                                    true,
                                )
                            },
                            move |link, entry, length| {
                                entry
                                    .view(
                                        formatter.link_context(
                                            message,
                                            link,
                                            channels_context,
                                        ),
                                        length,
                                        formatter.config,
                                        formatter.theme,
                                        false,
                                    )
                                    .map(Message::ContextMenu)
                                    .boxed()
                            },
                            nick_prefix_to_strip,
                            self.config,
                            focused_component
                                .and_then(FocusedComponent::fragment_index),
                            Some(
                                self.config
                                    .buffer
                                    .nickname
                                    .exclude_set(self.casemapping),
                            ),
                        ),
                        redaction_message,
                        tooltip::Position::Top,
                        self.theme,
                    ),
                    // Reactions of bubbled messages are rendered below
                    // the bubble instead, see reactions_row and
                    // scroll_view.
                    (!bubbled)
                        .then(|| self.reaction_row(&message.inner))
                        .flatten()
                        .into_iter()
                        .chain(not_sent_row)
                        .collect(),
                )
            };

        (Some(nick_element), message_content, after_content)
    }

    fn format_server_message(
        &self,
        message: &'a message::MessageDisplay,
        hidden_fragments: &[usize],
        right_alignment_middle_width: Option<f32>,
        server: Option<&'a message::source::Server>,
        channels_context: &'a dyn context_menu::ChannelsContext,
    ) -> (
        Option<Element<'a, Message>>,
        Element<'a, Message>,
        Vec<Element<'a, Message>>,
    ) {
        let formatter = *self;

        let dimmed = formatter
            .config
            .buffer
            .server_messages
            .dimmed(server.map(|source| source.kind));

        let message_style = move |message_theme: &Theme| {
            theme::selectable_text::dimmed(
                theme::selectable_text::server(message_theme, server),
                message_theme,
                dimmed.map(|dimmed| {
                    (*dimmed, formatter.theme.styles().buffer.background)
                }),
            )
        };
        let message_font_style = move |message_theme: &Theme| {
            theme::font_style::server(message_theme, server)
        };

        let link = message.expanded.then_some(message::Link::ContractMessage(
            *message.time(),
            *message.history_id(),
            None,
        ));

        let marker_style = move |message_theme: &Theme| {
            if message.expanded || message.condensed.is_some() {
                theme::selectable_text::condensed_marker(message_theme)
            } else {
                message_style(message_theme)
            }
        };

        let marker = message_marker(
            self.condensation_marker(
                message.expanded,
                message.condensed.is_some(),
            ),
            right_alignment_middle_width,
            self.config,
            marker_style,
            link.clone().map(Message::Link),
        );

        let message_content = message_content::with_context(
            &message.inner.content,
            hidden_fragments,
            formatter.server,
            formatter.registry,
            formatter.chantypes,
            formatter.casemapping,
            self.theme,
            Message::Link,
            Message::OpenUrl,
            link.map(|link| {
                (
                    link,
                    self.config.actions.buffer.only_contract_expanded_message,
                )
            }),
            message_style,
            message_font_style,
            Some(|color: Color| -> Color {
                if let Some(dimmed) = dimmed {
                    dimmed.transform_color(
                        color,
                        formatter.theme.styles().buffer.background,
                    )
                } else {
                    color
                }
            }),
            move |link| {
                formatter.link_entries(message, link, channels_context, true)
            },
            move |link, entry, length| {
                entry
                    .view(
                        formatter.link_context(message, link, channels_context),
                        length,
                        formatter.config,
                        formatter.theme,
                        false,
                    )
                    .map(Message::ContextMenu)
                    .boxed()
            },
            None,
            self.config,
            None,
            None,
        );

        (
            Some(marker),
            message_content,
            formatter.reaction_row(&message.inner).into_iter().collect(),
        )
    }

    fn format_condensed_message(
        &self,
        message: &'a message::MessageDisplay,
        right_alignment_middle_width: Option<f32>,
        hide_timestamp: bool,
        focused_component: Option<&FocusedComponent>,
        channels_context: &'a dyn context_menu::ChannelsContext,
    ) -> (
        Option<Element<'a, Message>>,
        Element<'a, Message>,
        Vec<Element<'a, Message>>,
    ) {
        let formatter = *self;

        let dimmed = formatter.config.buffer.server_messages.condense_dimmed();

        let message_style = move |message_theme: &Theme| {
            theme::selectable_text::dimmed(
                theme::selectable_text::server(message_theme, None),
                message_theme,
                dimmed.map(|dimmed| {
                    (*dimmed, formatter.theme.styles().buffer.background)
                }),
            )
        };
        let message_font_style = move |message_theme: &Theme| {
            theme::font_style::server(message_theme, None)
        };

        let link = message::Link::ExpandMessage(
            *message.time(),
            *message.history_id(),
            None,
        );
        let moved_link = link.clone();

        let range_end_timestamp = if formatter
            .config
            .buffer
            .server_messages
            .condense
            .timestamp
            .show_range()
            && let message::Source::Internal(
                message::source::Internal::Condensed(end_timestamp),
            ) = &message.inner.source
            && message.time().utc != *end_timestamp
        {
            formatter.format_range_end_timestamp(end_timestamp, hide_timestamp)
        } else {
            None
        };

        let condensation_marker = self.condensation_marker(false, true);

        let middle_is_some = range_end_timestamp.is_some()
            || !matches!(condensation_marker, Marker::None)
            || right_alignment_middle_width.is_some();

        let middle = middle_is_some.then_some({
            let space = if range_end_timestamp.is_none()
                || matches!(condensation_marker, Marker::None)
            {
                None
            } else {
                Some(selectable_text(" ").boxed())
            };

            let marker = message_marker(
                condensation_marker,
                None,
                self.config,
                theme::selectable_text::condensed_marker,
                Some(Message::Link(link.clone())),
            );

            let middle = row![
                range_end_timestamp,
                space,
                if right_alignment_middle_width.is_some() {
                    container(marker)
                        .width(Length::Fill)
                        .align_x(text::Alignment::Right)
                        .boxed()
                } else {
                    marker
                }
            ];

            if let Some(right_alignment_middle_width) =
                right_alignment_middle_width
            {
                container(middle)
                    .width(right_alignment_middle_width)
                    .boxed()
            } else {
                middle.boxed()
            }
        });

        let message_content = message_content::with_context(
            &message.inner.content,
            &[],
            formatter.server,
            formatter.registry,
            formatter.chantypes,
            formatter.casemapping,
            self.theme,
            move |_| Message::Link(moved_link.clone()),
            Message::OpenUrl,
            Some((link, true)),
            message_style,
            message_font_style,
            Some(|color: Color| -> Color {
                if let Some(dimmed) = dimmed {
                    dimmed.transform_color(
                        color,
                        formatter.theme.styles().buffer.background,
                    )
                } else {
                    color
                }
            }),
            move |link| {
                formatter.link_entries(message, link, channels_context, true)
            },
            move |link, entry, length| {
                entry
                    .view(
                        formatter.link_context(message, link, channels_context),
                        length,
                        formatter.config,
                        formatter.theme,
                        false,
                    )
                    .map(Message::ContextMenu)
                    .boxed()
            },
            None,
            self.config,
            focused_component.and_then(FocusedComponent::fragment_index),
            None,
        );

        (middle, container(message_content).boxed(), vec![])
    }

    fn content_on_new_line(&self, message: &message::MessageDisplay) -> bool {
        matches!(message.inner.source, message::Source::User(_))
            && matches!(
                self.config.buffer.nickname.alignment,
                buffer::Alignment::Top
            )
    }

    fn link_entries<'b>(
        &'b self,
        message: &'b message::MessageDisplay,
        link: &'b message::Link,
        channels_context: &'b dyn context_menu::ChannelsContext,
        include_message_entries: bool,
    ) -> Vec<context_menu::Entry> {
        let mut entries = context_menu::Entry::link_list(
            link,
            Some(|user| {
                let user_in_channel =
                    self.target.users().and_then(|users| users.resolve(user));

                context_menu::Entry::user_list(
                    self.target.is_channel(),
                    user_in_channel,
                    self.target.our_user(),
                    self.config.file_transfer.enabled,
                    context_menu::has_user_metadata(
                        user,
                        self.registry,
                        self.config,
                    ),
                    None,
                    message.inner.is_rerouted(),
                )
            }),
            Some(|url| {
                context_menu::Entry::url_list(
                    self.preview_hidden_for_url(&message.inner, url),
                )
            }),
            Some(|server, channel| {
                channels_context.channel_entries(server, channel)
            }),
        );

        if include_message_entries {
            if !entries.is_empty() {
                entries.push(context_menu::Entry::HorizontalRule);
            }

            entries.extend(self.message_entries(message));
        }

        entries
    }

    fn link_context<'b>(
        &'b self,
        message: &'b message::MessageDisplay,
        link: &'b message::Link,
        channels_context: &'b dyn context_menu::ChannelsContext,
    ) -> Option<Context<'b>> {
        Context::link(
            link,
            Some(&message.inner),
            Some(|user| {
                let current_user =
                    self.target.users().and_then(|users| users.resolve(user));

                UserContext {
                    server: self.server,
                    prefix: self.prefix,
                    channel: self.target.channel(),
                    registry: self.registry,
                    avatar: context_menu::user_avatar(
                        user,
                        self.registry,
                        self.previews.collection(),
                        self.config.metadata.avatar_size(),
                    ),
                    user,
                    current_user,
                    relayed_by: None,
                    message: Some(&message.inner),
                }
            }),
            Some(|url| UrlContext {
                url,
                message: Some(&message.inner),
            }),
            Some(|server, channel| {
                channels_context.channel_context(server, channel, Some(message))
            }),
        )
    }

    fn message_entries<'b>(
        &'b self,
        message: &'b message::MessageDisplay,
    ) -> Vec<context_menu::Entry> {
        context_menu::Entry::message_list(
            message.inner.redaction.is_some(),
            message.redaction_expanded(&self.config.buffer.redaction),
            self.can_send_reactions && message.inner.id.is_some(),
            self.can_redact_message(message) && message.inner.id.is_some(),
            self.can_send_replies
                && message.inner.id.is_some()
                && message.inner.rerouted_from.is_none(),
        )
    }
}

impl<'a> LayoutMessage<'a> for ChannelQueryLayout<'a> {
    fn bubble_side(
        &self,
        message: &message::MessageDisplay,
    ) -> Option<bubble::Side> {
        if self.config.buffer.message_layout != MessageLayout::Bubbles {
            return None;
        }

        let message::Source::User(user) = &message.inner.source else {
            return None;
        };

        let is_own = message.inner.is_ours()
            || self
                .our_nick
                .is_some_and(|our_nick| our_nick == user.nickname());

        Some(if is_own {
            bubble::Side::Own
        } else {
            bubble::Side::Other
        })
    }

    fn format(
        &self,
        message: &'a message::MessageDisplay,
        right_alignment_widths: Option<RightAlignmentWidths>,
        hide_timestamp: bool,
        hide_nickname: bool,
        visible_for_source: Option<
            &impl Fn(&Preview, &message::Source) -> bool,
        >,
        visible_url_messages: &HashMap<history::Id, Vec<url::Url>>,
        hovered_preview: Option<(history::Id, usize)>,
        hovered_reply: Option<history::Id>,
        channels_context: &'a dyn context_menu::ChannelsContext,
        focused_component: Option<&FocusedComponent>,
        focus_menu: Option<&'a FocusMenu>,
    ) -> Option<Element<'a, Message>> {
        let bubble_side = self.bubble_side(message);
        // Bubbles have no columns to align
        let right_alignment_widths =
            right_alignment_widths.filter(|_| bubble_side.is_none());

        let mut prefixes: Option<Element<_>> = self.format_prefixes(message);

        if let Some(right_alignment_widths) = right_alignment_widths {
            prefixes = Some(prefixes.map_or_else(
                || Space::new().width(right_alignment_widths.prefixes).boxed(),
                |prefixes| {
                    container(prefixes)
                        .width(right_alignment_widths.prefixes)
                        .boxed()
                },
            ));
        }

        let mut timestamp: Option<Element<_>> = if bubble_side.is_some() {
            // Shown once per group of bubbles, like the nickname
            (!hide_nickname)
                .then(|| self.format_timestamp(message, false))
                .flatten()
        } else {
            self.format_timestamp(message, hide_timestamp)
        };

        if let Some(right_alignment_widths) = right_alignment_widths {
            timestamp = Some(timestamp.map_or_else(
                || Space::new().width(right_alignment_widths.timestamp).boxed(),
                |timestamp| {
                    container(timestamp)
                        .width(right_alignment_widths.timestamp)
                        .boxed()
                },
            ));
        }

        let left_is_hidden = prefixes.is_none() && hide_timestamp;

        let right_alignment_middle_width = right_alignment_widths
            .map(|right_alignment_widths| right_alignment_widths.middle);

        let (
            message_has_urls,
            enumerated_previews,
            hidden_fragments,
            is_visible_url_message,
        ) = if self.previews_enabled(&message.inner)
            && let message::Content::Fragments(fragments) =
                &message.inner.content
        {
            let urls = eligible_preview_urls(
                fragments,
                &message.inner.hidden_urls,
                self.config.preview.max_per_message,
            );

            if !urls.is_empty() {
                let is_visible_url_message =
                    visible_url_messages.contains_key(message.history_id());

                let enumerated_urls = urls
                    .into_iter()
                    .enumerate()
                    .map(|(url_index, (fragment_index, url))| {
                        if let Some(preview::State::Loaded(preview)) =
                            self.previews.get(url)
                            && visible_for_source.is_none_or(
                                |visible_for_source| {
                                    visible_for_source(
                                        preview,
                                        &message.inner.source,
                                    )
                                },
                            )
                        {
                            (fragment_index, url_index, url, Some(preview))
                        } else {
                            (fragment_index, url_index, url, None)
                        }
                    })
                    .collect::<Vec<_>>();

                let loaded_previews: Vec<(usize, &Preview)> = enumerated_urls
                    .iter()
                    .filter_map(|(fragment_index, _, _, preview)| {
                        preview.map(|p| (*fragment_index, p))
                    })
                    .collect();

                let hidden_fragments = compute_hidden_fragments(
                    fragments,
                    &loaded_previews,
                    self.config,
                );

                (
                    true,
                    enumerated_urls
                        .into_iter()
                        .map(|(_, url_index, url, preview)| {
                            (url_index, url, preview)
                        })
                        .collect(),
                    hidden_fragments,
                    is_visible_url_message,
                )
            } else {
                (false, vec![], vec![], false)
            }
        } else {
            (false, vec![], vec![], false)
        };

        let reply_nick_to_strip = self.reply_nick_to_strip(message);

        let (middle, content, after_content): (
            Option<Element<'a, Message>>,
            Element<'a, Message>,
            Vec<Element<'a, Message>>,
        ) = match &message.inner.source {
            message::Source::User(user) => Some(self.format_user_message(
                message,
                &hidden_fragments,
                right_alignment_middle_width,
                user,
                hide_nickname,
                reply_nick_to_strip,
                channels_context,
                focused_component,
                bubble_side.is_some(),
            )),
            message::Source::Server(server_message) => {
                Some(self.format_server_message(
                    message,
                    &hidden_fragments,
                    right_alignment_middle_width,
                    server_message.as_ref(),
                    channels_context,
                ))
            }
            message::Source::Action(_) => {
                let not_sent_row = self.not_sent_row(&message.inner);

                let dimmed =
                    not_sent_row.is_some().then_some(Dimmed::new(None));
                let dimmed_background_tuple = dimmed.map(|dimmed| {
                    (dimmed, self.theme.styles().buffer.background)
                });

                let formatter = *self;

                let message_style = move |message_theme: &Theme| {
                    theme::selectable_text::dimmed(
                        theme::selectable_text::action(message_theme),
                        message_theme,
                        dimmed_background_tuple,
                    )
                };

                let color_transformation = dimmed.map(|dimmed| {
                    move |color: Color| -> Color {
                        dimmed.transform_color(
                            color,
                            formatter.theme.styles().buffer.background,
                        )
                    }
                });

                let marker = message_marker(
                    Marker::Dot,
                    right_alignment_middle_width,
                    self.config,
                    message_style,
                    None,
                );

                let message_content = message_content::with_context(
                    &message.inner.content,
                    &hidden_fragments,
                    formatter.server,
                    formatter.registry,
                    formatter.chantypes,
                    formatter.casemapping,
                    formatter.theme,
                    Message::Link,
                    Message::OpenUrl,
                    None,
                    message_style,
                    theme::font_style::action,
                    color_transformation,
                    move |link| {
                        formatter.link_entries(
                            message,
                            link,
                            channels_context,
                            true,
                        )
                    },
                    move |link, entry, length| {
                        entry
                            .view(
                                formatter.link_context(
                                    message,
                                    link,
                                    channels_context,
                                ),
                                length,
                                formatter.config,
                                formatter.theme,
                                false,
                            )
                            .map(Message::ContextMenu)
                            .boxed()
                    },
                    None,
                    formatter.config,
                    focused_component
                        .and_then(FocusedComponent::fragment_index),
                    Some(
                        formatter
                            .config
                            .buffer
                            .nickname
                            .exclude_set(formatter.casemapping),
                    ),
                );

                let after_content = self
                    .reaction_row(&message.inner)
                    .into_iter()
                    .chain(not_sent_row);

                Some((Some(marker), message_content, after_content.collect()))
            }
            message::Source::Internal(message::source::Internal::Status(
                status,
            )) => {
                let message_style = move |message_theme: &Theme| {
                    theme::selectable_text::status(message_theme, *status)
                };
                let message_font_style = move |message_theme: &Theme| {
                    theme::font_style::status(message_theme, *status)
                };

                let marker = message_marker(
                    Marker::Dot,
                    right_alignment_middle_width,
                    self.config,
                    message_style,
                    None,
                );

                let message = message_content(
                    &message.inner.content,
                    &[],
                    self.server,
                    self.registry,
                    self.chantypes,
                    self.casemapping,
                    self.theme,
                    Message::Link,
                    Message::OpenUrl,
                    None,
                    message_style,
                    message_font_style,
                    Option::<fn(Color) -> Color>::None,
                    None,
                    self.config,
                    None,
                );

                Some((Some(marker), message, vec![]))
            }
            message::Source::Internal(message::source::Internal::Logs(_)) => {
                None
            }
            message::Source::Internal(
                message::source::Internal::Condensed(_),
            ) => (!message.inner.text().is_empty()).then_some(
                self.format_condensed_message(
                    message,
                    right_alignment_middle_width,
                    hide_timestamp,
                    focused_component,
                    channels_context,
                ),
            ),
        }?;

        let content = context_menu::message(
            content,
            message,
            self.can_send_replies,
            self.can_send_reactions,
            self.can_redact_message(message),
            self.config,
            self.theme,
        );

        let middle = if focused_component.is_some_and(|focused_component| {
            matches!(focused_component, FocusedComponent::User)
        }) && let Some(focus_menu) = focus_menu
        {
            middle.map(|middle| {
                self.anchor_focus_menu(
                    middle,
                    focus_menu,
                    message,
                    channels_context,
                )
            })
        } else {
            middle
        };

        let middle_is_some = middle.is_some();

        let show_message_content = if hidden_fragments.is_empty() {
            true
        } else if let message::Content::Fragments(fragments) =
            &message.inner.content
        {
            fragments.iter().enumerate().any(|(index, fragment)| {
                !hidden_fragments.contains(&index)
                    && !fragment.as_str().trim_end().is_empty()
            })
        } else {
            true
        };

        let stacked = |children: Vec<Element<'a, Message>>, spacing: f32| {
            if bubble_side.is_some() {
                bubble::stack(children, spacing)
            } else {
                Column::with_children(children).spacing(spacing).boxed()
            }
        };

        // Everything but the content of the message. In a bubble that's a
        // header, shown for the first message in a group of another user. The
        // timestamp is at the right edge of the header, or of the content for
        // our own messages.
        let (row, content) = if let Some(side) = bubble_side {
            let content = show_message_content.then_some(content);
            let show_nickname = side == bubble::Side::Other && !hide_nickname;

            if show_nickname {
                let header = row![prefixes, middle].boxed();

                (
                    Some(match timestamp {
                        Some(timestamp) => {
                            bubble::with_trailing(header, timestamp)
                        }
                        None => header,
                    }),
                    content,
                )
            } else {
                let content = match (prefixes, content) {
                    (Some(prefixes), Some(content)) => {
                        Some(bubble::stack(vec![prefixes, content], 0.0))
                    }
                    (prefixes, content) => prefixes.or(content),
                };

                let content = match timestamp {
                    Some(timestamp) => Some(bubble::with_trailing(
                        content.unwrap_or_else(|| Space::new().boxed()),
                        timestamp,
                    )),
                    None => content,
                };

                (None, content)
            }
        } else {
            let row = row![
                prefixes,
                timestamp,
                if left_is_hidden {
                    let width = font::width_from_str(" ", &self.config.font);

                    Element::from(Space::new().width(width).boxed())
                } else {
                    Element::from(selectable_text(" ").boxed())
                },
                middle,
                middle_is_some.then_some(selectable_text(" ")),
            ];

            (Some(row.boxed()), show_message_content.then_some(content))
        };

        let content = if message_has_urls {
            let mut children = content.into_iter().collect::<Vec<_>>();

            // If the URL is hidden, we show focus on the preview widget, o
            // otherwise we focus the fragment.
            let focused_fragment_index =
                focused_component.and_then(FocusedComponent::fragment_index);

            let focused_preview_url = focused_fragment_index
                .filter(|index| hidden_fragments.contains(index))
                .and_then(|index| match &message.inner.content {
                    message::Content::Fragments(fragments) => {
                        fragments.get(index).and_then(message::Fragment::url)
                    }
                    _ => None,
                });

            for (index, url, preview) in &enumerated_previews {
                if let Some(preview) = preview {
                    let is_hovered = hovered_preview.is_some_and(
                        |(hovered_history_id, hovered_index)| {
                            hovered_history_id == *message.history_id()
                                && hovered_index == *index
                        },
                    );

                    let selected = focused_preview_url == Some(*url);

                    children.push(self.preview_row(
                        message, preview, url, *index, is_hovered, selected,
                    ));
                }
            }

            let column = stacked(children, 2.0);

            if is_visible_url_message {
                notify_visibility(
                    column,
                    2000.0,
                    notify_visibility::When::Disjoint,
                    *message.history_id(),
                    Message::ExitingViewport(*message.history_id()),
                )
            } else {
                notify_visibility(
                    column,
                    1000.0,
                    notify_visibility::When::Intersecting,
                    *message.history_id(),
                    Message::EnteringViewport(
                        *message.history_id(),
                        enumerated_previews
                            .into_iter()
                            .map(|(_, url, _)| url)
                            .cloned()
                            .collect(),
                    ),
                )
            }
            .boxed()
        } else {
            content.unwrap_or_else(|| Space::new().boxed())
        };

        let content = if after_content.is_empty() {
            content
        } else {
            stacked(iter::once(content).chain(after_content).collect(), 0.0)
        };

        let content = if focused_component.is_none_or(|focused_component| {
            matches!(focused_component, FocusedComponent::Link { .. })
        }) && let Some(focus_menu) = focus_menu
        {
            self.anchor_focus_menu(
                content,
                focus_menu,
                message,
                channels_context,
            )
        } else {
            content
        };

        let message_element = if bubble_side.is_some() {
            stacked(row.into_iter().chain([content]).collect(), 0.0)
        } else if self.content_on_new_line(message) {
            container(column![row, content]).boxed()
        } else {
            container(row![row, content]).boxed()
        };

        // Reply previews of bubbled messages are rendered above the
        // bubble instead, see reply_row and scroll_view.
        let message_element = if bubble_side.is_none()
            && let Some(reply_row) = self.reply_line(
                message,
                right_alignment_middle_width,
                hovered_reply,
                None,
            ) {
            stacked(vec![reply_row, message_element], 0.0)
        } else {
            message_element
        };

        Some(message_element)
    }

    fn reply_row(
        &self,
        message: &'a message::MessageDisplay,
        side: bubble::Side,
        hovered_reply: Option<history::Id>,
    ) -> Option<Element<'a, Message>> {
        self.reply_line(message, None, hovered_reply, Some(side))
    }

    fn reactions_row(
        &self,
        message: &'a message::MessageDisplay,
    ) -> Option<Element<'a, Message>> {
        self.reaction_row(&message.inner)
    }
}

impl<'a> ChannelQueryLayout<'a> {
    fn reply_preview_urls(
        &self,
        message: &message::MessageDisplay,
    ) -> Vec<url::Url> {
        if !self.config.buffer.reply.tooltip.enabled {
            return vec![];
        }
        let Some(reply_preview) = &message.reply_preview else {
            return vec![];
        };
        if reply_preview.blocked {
            return vec![];
        }
        let message::Content::Fragments(fragments) = &reply_preview.content
        else {
            return vec![];
        };
        fragments
            .iter()
            .filter_map(message::Fragment::url)
            .filter(|url| self.config.preview.is_enabled(url.as_str()))
            .take(self.config.preview.max_per_message)
            .filter(|url| !reply_preview.hidden_urls.contains(*url))
            .cloned()
            .collect()
    }

    /// Generates the reply line element to be used in buffers: `┌── ↩ alice: hi bob`.
    /// In bubble mode (`bubble_side`) the connector arm has no timestamp
    /// indent and mirrors to the bubble's side, so it drops into the
    /// bubble's near corner.
    fn reply_line(
        &self,
        message: &'a message::MessageDisplay,
        right_aligned_width: Option<f32>,
        hovered_reply: Option<history::Id>,
        bubble_side: Option<bubble::Side>,
    ) -> Option<Element<'a, Message>> {
        message.inner.reply_to.as_ref()?;

        if !self.config.buffer.reply.enabled {
            return None;
        }

        let text_size =
            self.config.font.size.map_or(theme::TEXT_SIZE, f32::from);
        let preview_text_size = text_size * 0.85;
        let show_reply_icon = self.config.buffer.reply.show_icon;

        let mut hover_tooltip: Option<Element<'_, _>> = None;

        let preview: Element<'_, _> = if let Some(reply_preview) =
            &message.reply_preview
        {
            let data::message::ReplyPreview {
                user,
                content: reply_content,
                hidden_urls: reply_hidden_urls,
                in_reply_to,
                redaction: reply_redaction,
                blocked: reply_blocked,
                is_action: reply_is_action,
                ..
            } = reply_preview;

            let nick_info: Option<(&User, bool, UserDisplay)> =
                if let Some(user) = user {
                    let is_our_nick =
                        self.our_nick.is_some_and(|our| our == user.nickname())
                            && !message.inner.is_ours();

                    let user = self
                        .target
                        .users()
                        .and_then(|users| users.resolve(user))
                        .unwrap_or(user);

                    let highlight = is_our_nick
                        && self.config.highlights.nickname.is_target_included(
                            message.inner.user(),
                            self.target.as_targetref(),
                            self.server,
                            self.casemapping,
                        );

                    let display = UserDisplay::new(
                        user,
                        self.config.buffer.nickname.show_access_levels,
                        self.config.buffer.nickname.show_bot_icon,
                        false,
                        self.registry,
                        &self.config.display.nickname,
                        self.config.buffer.nickname.truncate,
                        self.config.display.truncation_character,
                        Some(&self.config.buffer.nickname.brackets),
                        false,
                    );

                    Some((user, highlight, display))
                } else {
                    None
                };

            hover_tooltip = (self.config.buffer.reply.tooltip.enabled
                && !reply_blocked
                && hovered_reply != Some(reply_preview.history_id))
            .then(|| {
                let tooltip_nick = (!reply_is_action)
                    .then(|| {
                        nick_info.as_ref().map(|(user, _, display)| {
                            display.clone().into_element(
                                user,
                                false,
                                false,
                                None,
                                None,
                                false,
                                false,
                                false,
                                self.theme,
                                self.config,
                            )
                        })
                    })
                    .flatten();
                self.reply_hover_tooltip(
                    reply_preview.time,
                    tooltip_nick,
                    reply_content,
                    reply_hidden_urls,
                    in_reply_to.as_deref(),
                    reply_redaction.as_ref(),
                    *reply_blocked,
                    *reply_is_action,
                )
            });

            let highlight = nick_info.as_ref().is_some_and(|(_, h, _)| *h);
            reply_preview_content(
                Some(reply_preview),
                highlight,
                show_reply_icon,
                preview_text_size,
                self.target.users(),
                self.registry,
                self.config,
                self.theme,
            )
        } else {
            reply_preview_content(
                None,
                false,
                show_reply_icon,
                preview_text_size,
                self.target.users(),
                self.registry,
                self.config,
                self.theme,
            )
        };

        let arm: Option<Element<'_, _>> = match bubble_side {
            None => {
                let timestamp_width = self
                    .config
                    .buffer
                    .format_timestamp(&message.time().utc)
                    .map_or(0.0, |timestamp| {
                        font::width_from_str(&timestamp, &self.config.font)
                    });
                let elbow_width = font::width_from_str("┌", &self.config.font);

                // right-aligned: fixed short arm offset to content column.
                // left-aligned / top-aligned: arm spans from timestamp midpoint to its edge.
                let (indent_width, arm_width) = if let Some(nick_col_width) =
                    right_aligned_width
                {
                    let arm_width =
                        font::width_from_str("──", &self.config.font);

                    (
                        (timestamp_width + nick_col_width - arm_width).max(0.0),
                        arm_width,
                    )
                } else {
                    let indent_width = timestamp_width / 2.0;
                    (
                        indent_width,
                        (timestamp_width - indent_width - elbow_width).max(0.0),
                    )
                };
                let connector_width = elbow_width + arm_width;
                let connector_height = text_size;
                let arm: Element<'_, _> = row![
                    Space::new().width(indent_width),
                    stack![
                        container(
                            rule::vertical(1).style(theme::rule::timestamp)
                        )
                        .padding(padding::top(connector_height / 2.0))
                        .width(connector_width)
                        .height(connector_height),
                        container(
                            rule::horizontal(1).style(theme::rule::timestamp)
                        )
                        .width(connector_width)
                        .height(connector_height)
                        .align_y(alignment::Vertical::Center),
                    ]
                    .width(connector_width)
                    .height(connector_height),
                ]
                .spacing(0)
                .align_y(iced::Alignment::Center)
                .boxed();

                Some(arm)
            }
            Some(side) => {
                // Bubble mode: the connector drops from the preview down
                // into the bubble's near corner — left elbow for foreign
                // bubbles, mirrored right elbow for own ones. No
                // timestamp indent, bubbles have no columns. Built as a
                // plain row so the hook always sits on the bubble side
                // of the preview, regardless of overlay semantics.
                let line = container(
                    rule::horizontal(1).style(theme::rule::timestamp),
                )
                .width(font::width_from_str("──", &self.config.font))
                .height(text_size)
                .align_y(alignment::Vertical::Top);
                let hook =
                    container(rule::vertical(1).style(theme::rule::timestamp))
                        // Extends below the preview by the stack spacing,
                        // so the hook touches the bubble's top edge.
                        .height(text_size + bubble::SPACING);

                // Shift the hook inward from the bubble's corner, so it
                // looks like it emerges from the bubble's top edge.
                let hook_inset = 12.0;
                let arm: Element<'_, _> = match side {
                    bubble::Side::Other => {
                        row![Space::new().width(hook_inset), hook, line].boxed()
                    }
                    bubble::Side::Own => {
                        row![line, hook, Space::new().width(hook_inset)].boxed()
                    }
                };

                Some(arm)
            }
        };

        let delay = iced::time::Duration::from_millis(
            self.config.buffer.reply.tooltip.delay,
        );
        let reply_urls = self.reply_preview_urls(message);

        let interactive: Element<'_, _> =
            if let (Some(reply_preview), Some(channel)) =
                (&message.reply_preview, self.target.channel())
            {
                let server = self.server.clone();
                let channel = channel.clone();
                let history_id = reply_preview.history_id;
                let time = reply_preview.time;
                button(preview)
                    .style(theme::button::reply_preview)
                    .padding(0)
                    .on_press(Message::Link(message::Link::GoToMessage(
                        buffer::Upstream::Channel(server, channel),
                        message::MessageLink::Message(history_id, time),
                        None, // Currently unimportant, since the buffer will always be already open
                    )))
                    .boxed()
            } else {
                // not interactive — use a container to preserve muted colors
                container(preview)
                    .style(|theme: &Theme| container::Style {
                        text_color: Some(theme.styles().text.secondary.color),
                        ..Default::default()
                    })
                    .boxed()
            };

        let interactive: Element<'_, _> = if let Some(tooltip) = hover_tooltip {
            iced::widget::tooltip(
                interactive,
                container(tooltip).padding(
                    iced::Padding::new(0.0).bottom(2.0).top(2.0).right(2.0),
                ),
            )
            .position(tooltip::Position::Auto {
                preference: Side::TopLeft,
            })
            .snap_within_viewport(true)
            .delay(delay)
            .boxed()
        } else {
            interactive
        };

        let interactive: Element<'_, _> = if let Some(reply_preview) =
            &message.reply_preview
        {
            mouse_area(interactive)
                .on_enter(Message::ReplyPreviewHovered(
                    *message.history_id(),
                    reply_preview.history_id,
                    reply_urls,
                ))
                .on_exit(Message::ReplyPreviewUnhovered(*message.history_id()))
                .boxed()
        } else {
            interactive
        };

        let element: Element<'_, _> = match (arm, bubble_side) {
            // Own replies: preview text first, connector drops into the
            // bubble's top right corner.
            (Some(arm), Some(bubble::Side::Own)) => row![interactive, arm]
                .spacing(font::width_from_str(" ", &self.config.font))
                .align_y(iced::Alignment::Center)
                .boxed(),
            (Some(arm), _) => row![arm, interactive]
                .spacing(font::width_from_str(" ", &self.config.font))
                .align_y(iced::Alignment::Center)
                .boxed(),
            (None, _) => interactive,
        };

        Some(element)
    }

    /// Generates the hover preview for a reply
    fn reply_hover_tooltip(
        &self,
        time: message::Time,
        nick: Option<Element<'a, Message>>,
        reply: &'a message::Content,
        hidden_urls: &'a HashSet<url::Url>,
        in_reply_to: Option<&'a message::ReplyPreview>,
        redaction: Option<&'a data::redaction::Redaction>,
        is_blocked: bool,
        is_action: bool,
    ) -> Element<'a, Message> {
        let text_size =
            self.config.font.size.map_or(theme::TEXT_SIZE, f32::from);
        let preview_text_size = text_size * 0.85;

        let is_muted = redaction.is_some() || is_blocked;
        let dimmed = is_muted.then_some(Dimmed::new(None));
        let bg = self.theme.styles().buffer.background;
        let dimmed_bg = dimmed.map(|d| (d, bg));
        let dimmed_style = move |t: &Theme| {
            theme::selectable_text::dimmed(
                theme::selectable_text::default(t),
                t,
                dimmed_bg,
            )
        };

        let use_dimmed_display = redaction.is_some()
            && self.config.buffer.redaction.display
                == data::config::buffer::redaction::Display::Dimmed;

        let (loaded, hidden_fragments) =
            if let message::Content::Fragments(fragments) = reply {
                let loaded: Vec<(usize, &Preview)> = fragments
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, f)| f.url().map(|url| (idx, url)))
                    .filter(|(_, url)| {
                        self.config.preview.is_enabled(url.as_str())
                    })
                    .take(self.config.preview.max_per_message)
                    .filter(|(_, url)| !hidden_urls.contains(*url))
                    .filter_map(|(fragment_idx, url)| {
                        match self.previews.get(url) {
                            Some(preview::State::Loaded(p)) => {
                                Some((fragment_idx, p as &Preview))
                            }
                            _ => None,
                        }
                    })
                    .collect();

                let hidden =
                    compute_hidden_fragments(fragments, &loaded, self.config);

                (loaded, hidden)
            } else {
                (vec![], vec![])
            };

        let (tooltip_content, show_previews): (Element<_>, bool) = if let Some(
            redaction,
        ) =
            redaction.filter(|_| !use_dimmed_display)
        {
            (
                selectable_text(redaction.message())
                    .style(dimmed_style)
                    .boxed(),
                false,
            )
        } else {
            let content_style = move |t: &Theme| {
                theme::selectable_text::dimmed(
                    if is_action {
                        theme::selectable_text::action(t)
                    } else {
                        theme::selectable_text::default(t)
                    },
                    t,
                    dimmed_bg,
                )
            };
            let tooltip_nick =
                self.config.buffer.reply.hide_redundant_nicks.then(|| {
                    in_reply_to
                        .and_then(|p| p.user.as_ref())
                        .map(|u| u.nickname().as_str().to_owned())
                });
            let tooltip_nick = tooltip_nick.flatten();
            let max_chars = self.config.buffer.reply.tooltip.max_chars;
            let preview = strip_leading_nick_from_preview(
                reply.preview_text(),
                tooltip_nick.as_deref(),
            );
            let truncated = (max_chars > 0
                && preview.chars().count() > max_chars)
                .then(|| {
                    preview
                        .chars()
                        .take(max_chars)
                        .chain(std::iter::once('…'))
                        .collect::<String>()
                });

            if let Some(truncated) = truncated {
                (
                    selectable_text(truncated).style(content_style).boxed(),
                    false,
                )
            } else {
                (
                    message_content(
                        reply,
                        &hidden_fragments,
                        self.server,
                        self.registry,
                        self.chantypes,
                        self.casemapping,
                        self.theme,
                        Message::Link,
                        Message::OpenUrl,
                        None,
                        content_style,
                        if is_action {
                            theme::font_style::action
                        } else {
                            theme::font_style::primary
                        },
                        dimmed.map(|d| {
                            move |color: Color| d.transform_color(color, bg)
                        }),
                        tooltip_nick.as_deref(),
                        self.config,
                        Some(
                            self.config
                                .buffer
                                .nickname
                                .exclude_set(self.casemapping),
                        ),
                    ),
                    true,
                )
            }
        };

        let show_message_content = if hidden_fragments.is_empty() {
            true
        } else if let message::Content::Fragments(fragments) = reply {
            fragments.iter().enumerate().any(|(index, fragment)| {
                !hidden_fragments.contains(&index)
                    && !fragment.as_str().trim_end().is_empty()
            })
        } else {
            true
        };

        let mut content_col =
            column![show_message_content.then_some(tooltip_content)].spacing(4);

        if show_previews {
            for (_, preview) in &loaded {
                let el =
                    preview_content(preview, self.config, self.theme, None);
                let el: Element<_> = match preview {
                    data::Preview::Card(..) => button(el)
                        .style(|theme, _| {
                            theme::button::preview_card(
                                theme,
                                // force active state so we don't get the fallback disabled state
                                // which is unstyled
                                iced::widget::button::Status::Active,
                            )
                        })
                        .boxed(),
                    data::Preview::Image(..) => {
                        container(el).height(Fit.max(200)).boxed()
                    }
                };
                content_col = content_col.push(el);
            }
        }

        let in_reply_to_row: Option<Element<_>> = in_reply_to.map(|nested| {
            reply_preview_content(
                Some(nested),
                false,
                true,
                preview_text_size,
                self.target.users(),
                self.registry,
                self.config,
                self.theme,
            )
        });

        let action_marker: Option<Element<_>> = is_action.then(|| {
            message_marker(
                Marker::Dot,
                None,
                self.config,
                theme::selectable_text::action,
                None::<Message>,
            )
        });

        let body = row![
            self.config.buffer.format_timestamp(&time.utc).map(
                |timestamp| -> Element<_> {
                    text(timestamp).style(theme::text::timestamp).boxed()
                }
            ),
            action_marker,
            nick,
            content_col.boxed()
        ]
        .spacing(font::width_from_str(" ", &self.config.font))
        .boxed();

        let outer_col = column![in_reply_to_row, body].spacing(4);

        container(outer_col)
            .style(theme::container::hover_preview_tooltip)
            .padding(8)
            .width(Fit.max(self.config.buffer.reply.tooltip.max_width))
            .boxed()
    }
}

fn eligible_preview_urls<'a>(
    fragments: &'a [message::Fragment],
    hidden_urls: &HashSet<url::Url>,
    max_per_message: usize,
) -> Vec<(usize, &'a url::Url)> {
    fragments
        .iter()
        .enumerate()
        .filter_map(|(index, fragment)| fragment.url().map(|url| (index, url)))
        .take(max_per_message)
        .filter(|(_, url)| !hidden_urls.contains(*url))
        .collect()
}

// Determines which fragment indices should have their URL text hidden
fn compute_hidden_fragments(
    fragments: &[message::Fragment],
    loaded_previews: &[(usize, &Preview)],
    config: &data::Config,
) -> Vec<usize> {
    let mut hidden = vec![];
    let mut is_trailing = true;

    for (fragment_index, preview) in loaded_previews.iter().rev() {
        if is_trailing {
            let trailing: Vec<_> = fragments
                .iter()
                .enumerate()
                .skip(fragment_index.saturating_add(1))
                .collect();
            is_trailing = trailing.is_empty()
                || trailing.iter().all(|(index, fragment)| {
                    hidden.contains(index)
                        || fragment.as_str().trim_end().is_empty()
                });
        }

        match config.preview.hide_url_when(preview) {
            HideUrlCondition::ContainsOnlyUrl => {
                if fragments.len() == 1 {
                    hidden.push(*fragment_index);
                }
            }
            HideUrlCondition::Trailing => {
                if is_trailing {
                    hidden.push(*fragment_index);
                }
            }
            HideUrlCondition::Never => (),
        }
    }

    hidden
}

fn strip_leading_nick_from_preview(text: String, nick: Option<&str>) -> String {
    let Some(nick) = nick else { return text };
    message_content::strip_leading_nick(&text, nick)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or(text)
}

fn open_in_browser_action<'a>(
    base: Element<'a, Message>,
    url: &url::Url,
    opens_preview_modal: bool,
) -> Element<'a, Message> {
    let on_press = Message::OpenUrl(url.to_string());

    decorate(base)
        .update(
            move |state: &mut keyboard::Modifiers,
                  inner: &mut Element<'a, Message>,
                  tree: &mut Tree,
                  event: &Event,
                  layout: Layout,
                  cursor: mouse::Cursor,
                  renderer: &Renderer,
                  shell: &mut Shell<'_, Message>,
                  viewport: &Rectangle| {
                match event {
                    Event::Keyboard(keyboard::Event::ModifiersChanged(
                        modifiers,
                    )) => {
                        *state = *modifiers;
                    }
                    Event::Mouse(mouse::Event::ButtonPressed {
                        button,
                        modifiers,
                    }) if cursor.is_over(layout.bounds())
                        && message_content::opens_in_browser(
                            *button, *modifiers,
                        ) =>
                    {
                        shell.publish(on_press.clone());
                        shell.capture_event();
                        return;
                    }
                    _ => {}
                }

                inner.update(
                    tree, event, layout, cursor, renderer, shell, viewport,
                );
            },
        )
        // HERE BE DRAGONS
        // cursor modifiers are not pretty in iced :-(
        .mouse_interaction(
            move |state: &keyboard::Modifiers,
                  inner: &Element<'a, Message>,
                  tree: &Tree,
                  layout: Layout,
                  cursor: mouse::Cursor,
                  viewport: &Rectangle,
                  renderer: &Renderer| {
                if message_content::is_open_in_browser_modifier(*state)
                    && cursor.is_over(layout.bounds())
                {
                    mouse::Interaction::Pointer
                } else if opens_preview_modal {
                    // pointer is reserved for clicks that open the browser
                    mouse::Interaction::None
                } else {
                    inner.mouse_interaction(
                        tree, layout, cursor, viewport, renderer,
                    )
                }
            },
        )
        .boxed()
}
