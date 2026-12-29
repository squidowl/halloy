use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{convert, slice};

use data::buffer::{self, BuffersContext, Upstream};
use data::capabilities::{
    MultilineBatchKind, MultilineLimits, multiline_concat_lines,
};
use data::client::{self, ClientsContext};
use data::config::buffer::mentions;
use data::config::buffer::text_input::{
    AutoFormat, KeyBindings, MAX_LINES_DEFAULT,
};
use data::dashboard::BufferAction;
use data::history::filter::FilterChain;
use data::history::{self, model, storage};
use data::input::{self, CodeFence, RawInput};
use data::isupport::CaseMap;
use data::message::UserLookup;
use data::rate_limit::TokenPriority;
use data::server::Server;
use data::target::{self, Target};
use data::user::{ChannelUsers, Nick};
use data::{Config, User, command, message, metadata, shortcut};
use iced::Length::Fit;
use iced::advanced::widget::{self, Tree};
use iced::advanced::{Layout, Shell, Widget as _, mouse};
use iced::keyboard::{Key, key};
use iced::widget::text::{self, Wrapping};
use iced::widget::{
    Space, button, center, column, container, mouse_area, operation, row, rule,
    text_editor,
};
use iced::{
    Alignment, Length, Task, Widget, clipboard, event, keyboard, padding,
};
use itertools::Itertools;
use jiff::SignedDuration;
use tokio::time;
use unicode_segmentation::UnicodeSegmentation;

use self::completion::Completion;
use self::composer::Composer;
use self::exec::run as execute_shell_command;
use super::message_focus::{FocusDirection, focus_outline_when};
use crate::widget::key_press::is_numpad;
use crate::widget::user_display::UserDisplay;
use crate::widget::{
    Element, Renderer, Row, Text, anchored_overlay, context_menu, decorate,
    double_pass, reply_preview_content, text, text_editor_key_bindings,
    tooltip,
};
use crate::{Theme, font, theme};

mod completion;
mod composer;
mod exec;
mod spans;

const TYPING_REFRESH_INTERVAL: Duration = Duration::from_secs(4);
const MENTION_DEBOUNCE: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusAction {
    Redact,
    Reply,
    CopyText,
    OpenReactionModal,
    OpenLink,
}

pub enum Event {
    InputSent {
        open_buffers: Vec<(Target, BufferAction)>,
        was_join_command: bool,
    },
    OpenBuffers {
        server: Server,
        targets: Vec<(Target, BufferAction)>,
    },
    ShowBuffers {
        server: Server,
        targets: Vec<(Target, BufferAction)>,
    },
    OpenInternalBuffer(buffer::Internal),
    OpenServer(String),
    LeaveBuffers {
        targets: Vec<Target>,
        reason: Option<String>,
    },
    Reconnect(Server),
    FilehostUpload {
        server: Server,
        target: Option<Target>,
        file_paths: Vec<std::path::PathBuf>,
        upload_ids: Vec<u32>,
        abort_registrations: Vec<futures::future::AbortRegistration>,
    },
    NavigateFocus(FocusDirection, bool),
    ExitFocus,
    FocusAction(FocusAction),
}
#[derive(Debug, Clone)]
pub struct OutgoingLine {
    parsed: input::Parsed,
    mentions: Vec<Nick>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Action(text_editor::Action),
    ExecFinished {
        buffer: Upstream,
        result: Result<String, String>,
    },
    SysInfoReceived(iced::system::Information),
    Send,
    Kill(text_editor_key_bindings::Kill, bool),
    SelectCompletion(usize),
    Tab(bool),
    Up(bool),
    Down(bool),
    Escape,
    SendCommand {
        buffer: Upstream,
        command: command::Irc,
    },
    SendLines {
        buffer: Upstream,
        lines: VecDeque<OutgoingLine>,
    },
    Paste,
    SelectAll,
    CopyAll,
    Copy,
    Cut,
    UploadFile,
    FilesSelected(Vec<std::path::PathBuf>),
    FilehostUploadDone {
        id: u32,
        url: Option<String>,
    },
    UploadAnimTick,
    MentionsDebounced(u64),
    CancelUploads,
    SpinnerHovered(bool),
    SetDraftReply {
        msgid: message::Id,
        time: message::Time,
        to_nick: Nick,
    },
    ClearDraftReply,
    RemoveMention(Nick),
    ActivateFocusedControl,
    RemoveFocusedControl,
    JoinChannel,
    NavigateFocus(FocusDirection, bool),
    ExitFocus,
    FocusAction(FocusAction),
}

#[derive(Debug, Clone, Copy)]
pub enum Actions {
    Cut,
    Copy,
    CopyAll,
    Paste,
    SelectAll,
}

impl Actions {
    fn list() -> Vec<Self> {
        vec![
            Self::Cut,
            Self::Copy,
            Self::CopyAll,
            Self::Paste,
            Self::SelectAll,
        ]
    }
}

#[derive(Debug, Clone)]
enum Notice {
    Error(String),
    Warning(String),
}

fn kill_binding(
    kill: text_editor_key_bindings::Kill,
) -> text_editor::Binding<Message> {
    text_editor::Binding::Custom(Message::Kill(kill, true))
}

fn platform_specific_key_bindings(
    key_press: text_editor::KeyPress,
    selection: Option<&str>,
) -> Option<text_editor::Binding<Message>> {
    paste_key_binding(&key_press).or_else(|| {
        text_editor_key_bindings::platform_kill(
            &key_press,
            selection.is_some(),
            |kill| text_editor::Binding::Custom(Message::Kill(kill, false)),
        )
    })
}

#[cfg(target_os = "macos")]
fn paste_key_binding(
    key_press: &text_editor::KeyPress,
) -> Option<text_editor::Binding<Message>> {
    (matches!(key_press.key.as_ref(), iced::keyboard::Key::Character("v"))
        && key_press.modifiers.logo())
    .then_some(text_editor::Binding::Custom(Message::Paste))
}

#[cfg(not(target_os = "macos"))]
fn paste_key_binding(
    key_press: &text_editor::KeyPress,
) -> Option<text_editor::Binding<Message>> {
    match key_press.key.as_ref() {
        iced::keyboard::Key::Named(iced::keyboard::key::Named::Insert)
            if key_press.modifiers.shift() && key_press.text.is_none() =>
        {
            Some(text_editor::Binding::Custom(Message::Paste))
        }
        iced::keyboard::Key::Character("v")
            if key_press.modifiers.control() =>
        {
            Some(text_editor::Binding::Custom(Message::Paste))
        }
        _ => None,
    }
}

pub fn view<'a>(
    state: &'a State,
    our_user: Option<&User>,
    channel: Option<(&'a target::Channel, client::ChannelState)>,
    users: UserLookup<'_>,
    channel_users: Option<&'a ChannelUsers>,
    server: &'a Server,
    registry: &'a dyn metadata::Registry,
    multiline_limits: Option<MultilineLimits>,
    can_send_mentions: bool,
    config: &'a Config,
    theme: &'a Theme,
    filehost_url: Option<&'a str>,
) -> impl Widget<Message, Theme, Renderer> + 'a {
    const INPUT_ROW_SPACING: u32 = 4;

    let our_nick = our_user.map(User::nickname);

    let mentions_by_line =
        state.mentions_by_line(users, can_send_mentions, config);

    let max_lines = composer_max_lines(
        config.buffer.text_input.max_lines,
        multiline_limits,
    );

    let style = if let Some(notice) = &state.notice {
        match notice {
            Notice::Warning(_) => theme::text_editor::warning,
            Notice::Error(_) => theme::text_editor::error,
        }
    } else {
        theme::text_editor::primary
    };

    let text_input = text_editor(state.composer.content())
        .id(state.input_id.clone())
        .placeholder("Send message...")
        .padding([2, 4])
        .wrapping(Wrapping::WordOrGlyph)
        .height(Length::Shrink)
        .style(style)
        .on_action(Message::Action)
        .key_binding(move |key_press| {
            if !key_press.is_focused {
                return None;
            }

            // Try emacs bindings first if enabled
            if matches!(
                config.buffer.text_input.key_bindings,
                KeyBindings::Emacs
            ) && let Some(binding) =
                text_editor_key_bindings::emacs(&key_press, kill_binding)
            {
                return Some(binding);
            }

            // Platform specific key bindings
            if let Some(binding) = platform_specific_key_bindings(
                key_press.clone(),
                state.composer.content().selection().as_deref(),
            ) {
                return Some(binding);
            }

            // Handling for numpad keys: treat a numpad enter the same as
            // a normal enter; treat numpad keys as character keys when
            // numlock is on (i.e. text.is_some())
            let key = if key_press.physical_key
                == iced::keyboard::key::Physical::Code(
                    iced::keyboard::key::Code::NumpadEnter,
                ) {
                Cow::Owned(iced::keyboard::Key::Named(
                    iced::keyboard::key::Named::Enter,
                ))
            } else if is_numpad(&key_press.physical_key)
                && let Some(text) = &key_press.text
            {
                Cow::Owned(keyboard::Key::Character(text.clone()))
            } else {
                Cow::Borrowed(&key_press.key)
            };

            match *key {
                // New line
                iced::keyboard::Key::Named(
                    iced::keyboard::key::Named::Enter,
                ) if key_press.modifiers.shift() => {
                    (state.composer.content().line_count() < max_lines)
                        .then_some(text_editor::Binding::Enter)
                }
                //
                // Send
                iced::keyboard::Key::Named(
                    iced::keyboard::key::Named::Enter,
                ) => Some(text_editor::Binding::Custom(Message::Send)),
                // Tab
                iced::keyboard::Key::Named(iced::keyboard::key::Named::Tab) => {
                    Some(text_editor::Binding::Custom(Message::Tab(
                        key_press.modifiers.shift(),
                    )))
                }
                // Up
                iced::keyboard::Key::Named(
                    iced::keyboard::key::Named::ArrowUp,
                ) => {
                    let cursor_position =
                        state.composer.content().cursor().position;

                    if cursor_position.line == 0 {
                        Some(text_editor::Binding::Custom(Message::Up(
                            key_press.modifiers.shift(),
                        )))
                    } else {
                        text_editor::Binding::from_key_press(key_press)
                    }
                }
                // Down
                iced::keyboard::Key::Named(
                    iced::keyboard::key::Named::ArrowDown,
                ) => {
                    let cursor_position =
                        state.composer.content().cursor().position;

                    if cursor_position.line
                        == state
                            .composer
                            .content()
                            .line_count()
                            .saturating_sub(1)
                    {
                        Some(text_editor::Binding::Custom(Message::Down(
                            key_press.modifiers.shift(),
                        )))
                    } else {
                        text_editor::Binding::from_key_press(key_press)
                    }
                }
                // Escape
                iced::keyboard::Key::Named(
                    iced::keyboard::key::Named::Escape,
                ) => Some(text_editor::Binding::Custom(Message::Escape)),
                _ => text_editor::Binding::from_key_press(key_press),
            }
        })
        .highlight_with::<spans::Parser>(
            spans::Settings {
                mentions: mentions_by_line.clone(),
                casemapping: state.composer.casemapping(),
            },
            move |nick: Nick, theme: &Theme| {
                spans::style(&nick, registry, config, theme)
            },
        );

    let text_input = decorate(text_input).update(
        move |_state: &mut State,
              inner: &mut Element<'a, Message>,
              tree: &mut Tree,
              event: &iced::Event,
              layout: Layout,
              cursor: mouse::Cursor,
              renderer: &Renderer,
              shell: &mut Shell<'_, Message>,
              viewport: &iced::Rectangle| {
            if let event::Event::Mouse(mouse::Event::WheelScrolled { .. }) =
                event
            {
                return;
            };

            inner
                .update(tree, event, layout, cursor, renderer, shell, viewport);
        },
    );

    let wrapped_input: Element<'a, Message> = context_menu(
        context_menu::MouseButton::default(),
        context_menu::Anchor::Cursor,
        context_menu::ToggleBehavior::KeepOpen,
        Some(mouse::Interaction::Text),
        text_input,
        Actions::list(),
        move |menu, length| {
            let context_button =
                |title: Text<'a>,
                 keybind: Option<data::shortcut::KeyBind>,
                 message: Option<Message>| {
                    button(
                        row![
                            title,
                            keybind.map(|kb| {
                                text(format!("({kb})"))
                                    .size(theme::TEXT_SIZE - 2.0)
                                    .style(theme::text::secondary)
                                    .font_maybe(
                                        theme::font_style::secondary(theme)
                                            .map(font::get),
                                    )
                            }),
                        ]
                        .spacing(8)
                        .align_y(iced::Alignment::Center),
                    )
                    .width(length)
                    .padding(config.context_menu.padding.entry)
                    .on_press_maybe(message)
                    .boxed()
                };

            match menu {
                Actions::Cut => context_button(
                    text("Cut"),
                    Some(shortcut::cut()),
                    state.composer.content().selection().map(|_| Message::Cut),
                ),
                Actions::Copy => context_button(
                    text("Copy"),
                    Some(shortcut::copy()),
                    state.composer.content().selection().map(|_| Message::Copy),
                ),
                Actions::CopyAll => context_button(
                    text("Copy All"),
                    None,
                    if !state.composer.text().is_empty() {
                        Some(Message::CopyAll)
                    } else {
                        None
                    },
                ),
                Actions::SelectAll => context_button(
                    text("Select All"),
                    Some(shortcut::select_all()),
                    if !state.composer.text().is_empty() {
                        Some(Message::SelectAll)
                    } else {
                        None
                    },
                ),
                Actions::Paste => context_button(
                    text("Paste"),
                    Some(shortcut::paste()),
                    Some(Message::Paste),
                ),
            }
        },
    )
    .boxed();

    let maybe_upload_spinner: Option<crate::widget::Element<'a, Message>> =
        (filehost_url.is_some() && state.uploading > 0).then(|| {
            let icon: crate::widget::Element<'a, Message> =
                if state.spinner_hovered {
                    crate::icon::cancel()
                        .size(15)
                        .style(theme::text::error)
                        .boxed()
                } else {
                    let t = state.upload_anim * std::f32::consts::TAU;
                    let spinner = crate::icon::spinner(t + 0.4 * t.sin());
                    if state.uploading > 1 {
                        row![spinner, text(state.uploading).size(12)]
                            .align_y(iced::Alignment::Center)
                            .spacing(2)
                            .boxed()
                    } else {
                        spinner.boxed()
                    }
                };
            let width = if state.uploading > 1 { 28 } else { 23 };
            let spinner = tooltip(
                mouse_area(
                    button(center(icon))
                        .padding(4)
                        .width(width)
                        .height(23)
                        .style(|theme, status| {
                            let mut style =
                                theme::button::secondary(theme, status, false);
                            if status != iced::widget::button::Status::Hovered {
                                style.background = None;
                            }
                            style
                        })
                        .on_press(Message::CancelUploads),
                )
                .on_enter(Message::SpinnerHovered(true))
                .on_exit(Message::SpinnerHovered(false)),
                config
                    .tooltips
                    .show_for_buttons()
                    .then_some("Cancel uploads"),
                tooltip::Position::Top,
                theme,
            );

            hover_while_focused(
                spinner,
                state.focused_control == Some(Control::CancelUploads),
            )
        });

    let maybe_upload_button =
        (filehost_url.is_some() && config.filehost.button()).then(|| {
            let button = tooltip(
                button(center(crate::icon::plus().size(15)))
                    .padding(4)
                    .width(23)
                    .height(23)
                    .style(|theme, status| {
                        theme::button::secondary(theme, status, false)
                    })
                    .on_press(Message::UploadFile),
                config.tooltips.show_for_buttons().then_some("Upload file"),
                tooltip::Position::Top,
                theme,
            );

            hover_while_focused(
                button,
                state.focused_control == Some(Control::Upload),
            )
        });

    let mentions = if can_send_mentions && config.buffer.mentions.show_bar {
        state.with_reply_mention(our_nick, mentions_by_line.iter().flatten())
    } else {
        vec![]
    };

    let maybe_draft_bar = draft_bar(
        state.reply_preview.as_ref(),
        mentions,
        state.focused_control.as_ref(),
        channel_users,
        registry,
        config,
        theme,
    );

    let joined = channel.is_none_or(|(_, channel_state)| {
        channel_state == client::ChannelState::Joined
    });

    let input_row = container(
        Row::new()
            .extend(maybe_our_user(our_user, joined, registry, config, theme))
            .push(wrapped_input)
            .extend(maybe_upload_spinner.into_iter().chain(maybe_upload_button))
            .spacing(INPUT_ROW_SPACING)
            .height(Length::Shrink)
            .align_y(Alignment::Center),
    )
    .height(
        Fit.max(
            (7.55 * theme::resolve_line_height(&config.font).ceil()).ceil(),
        ),
    )
    .padding(8);

    let join_banner: Element<'a, Message> =
        if let Some((channel, client::ChannelState::Parted)) = channel {
            join_banner(channel, config)
        } else {
            Space::new().boxed()
        };

    let styled_input = container(column![join_banner, input_row])
        .style(theme::container::buffer_text_input);

    let input_column = column![
        maybe_draft_bar.unwrap_or_else(|| Space::new().boxed()),
        styled_input
    ]
    .spacing(0);

    let content = column![input_column].spacing(4).padding(padding::top(4));

    if config.tooltips.show_for_autocomplete() {
        let overlay = || -> Element<'a, Message> {
            let cursor = state.composer.content().cursor();

            column![
                state.completion.view(
                    state.composer.text(),
                    cursor.position.index,
                    cursor.selection.is_some(),
                    server,
                    config,
                    theme,
                    Message::SelectCompletion,
                ),
                state
                    .notice
                    .as_ref()
                    .map(|notice| notice_view(notice, theme)),
            ]
            .padding([0, 8])
            .spacing(4)
            .boxed()
        };

        let overlay = double_pass(
            Row::new()
                .extend(maybe_our_user(
                    our_user, joined, registry, config, theme,
                ))
                .push(overlay())
                .spacing(INPUT_ROW_SPACING),
            row![Space::new().width(Length::Fill), overlay()],
        );

        anchored_overlay(
            content,
            overlay,
            anchored_overlay::Anchor::AboveTop,
            4.0,
            None,
        )
        .boxed()
    } else {
        // Wrap in column so iced can track content properly
        column![content].boxed()
    }
}

fn maybe_our_user<'a>(
    our_user: Option<&User>,
    joined: bool,
    registry: &'a dyn metadata::Registry,
    config: &'a Config,
    theme: &'a Theme,
) -> impl IntoIterator<Item = Element<'a, Message>> {
    if config.buffer.text_input.nickname.enabled {
        our_user.map_or_default(|user| {
            let user_display = UserDisplay::new(
                user,
                config.buffer.text_input.nickname.show_access_levels,
                config.buffer.nickname.show_bot_icon,
                false,
                registry,
                &config.display.nickname,
                None,
                config.display.truncation_character,
                None,
                true,
            );

            vec![
                container(user_display.into_element(
                    user,
                    user.is_away() || !joined,
                    false,
                    None,
                    None,
                    false,
                    false,
                    false,
                    theme,
                    config,
                ))
                .padding(padding::right(4))
                .boxed(),
                rule::vertical(1.0).boxed(),
            ]
        })
    } else {
        vec![]
    }
    .into_iter()
}

fn draft_bar<'a>(
    reply_preview: Option<&'a message::ReplyPreview>,
    mentions: Vec<Nick>,
    focused: Option<&Control>,
    channel_users: Option<&'a ChannelUsers>,
    registry: &'a dyn metadata::Registry,
    config: &'a Config,
    theme: &'a Theme,
) -> Option<Element<'a, Message>> {
    if reply_preview.is_none() && mentions.is_empty() {
        return None;
    }

    let font_size = config.font.size.map_or(theme::TEXT_SIZE, f32::from) * 0.85;

    let reply = reply_preview.map(|reply_preview| {
        row![
            crate::icon::reply().style(theme::text::primary),
            row![
                text("Replying to ")
                    .style(theme::text::primary)
                    .size(font_size),
                reply_preview_content(
                    Some(reply_preview),
                    false,
                    false,
                    font_size,
                    channel_users,
                    registry,
                    config,
                    theme,
                ),
            ],
        ]
        .spacing(6)
        .align_y(Alignment::Center)
    });

    let mentions = (!mentions.is_empty()).then(|| {
        let label = reply.is_none().then(|| {
            text("Highlighting")
                .style(theme::text::primary)
                .size(font_size)
        });

        let heading = row![
            crate::icon::highlights()
                .width(theme::ICON_SIZE)
                .height(theme::ICON_SIZE)
                .style(theme::text::primary),
        ]
        .extend(label.map(iced::Widget::boxed))
        .spacing(6)
        .align_y(Alignment::Center);

        let chips = row(mentions.into_iter().map(|nick| {
            let is_focused = focused == Some(&Control::Mention(nick.clone()));

            hover_while_focused(
                mention_chip(nick, font_size, registry, config, theme),
                is_focused,
            )
        }));

        // the chips' own padding separates them from the heading
        row![heading, chips].align_y(Alignment::Center)
    });

    let remove_reply = reply.is_some().then(|| {
        let button = tooltip(
            button(center(crate::icon::cancel()))
                .on_press(Message::ClearDraftReply)
                .width(20)
                .height(20)
                .style(|theme, status| {
                    theme::button::secondary(theme, status, false)
                })
                .padding(5),
            config.tooltips.show_for_buttons().then(|| {
                format!(
                    "Remove reply ({})",
                    shortcut::KeyBind::from((
                        Key::Named(key::Named::Escape),
                        keyboard::Modifiers::default()
                    ))
                )
            }),
            tooltip::Position::Top,
            theme,
        );

        hover_while_focused(button, focused == Some(&Control::Reply))
    });

    // the reply preview takes the free space and truncates first
    let content = row![]
        .extend(reply.map(|reply| container(reply).width(Length::Fill).boxed()))
        .extend(mentions.map(iced::Widget::boxed))
        .extend(
            reply_preview
                .is_none()
                .then(|| Space::new().width(Length::Fill).boxed()),
        )
        .extend(remove_reply)
        .spacing(6)
        .height(20)
        .align_y(Alignment::Center);

    Some(container(content).padding([4, 8]).boxed())
}

// a focused control sees the cursor over it, so it shows its hover style and
// tooltip. clicks keep the real cursor.
fn hover_while_focused<'a>(
    content: Element<'a, Message>,
    is_focused: bool,
) -> Element<'a, Message> {
    let hovered = decorate(content).update(
        move |_state: &mut (),
              inner: &mut Element<'a, Message>,
              tree: &mut Tree,
              event: &iced::Event,
              layout: Layout,
              cursor: mouse::Cursor,
              renderer: &Renderer,
              shell: &mut Shell<'_, Message>,
              viewport: &iced::Rectangle| {
            let is_click = matches!(
                event,
                iced::Event::Mouse(
                    mouse::Event::ButtonPressed { .. }
                        | mouse::Event::ButtonReleased(_)
                ) | iced::Event::Touch(_)
            );

            let cursor = if !is_focused || is_click {
                cursor
            } else {
                mouse::Cursor::Available(layout.bounds().center())
            };

            inner
                .update(tree, event, layout, cursor, renderer, shell, viewport);
        },
    );

    focus_outline_when(hovered.boxed(), is_focused)
}

/// resolves a nickname typed in the draft to the user it would mention
fn typed_nick_lookup<'a>(
    config: &'a Config,
    users: UserLookup<'a>,
    casemapping: CaseMap,
) -> impl Fn(Nick) -> Option<Nick> + 'a {
    move |nick: Nick| {
        if config
            .buffer
            .nickname
            .is_excluded_from_detection(&nick, casemapping)
        {
            return None;
        }

        users.get(nick).map(|user| user.nickname().clone())
    }
}

/// how nicknames typed in `buffer`'s input resolve to users
pub fn user_lookup<'a>(
    buffer: &'a Upstream,
    clients: &'a client::Map,
) -> UserLookup<'a> {
    match buffer {
        Upstream::Channel(server, channel) => {
            UserLookup::channel(clients.get_channel_users(server, channel))
        }
        Upstream::Query(_, query) => UserLookup::query(query),
        Upstream::Server(_) => UserLookup::channel(None),
    }
}

fn mention_chip<'a>(
    nick: Nick,
    font_size: f32,
    registry: &'a dyn metadata::Registry,
    config: &'a Config,
    theme: &'a Theme,
) -> Element<'a, Message> {
    let style = theme::nickname::inline(
        &User::from(nick.clone()),
        registry,
        config,
        theme,
    );
    let color = style.color;

    tooltip(
        button(
            container(
                row![
                    // shares the heading's line height so both baselines
                    // round to the same pixel
                    text(nick.to_string())
                        .size(font_size)
                        .font_maybe(style.font_style.map(font::get))
                        .style(move |_| text::Style {
                            color: Some(color),
                            selection: None,
                        }),
                    // lowercase letters sit below the middle of the line, so
                    // the icon is lowered to match
                    container(crate::icon::cancel().size(font_size * 0.8))
                        .padding(padding::top(2)),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .center_y(Length::Fill),
        )
        .on_press(Message::RemoveMention(nick))
        .height(20)
        .padding([0, 5])
        .style(theme::button::ghost),
        config
            .tooltips
            .show_for_buttons()
            .then_some("Remove highlight"),
        tooltip::Position::Top,
        theme,
    )
}

fn join_banner<'a>(
    channel: &target::Channel,
    config: &'a Config,
) -> Element<'a, Message> {
    let font_size = config.font.size.map_or(theme::TEXT_SIZE, f32::from);

    let banner = column![
        rule::horizontal(1.0).style(theme::rule::primary),
        container(
            row![
                container(
                    text(format!("Viewing history of {channel}"))
                        .size(font_size - 1.0)
                        .line_height(1.0)
                        .style(theme::text::primary),
                )
                .padding([4, 0])
                .width(Length::Fill),
                button(text("Join").size(font_size - 1.0).line_height(1.0))
                    .padding(5)
                    .style(|theme, status| {
                        theme::button::secondary(theme, status, false)
                    })
                    .on_press(Message::JoinChannel),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([4, 6])
        .style(theme::container::buffer_background),
        rule::horizontal(1.0).style(theme::rule::primary),
    ];

    container(banner).padding([0, 1]).boxed()
}

fn notice_view<'a, 'b, Message: 'a>(
    notice: &'a Notice,
    theme: &'a Theme,
) -> Element<'a, Message> {
    container(match notice {
        Notice::Warning(notice_string) => text(notice_string)
            .style(theme::text::warning)
            .font_maybe(theme::font_style::warning(theme).map(font::get)),
        Notice::Error(notice_string) => text(notice_string)
            .style(theme::text::error)
            .font_maybe(theme::font_style::error(theme).map(font::get)),
    })
    .padding(8)
    .style(theme::container::tooltip)
    .boxed()
}

#[derive(Debug, Clone)]
pub struct State {
    input_id: widget::Id,
    composer: Composer,
    /// one per line of the composer's text
    parsed: Vec<ParsedLine>,
    /// composer revision `parsed` was parsed from
    parsed_revision: Option<u64>,
    notice: Option<Notice>,
    completion: Completion,
    selected_history: Option<usize>,
    last_typing_at: Option<Instant>,
    uploading: usize,
    next_upload_id: u32,
    upload_anim: f32,
    spinner_hovered: bool,
    upload_abort_handles: Vec<futures::future::AbortHandle>,
    draft_reply: Option<input::DraftReply>,
    reply_preview: Option<message::ReplyPreview>,
    focused_control: Option<Control>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    Mention(Nick),
    Reply,
    Input,
    CancelUploads,
    Upload,
}

impl Control {
    fn is_right(&self) -> bool {
        matches!(self, Self::Reply | Self::CancelUploads | Self::Upload)
    }
}

#[derive(Debug, Clone)]
struct ParsedLine {
    result: Result<input::Parsed, input::Error>,
    /// see [`input::message_start`]
    message_start: Option<usize>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            input_id: widget::Id::unique(),
            composer: Composer::default(),
            parsed: Vec::new(),
            parsed_revision: None,
            notice: None,
            completion: Completion::default(),
            selected_history: None,
            last_typing_at: None,
            uploading: 0,
            next_upload_id: 0,
            upload_anim: 0.0,
            spinner_hovered: false,
            upload_abort_handles: Vec::new(),
            draft_reply: None,
            reply_preview: None,
            focused_control: None,
        }
    }
}

impl State {
    pub fn new(
        cache: input::Cache<'_>,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        storage: &storage::Manager,
        config: &Config,
    ) -> Self {
        let casemapping =
            clients.get_server_casemapping_or_default(buffer.as_server());

        let mut state = Self {
            composer: match cache.draft {
                Some(draft) => Composer::new(draft, casemapping),
                None => Composer::new(&input::Draft::default(), casemapping),
            },
            draft_reply: cache.draft_reply.cloned(),
            ..Self::default()
        };

        state.reparse_if_changed(buffer, clients, config);
        state.process_completion_and_notice(buffer, clients, storage, config);

        state
    }

    pub fn draft_reply(&self) -> Option<&input::DraftReply> {
        self.draft_reply.as_ref()
    }

    pub fn set_reply_preview(&mut self, reply_preview: message::ReplyPreview) {
        self.reply_preview = Some(reply_preview);
    }

    pub fn update(
        &mut self,
        message: Message,
        in_focus_mode: bool,
        buffer: &buffer::Upstream,
        clients: &mut client::Map,
        buffers_context: &dyn BuffersContext,
        focused_window: &Option<iced::window::Id>,
        models: &model::Manager,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> (Task<Message>, Option<Event>) {
        self.composer.set_casemapping(
            clients.get_server_casemapping_or_default(buffer.as_server()),
        );

        let revision = self.composer.revision();

        let (mut task, event) = self.handle_message(
            message,
            in_focus_mode,
            buffer,
            clients,
            buffers_context,
            focused_window,
            models,
            storage,
            config,
        );

        // completions, cuts, replies, etc. change the text outside of edits
        self.reparse_if_changed(buffer, clients, config);

        if self.composer.revision() != revision {
            let revision = self.composer.debounce();
            task = Task::batch([task, Self::schedule_debounce(revision)]);
        }

        // a recalled message isn't the draft until it is edited
        if self.add_typed_mentions(buffer, clients, config)
            && self.selected_history.is_none()
        {
            self.record_draft(buffer, storage);
        }

        (task, event)
    }

    fn handle_message(
        &mut self,
        message: Message,
        in_focus_mode: bool,
        buffer: &buffer::Upstream,
        clients: &mut client::Map,
        buffers_context: &dyn BuffersContext,
        focused_window: &Option<iced::window::Id>,
        models: &model::Manager,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> (Task<Message>, Option<Event>) {
        let current_target = buffer.target();

        match message {
            Message::ExecFinished { buffer, result } => match result {
                Ok(output) => {
                    let parsed = input::parse(
                        buffer.clone(),
                        &AutoFormat::Disabled,
                        output.as_str(),
                        None,
                        clients.nickname(buffer.as_server()),
                        buffer.as_channel().map(|target| {
                            clients
                                .get_channels(buffer.as_server())
                                .any(|channel| target == channel)
                        }),
                        clients.get_server_is_connected(buffer.as_server()),
                        clients.get_isupport_ref(buffer.as_server()),
                        clients.get_capabilities_ref(buffer.as_server()),
                        clients.get_features_ref(buffer.as_server()),
                        clients.get_filehost(buffer.as_server()),
                        clients.get_relay_bytes(buffer.as_server()),
                        config,
                    );

                    match parsed {
                        Ok(input::Parsed::Internal(
                            command::Internal::Exec(_),
                        )) => {
                            self.notice = Some(Notice::Error(String::from(
                                "exec output cannot invoke /exec",
                            )));

                            (Task::none(), None)
                        }
                        Ok(parsed) => self.send_input_line(
                            parsed,
                            &[],
                            &buffer,
                            clients,
                            buffers_context,
                            focused_window,
                            storage,
                            config,
                        ),
                        Err(error) => {
                            self.notice =
                                Some(Notice::Error(error.to_string()));
                            (Task::none(), None)
                        }
                    }
                }
                Err(error) => {
                    self.notice = Some(Notice::Error(error));
                    (Task::none(), None)
                }
            },
            Message::SysInfoReceived(info) => {
                let sysinfo_config = &config.buffer.commands.sysinfo;

                let sysinfo_parts = [
                    // OS
                    sysinfo_config.os.then(|| {
                        info.system_version.as_deref().map_or_else(
                            || "OS: Unknown".to_string(),
                            |version| {
                                if let Some(kernel) = &info.system_kernel {
                                    format!("OS: {version} ({kernel})")
                                } else {
                                    format!("OS: {version}")
                                }
                            },
                        )
                    }),
                    // CPU
                    sysinfo_config
                        .cpu
                        .then(|| format!("CPU: {}", info.cpu_brand.trim())),
                    // Memory
                    sysinfo_config.memory.then(|| {
                        let total_gb = (info.memory_total as f64
                            / (1024.0 * 1024.0 * 1024.0))
                            .ceil()
                            as u64;
                        format!("MEM: {total_gb} GB")
                    }),
                    // GPU
                    sysinfo_config.gpu.then(|| {
                        format!(
                            "GPU: {} ({})",
                            info.graphics_adapter.trim(),
                            info.graphics_backend.trim()
                        )
                    }),
                    // Uptime
                    sysinfo_config
                        .uptime
                        .then(|| {
                            uptime_lib::get().ok().map(|uptime| {
                                format!(
                                    "UP: {:#}",
                                    SignedDuration::from_secs(
                                        i64::try_from(uptime.as_secs())
                                            .unwrap_or(i64::MAX),
                                    )
                                )
                            })
                        })
                        .flatten(),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();

                // If no sysinfo is enabled, don't send anything
                if sysinfo_parts.is_empty() {
                    return (Task::none(), None);
                }

                let message = sysinfo_parts.join(" ");

                if let Ok(parsed) = input::parse(
                    buffer.clone(),
                    &AutoFormat::Disabled,
                    message.as_str(),
                    None,
                    clients.nickname(buffer.as_server()),
                    buffer.as_channel().map(|target| {
                        clients
                            .get_channels(buffer.as_server())
                            .any(|channel| target == channel)
                    }),
                    clients.get_server_is_connected(buffer.as_server()),
                    clients.get_isupport_ref(buffer.as_server()),
                    clients.get_capabilities_ref(buffer.as_server()),
                    clients.get_features_ref(buffer.as_server()),
                    clients.get_filehost(buffer.as_server()),
                    clients.get_relay_bytes(buffer.as_server()),
                    config,
                ) {
                    self.send_input_line(
                        parsed,
                        &[],
                        buffer,
                        clients,
                        buffers_context,
                        focused_window,
                        storage,
                        config,
                    )
                } else {
                    (Task::none(), None)
                }
            }
            Message::Send => {
                self.flush_mentions(buffer, clients, config);

                let cursor = self.composer.content().cursor();

                // Reset notice
                self.notice = None;
                // Reset selected history
                self.selected_history = None;

                let visible_completion =
                    config.tooltips.show_for_autocomplete()
                        && self
                            .completion
                            .view(
                                self.composer.text(),
                                cursor.position.index,
                                cursor.selection.is_some(),
                                buffer.as_server(),
                                config,
                                &Theme::default(),
                                Message::SelectCompletion,
                            )
                            .is_some();

                if visible_completion
                    && let Some(entry) = self.completion.select(config)
                    && let Some(line) = self
                        .composer
                        .content()
                        .line(cursor.position.line)
                        .map(|line| line.text)
                {
                    let chantypes = clients
                        .get_server_chantypes_or_default(buffer.as_server());
                    let actions = entry.complete_input(
                        &line,
                        cursor.position.index,
                        chantypes,
                        config,
                    );

                    let result =
                        self.on_completion(buffer, storage, actions, false);

                    self.track_mention(&entry, buffer, clients);
                    self.record_draft(buffer, storage);

                    result
                // IRCv3 draft/multiline forbids messages consisting
                // entirely of blank lines, so we will take that as an
                // IRC norm and require the same
                } else if !self.composer.text().trim().is_empty() {
                    // If there is an error in the input then display the error
                    // for the current line (if it has an error) or the first
                    // line with an error, then ignore send.

                    self.parse_lines(buffer, clients, config);

                    if let Some(Err(error)) = self
                        .parsed
                        .get(cursor.position.line)
                        .map(|line| &line.result)
                    {
                        self.notice = Some(Notice::Error(error.to_string()));

                        return (Task::none(), None);
                    } else if let Some((position, line, error)) =
                        self.parsed.iter().enumerate().find_map(
                            |(position, parsed)| {
                                if let Err(error) = &parsed.result
                                    && let Some(line) = self
                                        .composer
                                        .content()
                                        .line(position)
                                        .map(|line| line.text)
                                {
                                    Some((position, line, error))
                                } else {
                                    None
                                }
                            },
                        )
                    {
                        const MAX_SNIPPET_LEN: usize = 64;

                        let line_snippet =
                            if UnicodeSegmentation::graphemes(&*line, true)
                                .count()
                                <= MAX_SNIPPET_LEN
                            {
                                line
                            } else {
                                let mut line_snippet =
                                    UnicodeSegmentation::graphemes(
                                        &*line, true,
                                    )
                                    .take(MAX_SNIPPET_LEN)
                                    .collect::<String>();
                                line_snippet.push('…');

                                Cow::Owned(line_snippet)
                            };

                        self.notice = Some(Notice::Error(format!(
                            "error on line {}: {line_snippet}\
                           \n{error}",
                            position + 1
                        )));

                        return (Task::none(), None);
                    }

                    self.completion.reset();

                    storage.record_input_history(
                        buffer,
                        self.composer.draft().clone(),
                    );
                    let mut line_mentions = self
                        .mentions_by_line(
                            user_lookup(buffer, clients),
                            clients.get_server_can_send_mentions(
                                buffer.as_server(),
                            ),
                            config,
                        )
                        .into_iter();
                    self.composer.clear();
                    self.reset_typing();

                    let lines = self
                        .parsed
                        .drain(..)
                        .filter_map(|line| {
                            let mentions =
                                line_mentions.next().unwrap_or_default();

                            line.result
                                .ok()
                                .map(|parsed| OutgoingLine { parsed, mentions })
                        })
                        .filter(|line| line.parsed.code_fence().is_none())
                        .collect();

                    self.send_input_lines(
                        lines,
                        buffer,
                        clients,
                        buffers_context,
                        focused_window,
                        storage,
                        config,
                    )
                } else {
                    (Task::none(), None)
                }
            }
            Message::Tab(reverse) => {
                let cursor_position = self.composer.content().cursor().position;

                if let Some(entry) = self.completion.tab(reverse, config)
                    && let Some(line) = self
                        .composer
                        .content()
                        .line(cursor_position.line)
                        .map(|line| line.text)
                {
                    let chantypes = clients
                        .get_server_chantypes_or_default(buffer.as_server());
                    let actions = entry.complete_input(
                        &line,
                        cursor_position.index,
                        chantypes,
                        config,
                    );

                    let result =
                        self.on_completion(buffer, storage, actions, false);

                    self.track_mention(&entry, buffer, clients);
                    self.record_draft(buffer, storage);

                    // If there is only one tab candidate process the completion immediately.
                    if self
                        .completion
                        .tab_candidate_count()
                        .is_some_and(|count| count == 1)
                    {
                        self.process_completion_and_notice(
                            buffer, clients, storage, config,
                        );
                    }
                    result
                } else {
                    (Task::none(), None)
                }
            }
            Message::SelectCompletion(index) => {
                let input = self.composer.text().to_owned();
                let cursor_position =
                    self.composer.content().cursor().position.index;

                if let Some(entry) = self.completion.select_at(index, config) {
                    let chantypes = clients
                        .get_server_chantypes_or_default(buffer.as_server());
                    let actions = entry.complete_input(
                        input.as_str(),
                        cursor_position,
                        chantypes,
                        config,
                    );

                    let result =
                        self.on_completion(buffer, storage, actions, false);

                    self.track_mention(&entry, buffer, clients);
                    self.record_draft(buffer, storage);
                    self.process_completion_and_notice(
                        buffer, clients, storage, config,
                    );
                    result
                } else {
                    (Task::none(), None)
                }
            }
            Message::Up(shift) => {
                // If holding shift, the user presumably wants to adjust the
                // selection bounds and not navigate history/picker (which do
                // not utilize shift)
                if shift {
                    self.composer.perform(text_editor::Action::Select(
                        text_editor::Motion::DocumentStart,
                    ));

                    return (Task::none(), None);
                }

                if self.completion.arrow(completion::Arrow::Up) {
                    return (Task::none(), None);
                }

                let cache = storage.input(buffer);

                self.completion.reset();

                if !cache.history.is_empty() {
                    if let Some(index) = self.selected_history.as_mut() {
                        if *index == cache.history.len().saturating_sub(1) {
                            self.composer.perform(text_editor::Action::Move(
                                text_editor::Motion::DocumentStart,
                            ));

                            return (Task::none(), None);
                        }

                        *index += 1;
                    } else {
                        self.selected_history = Some(0);
                    }

                    let new_input = cache
                        .history
                        .get(self.selected_history.unwrap())
                        .unwrap()
                        .clone();

                    self.on_history_navigation(
                        buffer, clients, storage, config, &new_input, false,
                    )
                } else {
                    self.composer.perform(text_editor::Action::Move(
                        text_editor::Motion::DocumentStart,
                    ));

                    (Task::none(), None)
                }
            }
            Message::Down(shift) => {
                // If holding shift, the user presumably wants to adjust the
                // selection bounds and not navigate history/picker (which do
                // not utilize shift)
                if shift {
                    self.composer.perform(text_editor::Action::Select(
                        text_editor::Motion::DocumentEnd,
                    ));

                    return (Task::none(), None);
                }

                if self.completion.arrow(completion::Arrow::Down) {
                    return (Task::none(), None);
                }

                let cache = storage.input(buffer);

                self.completion.reset();

                if let Some(index) = self.selected_history.as_mut() {
                    let new_input = if *index == 0 {
                        self.selected_history = None;
                        cache.draft.cloned().unwrap_or_default()
                    } else {
                        *index -= 1;
                        cache.history.get(*index).unwrap().clone()
                    };

                    self.on_history_navigation(
                        buffer, clients, storage, config, &new_input, false,
                    )
                } else {
                    self.composer.perform(text_editor::Action::Move(
                        text_editor::Motion::DocumentEnd,
                    ));

                    (Task::none(), None)
                }
            }
            // Capture escape so that closing context menu or commands/emojis
            // picker does not defocus input.  Escape actions are handled by
            // `Dashboard::handle_event` to allow global state to be considered.
            Message::Escape => (Task::none(), None),
            Message::SendCommand { buffer, command } => {
                // Send command.
                clients.send_from_buffer(
                    &buffer,
                    command,
                    message::ClientTags::default(),
                    Some(storage.get_reroute_rules()),
                    TokenPriority::User,
                );

                (Task::none(), None)
            }
            Message::SendLines {
                buffer: send_buffer,
                lines,
            } => self.send_input_lines(
                lines,
                &send_buffer,
                clients,
                buffers_context,
                focused_window,
                storage,
                config,
            ),
            Message::Paste => {
                let has_filehost =
                    clients.get_filehost(buffer.as_server()).is_some()
                        && config.filehost.paste();

                let multiline_limits =
                    clients.get_multiline_limits(buffer.as_server());
                let max_lines = composer_max_lines(
                    config.buffer.text_input.max_lines,
                    multiline_limits,
                );

                let current = TextInfo {
                    bytes: self.composer.text().len(),
                    lines: self.composer.content().line_count(),
                };

                let limit = (config.buffer.text_input.upload_long_paste
                    && has_filehost)
                    .then(|| {
                        let max_bytes = multiline_limits.map_or_else(
                            || {
                                buffer.target().map_or(usize::MAX, |target| {
                                    max_lines.saturating_mul(
                                        MultilineLimits::concat_bytes(
                                            clients.get_relay_bytes(
                                                buffer.as_server(),
                                            ),
                                            MultilineBatchKind::PRIVMSG,
                                            target.as_str(),
                                        ),
                                    )
                                })
                            },
                            |limits| limits.max_bytes,
                        );

                        TextInfo {
                            bytes: max_bytes,
                            lines: max_lines,
                        }
                    });

                let task =
                    read_clipboard(has_filehost, max_lines, current, limit);

                Self::close_context_menu(vec![task])
            }
            Message::Cut => {
                let task = if let Some(selection) =
                    self.composer.content().selection()
                {
                    self.composer.perform(text_editor::Action::Edit(
                        text_editor::Edit::Delete,
                    ));

                    clipboard::write(selection.to_string()).discard()
                } else {
                    Task::none()
                };

                Self::close_context_menu(vec![task])
            }
            Message::Copy => {
                let task =
                    if let Some(input) = self.composer.content().selection() {
                        clipboard::write(input.to_string()).discard()
                    } else {
                        Task::none()
                    };

                Self::close_context_menu(vec![task])
            }
            Message::CopyAll => {
                let input = self.composer.text();
                let task = clipboard::write(input.to_string()).discard();

                Self::close_context_menu(vec![task])
            }
            Message::SelectAll => {
                self.composer.perform(text_editor::Action::SelectAll);

                Self::close_context_menu(vec![])
            }
            Message::UploadFile => (
                Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .pick_files()
                            .await
                            .unwrap_or_default()
                            .into_iter()
                            .map(|handle| handle.path().to_path_buf())
                            .collect()
                    },
                    Message::FilesSelected,
                ),
                None,
            ),
            Message::FilesSelected(file_paths) if !file_paths.is_empty() => {
                let was_idle = self.uploading == 0;
                self.uploading += file_paths.len();

                let upload_ids: Vec<u32> = file_paths
                    .iter()
                    .map(|_| {
                        self.next_upload_id += 1;
                        self.next_upload_id
                    })
                    .collect();

                if buffer.target().is_some() {
                    for &id in &upload_ids {
                        self.insert_upload_ghost(id);
                    }
                    self.record_draft(buffer, storage);
                }

                let (handles, registrations): (Vec<_>, Vec<_>) = file_paths
                    .iter()
                    .map(|_| futures::future::AbortHandle::new_pair())
                    .unzip();

                self.upload_abort_handles.extend(handles);

                let event = Event::FilehostUpload {
                    server: buffer.as_server().clone(),
                    target: buffer.target(),
                    file_paths,
                    upload_ids,
                    abort_registrations: registrations,
                };
                let anim = was_idle
                    .then(Self::schedule_anim_tick)
                    .unwrap_or_else(Task::none);
                (anim, Some(event))
            }
            Message::FilesSelected(_) => (Task::none(), None),
            Message::MentionsDebounced(revision) => {
                if self.composer.debouncing() == Some(revision) {
                    self.composer.end_debounce();
                }

                (Task::none(), None)
            }
            Message::UploadAnimTick => {
                if self.uploading > 0 {
                    self.upload_anim =
                        (self.upload_anim + 0.06).rem_euclid(1.0);
                    (Self::schedule_anim_tick(), None)
                } else {
                    (Task::none(), None)
                }
            }
            Message::CancelUploads => {
                for handle in self.upload_abort_handles.drain(..) {
                    handle.abort();
                }
                self.uploading = 0;
                self.next_upload_id = 0;
                self.spinner_hovered = false;
                (Task::none(), None)
            }
            Message::SpinnerHovered(hovered) => {
                self.spinner_hovered = hovered;
                (Task::none(), None)
            }
            Message::NavigateFocus(direction, repeat) => {
                (Task::none(), Some(Event::NavigateFocus(direction, repeat)))
            }
            Message::ExitFocus => {
                self.focused_control = None;

                (self.focus(), Some(Event::ExitFocus))
            }
            Message::FocusAction(action) => {
                (Task::none(), Some(Event::FocusAction(action)))
            }
            Message::SetDraftReply {
                msgid,
                time,
                to_nick,
            } => {
                let is_self_reply = clients
                    .nickname(buffer.as_server())
                    .is_some_and(|own| *own == to_nick);
                let should_insert_nick = config.buffer.reply.insert_nick
                    && !matches!(buffer, buffer::Upstream::Query(..))
                    && !is_self_reply;
                let suffix =
                    &config.buffer.text_input.autocomplete.completion_suffixes
                        [0];
                // Strip old nick prefix if replacing an existing reply
                if should_insert_nick && let Some(old_reply) = &self.draft_reply
                {
                    let old_prefix_str = format!("{}{suffix}", old_reply.nick);
                    let current_text = self.composer.text();
                    if current_text.starts_with(&old_prefix_str) {
                        let stripped =
                            current_text[old_prefix_str.len()..].to_string();
                        let delta = -(old_prefix_str.chars().count() as i64);
                        let cursor = adjust_cursor(
                            self.composer.content(),
                            &stripped,
                            0,
                            0,
                            delta,
                        );
                        self.composer.set_text(&stripped, cursor);
                    }
                }

                self.draft_reply = Some(input::DraftReply {
                    id: msgid,
                    time,
                    nick: to_nick.to_string(),
                    // a new reply mentions its author, even if removed before
                    mention_author: true,
                });

                // a recalled message isn't the draft until it is edited
                if self.selected_history.is_none() {
                    self.record_draft(buffer, storage);
                }

                if should_insert_nick {
                    let prefix_str = format!("{to_nick}{suffix}");
                    let current_text = self.composer.text();
                    if !current_text.starts_with(&prefix_str) {
                        let replaced = format!("{prefix_str}{current_text}");
                        let delta = prefix_str.chars().count() as i64;
                        let cursor = adjust_cursor(
                            self.composer.content(),
                            &replaced,
                            0,
                            0,
                            delta,
                        );
                        self.composer.set_text(&replaced, cursor);

                        // the inserted nick is the reply's mention
                        self.composer.insert_mention(Nick::from_str(
                            to_nick.as_str(),
                            self.composer.casemapping(),
                        ));

                        self.record_draft(buffer, storage);
                    }
                }

                if let Some(draft_reply) = &self.draft_reply {
                    let kind =
                        history::Kind::from_upstream_buffer(buffer.clone());
                    self.reply_preview = models.generate_reply_preview(
                        &kind,
                        &draft_reply.id,
                        &draft_reply.time,
                    );
                }

                (self.focus(), None)
            }
            Message::ClearDraftReply => {
                let _ = self.clear_draft_reply(buffer, storage, config);

                (self.focus(), None)
            }
            Message::RemoveMention(nick) => {
                self.remove_mention(&nick, buffer, storage);

                (self.focus(), None)
            }
            Message::ActivateFocusedControl => {
                let focused = self.focused_control.take().filter(|control| {
                    self.is_shown(control, buffer, clients, config)
                });

                match focused {
                    Some(control @ (Control::Mention(_) | Control::Reply)) => {
                        self.remove_draft_bar_item(
                            &control, buffer, clients, storage, config,
                        )
                    }
                    Some(Control::CancelUploads) => (
                        Task::batch([
                            self.focus(),
                            Task::done(Message::CancelUploads),
                        ]),
                        Some(Event::ExitFocus),
                    ),
                    Some(Control::Upload) => (
                        Task::batch([
                            self.focus(),
                            Task::done(Message::UploadFile),
                        ]),
                        Some(Event::ExitFocus),
                    ),
                    Some(Control::Input) | None => {
                        (self.focus(), Some(Event::ExitFocus))
                    }
                }
            }
            Message::RemoveFocusedControl => {
                let Some(control) = self.focused_control.clone() else {
                    return (Task::none(), None);
                };

                if !self.is_shown(&control, buffer, clients, config) {
                    self.focused_control = None;

                    return (self.focus(), Some(Event::ExitFocus));
                }

                match control {
                    Control::Mention(_) | Control::Reply => self
                        .remove_draft_bar_item(
                            &control, buffer, clients, storage, config,
                        ),
                    Control::Input
                    | Control::CancelUploads
                    | Control::Upload => (Task::none(), None),
                }
            }
            Message::JoinChannel => {
                if let Upstream::Channel(server, channel) = buffer {
                    clients.join(server, slice::from_ref(channel));
                }

                (self.focus(), None)
            }
            Message::FilehostUploadDone { id, url } => {
                self.uploading = self.uploading.saturating_sub(1);
                // ids are sequential per upload batch — resetting when idle
                if self.uploading == 0 {
                    self.next_upload_id = 0;
                }

                let focus_task = if self.uploading == 0
                    && self.focused_control == Some(Control::CancelUploads)
                {
                    let next = if self.is_shown(
                        &Control::Upload,
                        buffer,
                        clients,
                        config,
                    ) {
                        Control::Upload
                    } else {
                        Control::Input
                    };

                    self.focus_control(next)
                } else {
                    Task::none()
                };

                let ghost = upload_ghost(id);

                self.composer.modify(|content| {
                    replace_ghost_with_url(content, ghost, url);
                });
                self.record_draft(buffer, storage);

                (focus_task, None)
            }
            Message::Kill(kill, save_to_clipboard) => {
                let task = self.composer.modify(|content| {
                    text_editor_key_bindings::perform_kill(
                        content,
                        kill,
                        save_to_clipboard,
                        config.buffer.text_input.kill_to_clipboard,
                    )
                });

                (task, None)
            }
            Message::Action(action) => {
                if (in_focus_mode || self.focused_control.is_some())
                    && matches!(action, text_editor::Action::Click(_, _))
                {
                    self.focused_control = None;

                    return (Task::none(), Some(Event::ExitFocus));
                }

                self.composer.perform(action.clone());

                match &action {
                    text_editor::Action::Edit(_) => {
                        self.parse_lines_and_maybe_send_typing_status(
                            buffer, clients, config,
                        );

                        let cursor = self.composer.content().cursor();

                        self.notice = None;
                        self.selected_history = None;

                        if let Some(line) = self
                            .composer
                            .content()
                            .line(cursor.position.line)
                            .map(|line| line.text)
                        {
                            let users =
                                buffer.as_channel().and_then(|channel| {
                                    clients.get_channel_users(
                                        buffer.as_server(),
                                        channel,
                                    )
                                });
                            let topic = buffer
                                .as_channel()
                                .and_then(|channel| {
                                    clients.get_channel_topic(
                                        buffer.as_server(),
                                        channel,
                                    )
                                })
                                .and_then(|topic| topic.raw.as_deref());
                            let last_seen = storage.get_last_seen(buffer);
                            let filters =
                                FilterChain::borrow(storage.get_filters());
                            let is_connected = clients
                                .get_server_is_connected(buffer.as_server());
                            let isupport =
                                clients.get_isupport_ref(buffer.as_server());
                            let features =
                                clients.get_features_ref(buffer.as_server());

                            self.completion.process(
                                &line,
                                cursor.position.index,
                                cursor.selection.is_some(),
                                clients.nickname(buffer.as_server()),
                                users,
                                filters,
                                last_seen,
                                clients.get_channels(buffer.as_server()),
                                current_target.as_ref(),
                                topic,
                                buffer.as_server(),
                                is_connected,
                                isupport,
                                features,
                                config,
                            );

                            let actions = self
                                .completion
                                .complete_emoji(&line, cursor.position.index);

                            let mention = matches!(
                                action,
                                text_editor::Action::Edit(
                                    text_editor::Edit::Insert(' ')
                                )
                            )
                            .then(|| {
                                completion::complete_typed_mention(
                                    &line,
                                    cursor.position.index,
                                    clients.get_server_casemapping_or_default(
                                        buffer.as_server(),
                                    ),
                                    users,
                                    filters,
                                    buffer.as_channel(),
                                    buffer.as_server(),
                                    clients.get_server_chantypes_or_default(
                                        buffer.as_server(),
                                    ),
                                    config,
                                )
                            })
                            .flatten();

                            self.set_notice(cursor.position.line);

                            if let Some(actions) = actions {
                                self.composer.perform_all(actions);
                            }

                            if let Some((nick, actions)) = mention {
                                self.composer.perform_all(actions);
                                self.composer.insert_mention(nick);

                                self.reparse_if_changed(
                                    buffer, clients, config,
                                );
                                self.process_completion_and_notice(
                                    buffer, clients, storage, config,
                                );
                            }
                        }

                        self.maybe_send_typing_status(buffer, clients);

                        self.record_draft(buffer, storage);

                        (Task::none(), None)
                    }
                    text_editor::Action::Move(_)
                    | text_editor::Action::Click(_, _)
                    | text_editor::Action::Drag(_)
                    | text_editor::Action::Select(_)
                    | text_editor::Action::SelectWord
                    | text_editor::Action::SelectLine
                    | text_editor::Action::SelectAll => {
                        self.process_completion_and_notice(
                            buffer, clients, storage, config,
                        );

                        (Task::none(), None)
                    }
                    _ => (Task::none(), None),
                }
            }
        }
    }

    // TODO: Create a parse_line variant that updates only a single line's
    // parsed update (and any following lines whose parsed value might change)
    fn reparse_if_changed(
        &mut self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        config: &Config,
    ) {
        if self.parsed_revision != Some(self.composer.revision()) {
            self.parse_lines(buffer, clients, config);
        }
    }

    fn parse_lines(
        &mut self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        config: &Config,
    ) {
        self.parsed_revision = Some(self.composer.revision());

        let nickname = clients.nickname(buffer.as_server());
        let in_channel = buffer.as_channel().map(|target| {
            clients
                .get_channels(buffer.as_server())
                .any(|channel| target == channel)
        });
        let mode = buffer.as_channel().and_then(|target| {
            clients.get_channel_mode(buffer.as_server(), target)
        });
        let is_connected = clients.get_server_is_connected(buffer.as_server());
        let isupport = clients.get_isupport_ref(buffer.as_server());
        let capabilities = clients.get_capabilities_ref(buffer.as_server());
        let features = clients.get_features_ref(buffer.as_server());
        let filehost = clients.get_filehost(buffer.as_server());
        let relay_bytes = clients.get_relay_bytes(buffer.as_server());

        if self.composer.text().is_empty() {
            self.parsed = Vec::new();
            return;
        }

        let auto_format = if mode.is_some_and(|m| m.contains("c")) {
            &AutoFormat::ForceDisabled
        } else {
            &config.buffer.text_input.auto_format
        };

        let text = self.composer.text();
        let casemapping = self.composer.casemapping();

        self.parsed = input_lines(text)
            .scan(None, |open_code_fence: &mut Option<CodeFence>, text| {
                let line = if text.is_empty()
                    && !capabilities.contains_multiline_limits()
                {
                    // Send a space to emulate an empty line
                    Cow::Owned(String::from(' '))
                } else {
                    Cow::Borrowed(text)
                };

                let parsed = input::parse(
                    buffer.clone(),
                    auto_format,
                    &line,
                    open_code_fence.as_ref(),
                    nickname,
                    in_channel,
                    is_connected,
                    isupport,
                    capabilities,
                    features,
                    filehost,
                    relay_bytes,
                    config,
                );

                let message_start = input::message_start(
                    text,
                    &parsed,
                    open_code_fence.as_ref(),
                    casemapping,
                    config,
                );

                if open_code_fence.is_some() {
                    if parsed
                        .as_ref()
                        .ok()
                        .and_then(|parsed| parsed.code_fence())
                        .is_some()
                    {
                        *open_code_fence = None;
                    }
                } else if let Some(code_fence) =
                    parsed.as_ref().ok().and_then(|parsed| parsed.code_fence())
                {
                    *open_code_fence = Some(code_fence.clone());
                }

                Some(ParsedLine {
                    message_start,
                    result: parsed,
                })
            })
            .collect();
    }

    fn insert_upload_ghost(&mut self, id: u32) {
        // TODO (casper): Can we do better here? What does other programs do?
        let ghost = upload_ghost(id);
        let content = self.composer.text();
        let cursor = self.composer.content().cursor();
        let cursor_char = line_index_to_char(
            self.composer.content(),
            cursor.position.line,
            cursor.position.index,
        );

        // if the ghost would be inserted directly adjacent to a word,
        // pad it with a space so it doesn't run into surrounding text.
        let prefix = if cursor.selection.is_none()
            && cursor_char > 0
            && content
                .chars()
                .nth(cursor_char - 1)
                .is_some_and(|c| !c.is_whitespace())
        {
            " "
        } else {
            ""
        };

        let suffix = if cursor.selection.is_none()
            && let Some(ch) = content.chars().nth(cursor_char)
            && !ch.is_whitespace()
        {
            " "
        } else {
            ""
        };

        let insert = format!("{prefix}{ghost}{suffix}");

        self.composer.perform(text_editor::Action::Edit(
            text_editor::Edit::Paste(std::sync::Arc::new(insert)),
        ));
        self.composer.modify(reset_undo_history);
    }

    fn schedule_debounce(revision: u64) -> Task<Message> {
        Task::perform(time::sleep(MENTION_DEBOUNCE), move |()| {
            Message::MentionsDebounced(revision)
        })
    }

    fn schedule_anim_tick() -> Task<Message> {
        Task::perform(time::sleep(Duration::from_millis(50)), |()| {
            Message::UploadAnimTick
        })
    }

    fn close_context_menu(
        tasks: Vec<Task<Message>>,
    ) -> (Task<Message>, Option<Event>) {
        (
            Task::batch(
                vec![context_menu::close(convert::identity).discard()]
                    .into_iter()
                    .chain(tasks)
                    .collect::<Vec<_>>(),
            ),
            None,
        )
    }

    fn send_input_lines(
        &mut self,
        mut lines: VecDeque<OutgoingLine>,
        buffer: &Upstream,
        clients: &mut client::Map,
        buffers_context: &dyn BuffersContext,
        focused_window: &Option<iced::window::Id>,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> (Task<Message>, Option<Event>) {
        let (send_count, line_count) = if let Some(multiline_limits) =
            clients.get_multiline_limits(buffer.as_server())
            && let Some(target) = buffer.target().as_ref()
        {
            let casemapping =
                clients.get_server_casemapping_or_default(buffer.as_server());

            let mut multiline_byte_count = 0;
            let mut multiline_line_count = 0;
            let mut multiline_batch_kind = None;
            let mut multiline_concat_bytes = 0;

            let max_lines = if let Some(max_lines) = multiline_limits.max_lines
            {
                max_lines.min(lines.len())
            } else {
                lines.len()
            };

            let send_count = lines
                .iter()
                .take(max_lines)
                .position(|line| {
                    if let Some((text, batch_kind)) =
                        line.parsed.multiline_content(casemapping)
                    {
                        if let Some(multiline_batch_kind) = multiline_batch_kind
                        {
                            if batch_kind != multiline_batch_kind {
                                return true;
                            }
                        } else {
                            multiline_batch_kind = Some(batch_kind);
                            multiline_concat_bytes =
                                MultilineLimits::concat_bytes(
                                    clients.get_relay_bytes(buffer.as_server()),
                                    batch_kind,
                                    target.as_str(),
                                );
                        }

                        multiline_byte_count += text.len();

                        if multiline_byte_count > multiline_limits.max_bytes {
                            true
                        } else if let Some(max_lines) =
                            multiline_limits.max_lines
                            && multiline_concat_bytes > 0
                        {
                            multiline_line_count += multiline_concat_lines(
                                multiline_concat_bytes,
                                text,
                            )
                            .len();

                            multiline_line_count > max_lines
                        } else {
                            false
                        }
                    } else {
                        true
                    }
                })
                .map_or(max_lines, |position| position.max(1));

            (send_count, multiline_line_count)
        } else {
            (1.min(lines.len()), 1.min(lines.len()))
        };

        let remaining_lines = lines.split_off(send_count);

        let (send_task, event) = if line_count > 1 {
            self.send_input_line_batch(
                lines,
                buffer,
                clients,
                buffers_context,
                focused_window,
                storage,
                config,
            )
        } else if let Some(line) = lines.pop_front() {
            self.send_input_line(
                line.parsed,
                &line.mentions,
                buffer,
                clients,
                buffers_context,
                focused_window,
                storage,
                config,
            )
        } else {
            return (Task::none(), None);
        };

        if remaining_lines.is_empty() {
            return (send_task, event);
        }

        let delay =
            Duration::from_millis(config.buffer.text_input.send_line_delay);
        let next_message = Message::SendLines {
            buffer: buffer.clone(),
            lines: remaining_lines,
        };
        let next_task = if delay.is_zero() {
            Task::done(next_message)
        } else {
            Task::perform(time::sleep(delay), move |()| next_message)
        };

        (send_task.chain(next_task), event)
    }

    fn send_input_line_batch(
        &mut self,
        lines: VecDeque<OutgoingLine>,
        buffer: &Upstream,
        clients: &mut client::Map,
        buffers_context: &dyn BuffersContext,
        focused_window: &Option<iced::window::Id>,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> (Task<Message>, Option<Event>) {
        // messages in the batch inherit the opening BATCH's mentions
        let mentions =
            if clients.get_server_can_send_mentions(buffer.as_server()) {
                self.with_reply_mention(
                    clients.nickname(buffer.as_server()),
                    lines.iter().flat_map(|line| &line.mentions),
                )
            } else {
                vec![]
            };

        let inputs = lines
            .into_iter()
            .filter_map(|line| match line.parsed {
                input::Parsed::Internal(_) | input::Parsed::CodeFence(_) => {
                    None
                }
                input::Parsed::Input(input) => Some(input),
            })
            .collect::<Vec<_>>();

        let commands = inputs
            .into_iter()
            .filter_map(|input| data::Input::into_command(input, buffer))
            .collect::<Vec<_>>();

        let tags = message::ClientTags {
            reply_to: self
                .draft_reply
                .as_ref()
                .map(|input::DraftReply { id, .. }| id),
            mentions: &mentions,
        };

        let storage_update = clients.send_multiline_batch_from_buffer(
            buffer,
            commands,
            tags,
            storage.get_reroute_rules(),
            TokenPriority::User,
        );

        if let Some(storage_update) = storage_update {
            storage.write(
                vec![storage_update],
                clients,
                buffers_context,
                focused_window,
                config,
            );
        }

        self.reply_preview = None;
        self.draft_reply = None;

        (
            Task::none(),
            Some(Event::InputSent {
                open_buffers: vec![],
                was_join_command: false,
            }),
        )
    }

    fn send_input_line(
        &mut self,
        parsed: input::Parsed,
        mentions: &[Nick],
        buffer: &buffer::Upstream,
        clients: &mut client::Map,
        buffers_context: &dyn BuffersContext,
        focused_window: &Option<iced::window::Id>,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> (Task<Message>, Option<Event>) {
        // a reply belongs to the next message to this buffer, not to commands
        // or messages sent elsewhere
        let is_message = parsed.is_message_to_buffer(
            clients.get_server_casemapping_or_default(buffer.as_server()),
        );

        let input = match parsed {
            input::Parsed::Internal(command) => {
                match command {
                    command::Internal::OpenBuffers(targets) => {
                        return (
                            Task::none(),
                            Some(Event::OpenBuffers {
                                server: buffer.as_server().clone(),
                                targets: targets
                                    .into_iter()
                                    .map(|target| match target {
                                        Target::Channel(_) => (
                                            target,
                                            config
                                                .actions
                                                .buffer
                                                .message_channel,
                                        ),
                                        Target::Query(_) => (
                                            target,
                                            config.actions.buffer.message_user,
                                        ),
                                    })
                                    .collect(),
                            }),
                        );
                    }
                    command::Internal::ShowBuffers(targets) => {
                        return (
                            Task::none(),
                            Some(Event::ShowBuffers {
                                server: buffer.as_server().clone(),
                                targets: targets
                                    .into_iter()
                                    .map(|target| match target {
                                        Target::Channel(_) => (
                                            target,
                                            config
                                                .actions
                                                .buffer
                                                .message_channel,
                                        ),
                                        Target::Query(_) => (
                                            target,
                                            config.actions.buffer.message_user,
                                        ),
                                    })
                                    .collect(),
                            }),
                        );
                    }
                    command::Internal::LeaveBuffers(targets, reason) => {
                        return (
                            Task::none(),
                            Some(Event::LeaveBuffers { targets, reason }),
                        );
                    }
                    command::Internal::Detach(channels) => {
                        return (
                            Task::none(),
                            Some(Event::LeaveBuffers {
                                targets: channels
                                    .into_iter()
                                    .map(Target::Channel)
                                    .collect(),
                                reason: Some("detach".to_string()),
                            }),
                        );
                    }
                    command::Internal::Hop(first, rest) => {
                        let has_channel_argument =
                            first.as_ref().is_some_and(|s| s.starts_with('#'));

                        // Channel to join, either from first argument or buffer channel
                        let target_channel = if has_channel_argument {
                            // Use first argument as channel.
                            first.clone()
                        } else {
                            // If first argument isn't a channel, we use buffer channel
                            buffer
                                .as_channel()
                                .map(|chan| chan.as_str().to_string())
                        };

                        // If we don't have a target channel for some reason we return
                        let Some(target_channel) = target_channel else {
                            return (Task::none(), None);
                        };

                        let message = if has_channel_argument {
                            // If first argument is a channel, we use second argument as message
                            rest
                        } else {
                            // Otherwise we use both arguments
                            match (first.as_deref(), rest.as_deref()) {
                                (Some(a), Some(b)) => Some(format!("{a} {b}")),
                                (Some(a), None) => Some(a.to_string()),
                                (None, Some(b)) => Some(b.to_string()),
                                (None, None) => None,
                            }
                        };

                        // Part channel. Might not exist if we execute on a query/server.
                        let part_command = buffer
                            .as_channel()
                            .filter(|channel| {
                                clients.contains_channel(
                                    buffer.as_server(),
                                    channel,
                                )
                            })
                            .map(|channel| {
                                command::Irc::Part(
                                    channel.as_str().to_string(),
                                    message,
                                )
                            });

                        // Send part command.
                        if let Some(part_command) = part_command {
                            clients.send_from_buffer(
                                buffer,
                                part_command,
                                message::ClientTags::default(),
                                None,
                                TokenPriority::User,
                            );
                        }

                        // Create a delay task that will execute the join after waiting
                        let buffer_clone = buffer.clone();
                        let target_channel_clone = target_channel.clone();

                        let delayed_join_task = Task::perform(
                            time::sleep(Duration::from_millis(100)),
                            move |()| Message::SendCommand {
                                buffer: buffer_clone,
                                command: command::Irc::Join(
                                    target_channel_clone,
                                    None,
                                ),
                            },
                        );

                        let chantypes = clients
                            .get_server_chantypes_or_default(
                                buffer.as_server(),
                            );
                        let statusmsg = clients
                            .get_server_statusmsg_or_default(
                                buffer.as_server(),
                            );
                        let casemapping = clients
                            .get_server_casemapping_or_default(
                                buffer.as_server(),
                            );

                        let target = Target::parse(
                            target_channel.as_str(),
                            chantypes,
                            statusmsg,
                            casemapping,
                        );

                        let event = has_channel_argument.then(|| {
                            let buffer_action = match buffer {
                                // If it's a channel, we want to replace it when hopping to a new channel.
                                Upstream::Channel(..) => {
                                    BufferAction::ReplacePane
                                }
                                // If it's a server or query, we want to follow config for actions.
                                Upstream::Server(..) | Upstream::Query(..) => {
                                    config.actions.buffer.message_channel
                                }
                            };

                            // replaced channel is closed so its PART doesnt keep it open
                            if let Some(channel) =
                                buffer.as_channel().filter(|channel| {
                                    target.as_channel() != Some(*channel)
                                })
                            {
                                storage.show_in_sidebar(
                                    history::Kind::Channel(
                                        buffer.as_server().clone(),
                                        channel.clone(),
                                    ),
                                    false,
                                );
                            }

                            Event::OpenBuffers {
                                server: buffer.as_server().clone(),
                                targets: vec![(target, buffer_action)],
                            }
                        });

                        return (delayed_join_task, event);
                    }
                    command::Internal::ChannelDiscovery => {
                        return (
                            Task::none(),
                            Some(Event::OpenInternalBuffer(
                                buffer::Internal::ChannelDiscovery(Some(
                                    buffer.as_server().clone(),
                                )),
                            )),
                        );
                    }
                    command::Internal::Search(query) => {
                        let query = (!query.is_empty()).then_some(query);

                        return (
                            Task::none(),
                            Some(Event::OpenInternalBuffer(
                                buffer::Internal::Search(query),
                            )),
                        );
                    }
                    command::Internal::Delay(_) => {
                        return (Task::none(), None);
                    }
                    command::Internal::ClearBuffer => {
                        let kind = history::Kind::from(buffer.clone());

                        storage.clear_model(kind);

                        return (Task::none(), None);
                    }
                    command::Internal::SysInfo => {
                        return (
                            iced::system::information()
                                .map(Message::SysInfoReceived),
                            None,
                        );
                    }
                    command::Internal::Connect(server) => {
                        return (Task::none(), Some(Event::OpenServer(server)));
                    }
                    command::Internal::Reconnect => {
                        return (
                            Task::none(),
                            Some(Event::Reconnect(buffer.as_server().clone())),
                        );
                    }
                    command::Internal::Upload(_)
                        if !config.filehost.enabled =>
                    {
                        return (Task::none(), None);
                    }
                    command::Internal::Upload(path) => {
                        let file_path = std::path::PathBuf::from(&path);
                        if !file_path.exists() {
                            self.notice = Some(Notice::Error(format!(
                                "file not found: {path}"
                            )));
                            return (Task::none(), None);
                        }
                        let (handle, registration) =
                            futures::future::AbortHandle::new_pair();
                        self.upload_abort_handles.push(handle);
                        let was_idle = self.uploading == 0;
                        self.uploading += 1;
                        self.next_upload_id += 1;
                        let id = self.next_upload_id;
                        if buffer.target().is_some() {
                            self.insert_upload_ghost(id);
                            self.record_draft(buffer, storage);
                        }
                        let anim = was_idle
                            .then(Self::schedule_anim_tick)
                            .unwrap_or_else(Task::none);
                        let event = Event::FilehostUpload {
                            server: buffer.as_server().clone(),
                            target: buffer.target(),
                            file_paths: vec![file_path],
                            upload_ids: vec![id],
                            abort_registrations: vec![registration],
                        };
                        return (anim, Some(event));
                    }
                    command::Internal::Exec(command) => {
                        if !config.buffer.commands.exec.enabled {
                            self.notice = Some(Notice::Error(
                                input::Error::Command(
                                    command::Error::CommandNotEnabled {
                                        command: "exec",
                                    },
                                )
                                .to_string(),
                            ));

                            return (Task::none(), None);
                        }

                        let buffer = buffer.clone();
                        let exec = config.buffer.commands.exec.clone();

                        return (
                            Task::perform(
                                execute_shell_command(
                                    command,
                                    exec.timeout,
                                    exec.max_output_bytes,
                                ),
                                move |result| Message::ExecFinished {
                                    buffer,
                                    result,
                                },
                            ),
                            None,
                        );
                    }
                }
            }
            input::Parsed::Input(input) => input,
            input::Parsed::CodeFence(_) => {
                return (Task::none(), None);
            }
        };

        let (open_buffers, was_join_command) =
            if let Some(command::Irc::Join(targets, _)) = input.command() {
                let chantypes =
                    clients.get_server_chantypes_or_default(buffer.as_server());
                let statusmsg =
                    clients.get_server_statusmsg_or_default(buffer.as_server());
                let casemapping = clients
                    .get_server_casemapping_or_default(buffer.as_server());

                (
                    targets
                        .split(',')
                        .filter_map(|target| {
                            let target = Target::parse(
                                target,
                                chantypes,
                                statusmsg,
                                casemapping,
                            );

                            matches!(target, Target::Channel(_)).then_some((
                                target,
                                config.actions.buffer.join_channel,
                            ))
                        })
                        .collect(),
                    true,
                )
            } else {
                (vec![], false)
            };

        let storage_updates = if let Some(command) = input.into_command(buffer)
        {
            let mentions =
                if !clients.get_server_can_send_mentions(buffer.as_server()) {
                    vec![]
                } else if is_message {
                    self.with_reply_mention(
                        clients.nickname(buffer.as_server()),
                        mentions,
                    )
                } else {
                    mentions.to_vec()
                };

            clients.send_from_buffer(
                buffer,
                command,
                message::ClientTags {
                    reply_to: self
                        .draft_reply
                        .as_ref()
                        .filter(|_| is_message)
                        .map(|input::DraftReply { id, .. }| id),
                    mentions: &mentions,
                },
                Some(storage.get_reroute_rules()),
                TokenPriority::User,
            )
        } else {
            vec![]
        };

        if !storage_updates.is_empty() {
            storage.write(
                storage_updates,
                clients,
                buffers_context,
                focused_window,
                config,
            );
        }

        if is_message {
            self.reply_preview = None;
            self.draft_reply = None;
        }

        (
            Task::none(),
            Some(Event::InputSent {
                open_buffers,
                was_join_command,
            }),
        )
    }

    pub fn process_completion_and_notice(
        &mut self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        storage: &storage::Manager,
        config: &Config,
    ) {
        let cursor = self.composer.content().cursor();

        if let Some(line) = self
            .composer
            .content()
            .line(cursor.position.line)
            .map(|line| line.text)
        {
            let current_target = buffer.target();
            let users = buffer.as_channel().and_then(|channel| {
                clients.get_channel_users(buffer.as_server(), channel)
            });
            let topic = buffer
                .as_channel()
                .and_then(|channel| {
                    clients.get_channel_topic(buffer.as_server(), channel)
                })
                .and_then(|topic| topic.raw.as_deref());
            let last_seen = storage.get_last_seen(buffer);
            let filters = FilterChain::borrow(storage.get_filters());
            let is_connected =
                clients.get_server_is_connected(buffer.as_server());
            let isupport = clients.get_isupport_ref(buffer.as_server());
            let features = clients.get_features_ref(buffer.as_server());

            self.completion.process(
                &line,
                cursor.position.index,
                cursor.selection.is_some(),
                clients.nickname(buffer.as_server()),
                users,
                filters,
                last_seen,
                clients.get_channels(buffer.as_server()),
                current_target.as_ref(),
                topic,
                buffer.as_server(),
                is_connected,
                isupport,
                features,
                config,
            );

            // Reset notice state
            self.notice = None;

            self.set_notice(cursor.position.line);
        }
    }

    fn on_completion(
        &mut self,
        buffer: &buffer::Upstream,
        storage: &mut storage::Manager,
        actions: Vec<text_editor::Action>,
        record_draft: bool,
    ) -> (Task<Message>, Option<Event>) {
        self.composer.perform_all(actions);

        if record_draft {
            self.record_draft(buffer, storage);
        }

        (Task::none(), None)
    }

    fn on_history_navigation(
        &mut self,
        buffer: &buffer::Upstream,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
        draft: &input::Draft,
        record_draft: bool,
    ) -> (Task<Message>, Option<Event>) {
        // update the input content
        self.composer.load(draft);

        if record_draft {
            self.record_draft(buffer, storage);
        }

        self.parse_lines_and_maybe_send_typing_status(buffer, clients, config);

        // Cursor movement above does not always trigger an Action::Move
        self.process_completion_and_notice(buffer, clients, storage, config);

        (Task::none(), None)
    }

    pub fn focus(&self) -> Task<Message> {
        let input_id = self.input_id.clone();

        operation::is_focused(input_id.clone()).then(move |is_focused| {
            if is_focused {
                Task::none()
            } else {
                operation::focus(input_id.clone())
            }
        })
    }

    pub fn reset(&mut self) {
        self.notice = None;
        self.completion = Completion::default();
        self.selected_history = None;
    }

    pub fn insert_user(
        &mut self,
        nick: Nick,
        buffer: buffer::Upstream,
        clients: &client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) {
        let autocomplete = &config.buffer.text_input.autocomplete;

        self.composer.set_casemapping(
            clients.get_server_casemapping_or_default(buffer.as_server()),
        );

        let cursor_position = self.composer.content().cursor().position;

        let insert_text = if let Some(line) = self
            .composer
            .content()
            .line(cursor_position.line)
            .map(|line| line.text)
        {
            if cursor_position.index == 0 {
                let suffix_range = cursor_position.index
                    ..cursor_position.index
                        + autocomplete.completion_suffixes[0].len();

                if line.get(suffix_range).is_some_and(|text| {
                    text == autocomplete.completion_suffixes[0]
                }) {
                    format!("{nick}")
                } else {
                    format!("{nick}{}", autocomplete.completion_suffixes[0])
                }
            } else {
                let suffix_range = cursor_position.index
                    ..cursor_position.index
                        + autocomplete.completion_suffixes[1].len();

                if line
                    .chars()
                    .nth(cursor_position.index - 1)
                    .is_some_and(|c| c == ' ')
                {
                    if line.get(suffix_range).is_some_and(|text| {
                        text == autocomplete.completion_suffixes[1]
                    }) {
                        format!("{nick}")
                    } else {
                        format!("{nick}{}", autocomplete.completion_suffixes[1])
                    }
                } else if line.get(suffix_range).is_some_and(|text| {
                    text == autocomplete.completion_suffixes[1]
                }) {
                    format!(" {nick}")
                } else {
                    format!(" {nick}{}", autocomplete.completion_suffixes[1])
                }
            }
        } else {
            format!("{nick}")
        };

        self.composer.perform(text_editor::Action::Edit(
            text_editor::Edit::Paste(std::sync::Arc::new(insert_text)),
        ));

        // a nick picked from the user list is meant as a mention
        self.composer.insert_mention(nick);
        self.add_typed_mentions(&buffer, clients, config);

        self.reparse_if_changed(&buffer, clients, config);
        self.record_draft(&buffer, storage);
    }

    pub fn escape(
        &mut self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> bool {
        if self.completion.picker_shown(config) {
            return self.completion.close_picker();
        }

        self.flush_mentions(buffer, clients, config);

        if self.remove_mention_before_cursor(buffer, clients, storage, config) {
            self.completion.close_picker();

            return true;
        }

        self.completion.close_picker()
            || self.clear_draft_reply(buffer, storage, config)
    }

    fn remove_mention_before_cursor(
        &mut self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> bool {
        // without server support, mentions come from the text alone
        if !clients.get_server_can_send_mentions(buffer.as_server()) {
            return false;
        }

        self.reparse_if_changed(buffer, clients, config);

        let suffixes =
            &config.buffer.text_input.autocomplete.completion_suffixes;
        let separators = suffixes
            .iter()
            .map(String::as_str)
            .chain([" "])
            .collect::<Vec<_>>();

        let Some(nick) = self
            .composer
            .mention_before_cursor(&self.message_starts(), &separators)
        else {
            return false;
        };

        self.remove_mention(&nick, buffer, storage);

        true
    }

    fn remove_mention(
        &mut self,
        nick: &Nick,
        buffer: &buffer::Upstream,
        storage: &mut storage::Manager,
    ) {
        self.composer.remove_mention(nick);

        if let Some(reply) = &mut self.draft_reply
            && Nick::from_str(&reply.nick, self.composer.casemapping()) == *nick
        {
            reply.mention_author = false;
        }

        self.record_draft(buffer, storage);
    }

    fn record_draft(
        &self,
        buffer: &buffer::Upstream,
        storage: &mut storage::Manager,
    ) {
        storage.record_draft(RawInput {
            buffer: buffer.clone(),
            draft: self.composer.draft().clone(),
            reply: self.draft_reply.clone(),
        });
    }

    fn track_mention(
        &mut self,
        entry: &completion::Entry,
        buffer: &buffer::Upstream,
        clients: &client::Map,
    ) {
        // `append_suffix` is false when cycling back to the original prompt
        let completion::Entry::Word {
            next,
            append_suffix: true,
        } = entry
        else {
            return;
        };

        let nick = Nick::from_str(next, self.composer.casemapping());

        if user_lookup(buffer, clients).get(nick.clone()).is_none() {
            return;
        }

        self.composer.insert_mention(nick);
    }

    /// nicknames each line of the draft mentions, in `users`
    ///
    /// without server support for mentions, receivers find them by searching
    /// the text for their nickname, so any nickname typed in any case counts
    fn mentions_by_line(
        &self,
        users: UserLookup<'_>,
        can_send_mentions: bool,
        config: &Config,
    ) -> Vec<Vec<Nick>> {
        let lookup =
            typed_nick_lookup(config, users, self.composer.casemapping());

        self.composer.mentions_by_line(
            &self.message_starts(),
            (!can_send_mentions).then_some(&lookup),
        )
    }

    fn message_starts(&self) -> Vec<Option<usize>> {
        self.parsed.iter().map(|line| line.message_start).collect()
    }

    fn flush_mentions(
        &mut self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        config: &Config,
    ) {
        self.composer.end_debounce();
        self.add_typed_mentions(buffer, clients, config);
    }

    fn add_typed_mentions(
        &mut self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        config: &Config,
    ) -> bool {
        let lookup = typed_nick_lookup(
            config,
            user_lookup(buffer, clients),
            self.composer.casemapping(),
        );

        self.composer.add_typed_mentions(
            (config.buffer.mentions.mode == mentions::Mode::Implicit)
                .then_some(&lookup),
        )
    }

    fn draft_bar_items(
        &self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        config: &Config,
    ) -> Vec<Control> {
        let can_send_mentions =
            clients.get_server_can_send_mentions(buffer.as_server());

        let mentions = if can_send_mentions && config.buffer.mentions.show_bar {
            self.with_reply_mention(
                clients.nickname(buffer.as_server()),
                self.mentions_by_line(
                    user_lookup(buffer, clients),
                    can_send_mentions,
                    config,
                )
                .iter()
                .flatten(),
            )
        } else {
            vec![]
        };

        mentions
            .into_iter()
            .map(Control::Mention)
            .chain(self.reply_preview.is_some().then_some(Control::Reply))
            .collect()
    }

    fn control_rows(
        &self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        config: &Config,
    ) -> [Vec<Control>; 2] {
        let has_filehost = clients.get_filehost(buffer.as_server()).is_some();

        let input_row = [
            Some(Control::Input),
            (has_filehost && self.uploading > 0)
                .then_some(Control::CancelUploads),
            (has_filehost && config.filehost.button())
                .then_some(Control::Upload),
        ]
        .into_iter()
        .flatten()
        .collect();

        [self.draft_bar_items(buffer, clients, config), input_row]
    }

    pub fn focused_control(&self) -> Control {
        self.focused_control.clone().unwrap_or(Control::Input)
    }

    pub fn control_focused(&self) -> bool {
        self.focused_control.is_some()
    }

    pub fn clear_control_focus(&mut self) -> bool {
        self.focused_control.take().is_some()
    }

    pub fn focus_control(&mut self, control: Control) -> Task<Message> {
        if control == Control::Input {
            self.focused_control = None;

            self.focus()
        } else {
            self.focused_control = Some(control);

            iced::advanced::widget::operate(
                iced::advanced::widget::operation::focusable::unfocus(),
            )
        }
    }

    pub fn first_draft_bar_control(
        &self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        config: &Config,
    ) -> Option<Control> {
        self.draft_bar_items(buffer, clients, config)
            .into_iter()
            .next()
    }

    fn is_shown(
        &self,
        control: &Control,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        config: &Config,
    ) -> bool {
        self.control_rows(buffer, clients, config)
            .iter()
            .any(|row| row.contains(control))
    }

    pub fn navigate_from(
        &self,
        from: &Control,
        direction: FocusDirection,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        config: &Config,
    ) -> Option<Control> {
        let rows = self.control_rows(buffer, clients, config);

        let Some((row, index)) =
            rows.iter().enumerate().find_map(|(row, controls)| {
                controls
                    .iter()
                    .position(|control| control == from)
                    .map(|index| (row, index))
            })
        else {
            return Some(Control::Input);
        };

        let same_end = |controls: &[Control]| {
            if from.is_right() {
                controls.iter().rev().find(|control| control.is_right())
            } else {
                controls.iter().find(|control| !control.is_right())
            }
            .cloned()
        };

        match (direction, row) {
            (FocusDirection::Left, _) => {
                Some(rows[row][index.saturating_sub(1)].clone())
            }
            (FocusDirection::Right, _) => {
                Some(rows[row][(index + 1).min(rows[row].len() - 1)].clone())
            }
            (FocusDirection::Up, 0) => None,
            // the input spans the row, so any control above it will do
            (FocusDirection::Up, _) if *from == Control::Input => {
                same_end(&rows[0]).or_else(|| rows[0].first().cloned())
            }
            (FocusDirection::Up, _) => same_end(&rows[0]),
            (FocusDirection::Down, 0) => {
                same_end(&rows[1]).or(Some(Control::Input))
            }
            (FocusDirection::Down, _) => Some(Control::Input),
        }
    }

    fn remove_draft_bar_item(
        &mut self,
        item: &Control,
        buffer: &buffer::Upstream,
        clients: &client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> (Task<Message>, Option<Event>) {
        let position = self
            .draft_bar_items(buffer, clients, config)
            .iter()
            .position(|candidate| candidate == item);

        match item {
            Control::Mention(nick) => {
                self.remove_mention(nick, buffer, storage);
            }
            Control::Reply => {
                let _ = self.clear_draft_reply(buffer, storage, config);
            }
            Control::Input | Control::CancelUploads | Control::Upload => {}
        }

        self.reparse_if_changed(buffer, clients, config);

        let remaining = self.draft_bar_items(buffer, clients, config);
        self.focused_control = position
            .and_then(|position| {
                remaining.get(position).or_else(|| remaining.last())
            })
            .cloned();

        if self.focused_control.is_some() {
            (Task::none(), None)
        } else {
            (self.focus(), Some(Event::ExitFocus))
        }
    }

    /// `mentions` along with the nickname being replied to
    fn with_reply_mention<'a>(
        &self,
        our_nick: Option<&Nick>,
        mentions: impl IntoIterator<Item = &'a Nick>,
    ) -> Vec<Nick> {
        self.reply_mention(our_nick)
            .into_iter()
            .chain(mentions.into_iter().cloned())
            .unique()
            .collect()
    }

    fn reply_mention(&self, our_nick: Option<&Nick>) -> Option<Nick> {
        self.draft_reply
            .as_ref()
            .filter(|reply| reply.mention_author)
            .map(|reply| {
                Nick::from_str(&reply.nick, self.composer.casemapping())
            })
            .filter(|nick| Some(nick) != our_nick)
    }

    fn clear_draft_reply(
        &mut self,
        buffer: &buffer::Upstream,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> bool {
        self.reply_preview = None;

        if self.draft_reply.is_some() {
            if config.buffer.reply.insert_nick
                && !matches!(buffer, buffer::Upstream::Query(..))
                && let Some(draft_reply) = &self.draft_reply
            {
                let suffix =
                    &config.buffer.text_input.autocomplete.completion_suffixes
                        [0];
                let prefix_str = format!("{}{suffix}", draft_reply.nick);
                let current_text = self.composer.text();
                if current_text.starts_with(&prefix_str) {
                    let stripped = current_text[prefix_str.len()..].to_string();
                    let delta = -(prefix_str.chars().count() as i64);
                    let cursor = adjust_cursor(
                        self.composer.content(),
                        &stripped,
                        0,
                        0,
                        delta,
                    );
                    self.composer.set_text(&stripped, cursor);
                }
            }

            self.draft_reply = None;

            self.record_draft(buffer, storage);

            true
        } else {
            false
        }
    }

    fn parse_lines_and_maybe_send_typing_status(
        &mut self,
        buffer: &buffer::Upstream,
        clients: &mut client::Map,
        config: &Config,
    ) {
        self.parse_lines(buffer, clients, config);
        self.maybe_send_typing_status(buffer, clients);
    }

    fn typing_transition(
        &mut self,
        text: &str,
        enabled: bool,
        now: Instant,
    ) -> Option<command::Typing> {
        if !enabled {
            self.last_typing_at = None;

            return None;
        }

        if text.is_empty() {
            return self.last_typing_at.take().map(|_| command::Typing::Done);
        }

        if self.last_typing_at.is_none_or(|last| {
            now.duration_since(last) >= TYPING_REFRESH_INTERVAL
        }) {
            self.last_typing_at = Some(now);

            return Some(command::Typing::Active);
        }

        None
    }

    fn maybe_send_typing_status(
        &mut self,
        buffer: &buffer::Upstream,
        clients: &mut client::Map,
    ) {
        let text = self.current_line_text();
        let enabled = self.can_send_typing_status(buffer, clients);

        if !enabled {
            if self.last_typing_at.is_some() {
                self.send_typing_status(buffer, clients, command::Typing::Done);
            }

            self.last_typing_at = None;

            return;
        }

        if let Some(status) =
            self.typing_transition(&text, enabled, Instant::now())
        {
            self.send_typing_status(buffer, clients, status);
        }
    }

    fn current_line_text(&self) -> String {
        let cursor_position = self.composer.content().cursor().position;

        self.composer
            .content()
            .line(cursor_position.line)
            .map_or_default(|line| line.text.to_string())
    }

    fn reset_typing(&mut self) {
        self.last_typing_at = None;
    }

    fn send_typing_status(
        &self,
        buffer: &buffer::Upstream,
        clients: &mut client::Map,
        status: command::Typing,
    ) {
        let Some(target) = buffer.target() else {
            return;
        };

        clients.send_from_buffer(
            buffer,
            command::Irc::Typing {
                target: target.to_string(),
                value: status,
            },
            message::ClientTags::default(),
            None,
            TokenPriority::Low,
        );
    }

    fn can_send_typing_status(
        &self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
    ) -> bool {
        clients.get_server_share_typing(buffer.as_server())
            && self.is_message_like_input(buffer, clients)
    }

    fn is_message_like_input(
        &self,
        buffer: &buffer::Upstream,
        clients: &client::Map,
    ) -> bool {
        let cursor_position = self.composer.content().cursor().position;
        let casemapping =
            clients.get_server_casemapping_or_default(buffer.as_server());

        self.parsed
            .get(cursor_position.line)
            .and_then(|line| line.result.as_ref().ok())
            .and_then(|parsed| parsed.multiline_batch_kind(casemapping))
            .is_some_and(|kind| kind == MultilineBatchKind::PRIVMSG)
    }

    fn set_notice(&mut self, line: usize) {
        match self.parsed.get(line).map(|line| &line.result) {
            Some(Err(error)) if show_while_typing(error) => {
                self.notice = Some(Notice::Error(error.to_string()));
            }
            Some(Ok(parsed)) => {
                if let Some(warning) = parsed.warning() {
                    self.notice = Some(Notice::Warning(warning.to_string()));
                }
            }
            _ => (),
        }
    }
}

fn input_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n')
}

fn show_while_typing(error: &input::Error) -> bool {
    match error {
        input::Error::ExceedsByteLimit { .. }
        | input::Error::Command(
            command::Error::InvalidModeString
            | command::Error::ArgTooLong { .. }
            | command::Error::TooManyTargets { .. }
            | command::Error::NotPositiveInteger
            | command::Error::InvalidChannelName { .. }
            | command::Error::InvalidServerUrl
            | command::Error::InvalidChathistoryMessageReference
            | command::Error::InvalidChathistoryOptionalMessageReference
            | command::Error::InvalidChathistoryTimestamp
            | command::Error::ChathistoryLimitTooLarge { .. }
            | command::Error::ExecDisabled
            | command::Error::CommandNotAvailable { .. }
            | command::Error::CommandNotEnabled { .. },
        ) => true,
        input::Error::Command(command::Error::IncorrectArgCount {
            actual,
            max,
            ..
        }) => actual > max,
        input::Error::Command(command::Error::InvalidSubcommand {
            is_partial_valid,
            ..
        }) => !is_partial_valid,
        input::Error::Command(
            command::Error::MissingSlash
            | command::Error::HasDoubleSlash
            | command::Error::MissingCommand
            | command::Error::NoModeString
            | command::Error::Connected
            | command::Error::Disconnected
            | command::Error::NotInChannel,
        ) => false,
    }
}

// arboard returns paths ending with \r
// https://github.com/1Password/arboard/issues/216
fn clean_path(path: std::path::PathBuf) -> std::path::PathBuf {
    let path_string = path.to_string_lossy();
    let cleaned = path_string.strip_suffix("\r").unwrap_or(&path_string);
    std::path::PathBuf::from(cleaned)
}

#[derive(Debug, Clone, Copy)]
struct TextInfo {
    bytes: usize,
    lines: usize,
}

fn read_clipboard(
    has_filehost: bool,
    max_lines: usize,
    current: TextInfo,
    limit: Option<TextInfo>,
) -> Task<Message> {
    let handle_text = move |content| {
        handle_text_clipboard_content(content, max_lines, current, limit)
            .unwrap_or_else(Task::none)
    };

    if has_filehost {
        Task::batch(vec![
            clipboard::read(clipboard::Kind::Image)
                .map(handle_clipboard_content),
            clipboard::read(clipboard::Kind::Files)
                .map(handle_clipboard_content),
        ])
        .collect()
        .then(move |maybe_tasks| {
            let upload_tasks: Vec<_> =
                maybe_tasks.into_iter().flatten().collect();

            if upload_tasks.is_empty() {
                clipboard::read(clipboard::Kind::Text).then(handle_text)
            } else {
                Task::batch(upload_tasks)
            }
        })
    } else {
        clipboard::read(clipboard::Kind::Text).then(handle_text)
    }
}

fn handle_clipboard_content(
    content: Result<Arc<clipboard::Content>, clipboard::Error>,
) -> Option<Task<Message>> {
    match Arc::unwrap_or_clone(content.ok()?) {
        clipboard::Content::Image(clipboard_image) => {
            let rgba_image: image::RgbaImage = image::ImageBuffer::from_raw(
                clipboard_image.size.width,
                clipboard_image.size.height,
                clipboard_image.rgba.to_vec(),
            )?;

            let path = std::env::temp_dir()
                .join(format!("halloy-paste-{}.png", uuid::Uuid::now_v7()));

            rgba_image.save(&path).ok()?;

            Some(Task::done(Message::FilesSelected(vec![path])))
        }
        clipboard::Content::Files(paths) => {
            let cleaned_paths = paths.into_iter().map(clean_path).collect();

            Some(Task::done(Message::FilesSelected(cleaned_paths)))
        }
        _ => None,
    }
}

fn handle_text_clipboard_content(
    content: Result<Arc<clipboard::Content>, clipboard::Error>,
    max_lines: usize,
    current: TextInfo,
    limit: Option<TextInfo>,
) -> Option<Task<Message>> {
    match Arc::unwrap_or_clone(content.ok()?) {
        clipboard::Content::Text(text) | clipboard::Content::Html(text) => {
            if let Some(limit) = limit
                && (text.len() > limit.bytes.saturating_sub(current.bytes)
                    || text.lines().count()
                        > limit.lines.saturating_sub(current.lines) + 1)
            {
                let path = std::env::temp_dir()
                    .join(format!("halloy-paste-{}.txt", uuid::Uuid::now_v7()));

                std::fs::write(&path, text.as_bytes()).ok()?;

                Some(Task::done(Message::FilesSelected(vec![path])))
            } else {
                let truncated_text = text
                    .lines()
                    .take(max_lines.saturating_sub(current.lines) + 1)
                    .join("\n");

                Some(Task::done(Message::Action(text_editor::Action::Edit(
                    text_editor::Edit::Paste(truncated_text.into()),
                ))))
            }
        }
        _ => None,
    }
}

fn upload_ghost(id: u32) -> String {
    if id <= 1 {
        String::from("[Uploading...]")
    } else {
        format!("[Uploading...{id}]")
    }
}

/// Converts a `(line, col)` position to a flat char offset.
///
/// `text_editor::Content` uses 2D positions, but offset arithmetic requires a
/// flat char index.
fn line_index_to_char(
    content: &text_editor::Content,
    line: usize,
    col: usize,
) -> usize {
    let text = content.text();
    let mut pos = 0;
    for (i, l) in text.lines().enumerate() {
        if i == line {
            let mut byte_offset = 0;
            for grapheme in UnicodeSegmentation::graphemes(l, true) {
                if byte_offset >= col {
                    break;
                }
                byte_offset += grapheme.len();
                pos += 1;
            }
            return pos;
        }
        pos += UnicodeSegmentation::graphemes(l, true).count() + 1;
    }
    pos
}

/// Converts a flat grapheme-cluster offset back to a `(line, index)` position.
///
/// `start_pos` is the number of grapheme clusters from the start of `text`.
/// The returned `index` is a byte offset within the line, matching how
/// `text_editor::Position` encodes index.
///
/// Inverse of [`line_index_to_char`]. Used after offset arithmetic to produce a
/// position suitable for `move_to`.
fn char_to_line_index(text: &str, start_pos: usize) -> text::Position {
    let mut remaining = start_pos;
    let mut fallback = text::Position { line: 0, index: 0 };
    for (i, line) in text.lines().enumerate() {
        let mut count = 0;
        let mut byte_col = 0;
        for grapheme in UnicodeSegmentation::graphemes(line, true) {
            if count >= remaining {
                break;
            }
            byte_col += grapheme.len();
            count += 1;
        }
        if count == remaining {
            return text::Position {
                line: i,
                index: byte_col,
            };
        }
        remaining -= count + 1;
        // track the end of the last seen line so that an out-of-bounds
        // start_pos clamps to the end of the text
        fallback = text::Position {
            line: i,
            index: line.len(),
        };
    }
    fallback
}

/// Adjusts a flat char offset around a text replacement.
///
/// `replace_start..replace_start+replace_len` is the replaced region; `delta`
/// is the signed change in length. Offsets before the region are unchanged,
/// offsets inside it clamp to the end of the replacement, and offsets after it
/// are shifted by `delta`.
fn adjust_char_pos(
    char_pos: usize,
    replace_start: usize,
    replace_len: usize,
    delta: i64,
) -> usize {
    if char_pos > replace_start + replace_len {
        // cursor was after the replaced region — shift it by how much the content changed
        (char_pos as i64 + delta).max(0) as usize
    } else if char_pos >= replace_start {
        // cursor was inside the replaced region — land at the end of whatever replaced it.
        ((replace_start + replace_len) as i64 + delta).max(0) as usize
    } else {
        char_pos
    }
}

/// Adjusts the cursor (position and selection) of `content` for a text replacement.
///
/// `replaced` is the new text after replacement; `replace_start`, `replace_len`,
/// and `delta` describe the replaced region, as in [`adjust_char_pos`].
fn adjust_cursor(
    content: &text_editor::Content,
    replaced: &str,
    replace_start: usize,
    replace_len: usize,
    delta: i64,
) -> text_editor::Cursor {
    let cursor = content.cursor();
    text_editor::Cursor {
        position: char_to_line_index(
            replaced,
            adjust_char_pos(
                line_index_to_char(
                    content,
                    cursor.position.line,
                    cursor.position.index,
                ),
                replace_start,
                replace_len,
                delta,
            ),
        ),
        selection: cursor.selection.map(|sel| {
            char_to_line_index(
                replaced,
                adjust_char_pos(
                    line_index_to_char(content, sel.line, sel.index),
                    replace_start,
                    replace_len,
                    delta,
                ),
            )
        }),
    }
}

fn replace_ghost_with_url(
    input_content: &mut text_editor::Content,
    ghost: String,
    url: Option<String>,
) {
    let content = input_content.text();

    match url {
        Some(url) => {
            if let Some(ghost_byte_pos) = content.find(&ghost) {
                let ghost_char_pos = UnicodeSegmentation::graphemes(
                    &content[..ghost_byte_pos],
                    true,
                )
                .count();
                let replaced = content.replacen(&ghost, &url, 1);
                let delta =
                    url.chars().count() as i64 - ghost.chars().count() as i64;
                let cursor = adjust_cursor(
                    input_content,
                    &replaced,
                    ghost_char_pos,
                    ghost.chars().count(),
                    delta,
                );
                *input_content = text_editor::Content::with_text(&replaced);
                input_content.move_to(cursor);
            } else {
                // the user edited the ghost away while uploading — append it rather than losing it
                input_content.perform(text_editor::Action::Move(
                    text_editor::Motion::DocumentEnd,
                ));
                // insert a space if there is none immediately before the URL
                if !input_content.text().trim_end().is_empty() {
                    input_content.perform(text_editor::Action::Edit(
                        text_editor::Edit::Insert(' '),
                    ));
                }
                input_content.perform(text_editor::Action::Edit(
                    text_editor::Edit::Paste(std::sync::Arc::new(url)),
                ));
            }
        }
        None => {
            // upload failed or cancelled

            // the ghost may have inserted surrounding spaces; try widest match
            // first so we don't leave a stray space behind.
            let found = [
                format!(" {ghost} "),
                format!(" {ghost}"),
                format!("{ghost} "),
                ghost.clone(),
            ]
            .into_iter()
            .find_map(|s| content.find(&s).map(|pos| (s, pos)));

            if let Some((search, ghost_byte_pos)) = found {
                let ghost_char_pos = UnicodeSegmentation::graphemes(
                    &content[..ghost_byte_pos],
                    true,
                )
                .count();
                let replaced = content.replacen(&search, "", 1);
                let delta = -(search.chars().count() as i64);
                let cursor = adjust_cursor(
                    input_content,
                    &replaced,
                    ghost_char_pos,
                    search.chars().count(),
                    delta,
                );
                *input_content = text_editor::Content::with_text(&replaced);
                input_content.move_to(cursor);
            }
        }
    }
}

fn reset_undo_history(content: &mut text_editor::Content) {
    let text = content.text();
    let cursor = content.cursor();

    *content = text_editor::Content::with_text(&text);
    content.move_to(cursor);
}

fn composer_max_lines(
    configured: Option<usize>,
    limits: Option<MultilineLimits>,
) -> usize {
    configured.unwrap_or_else(|| {
        limits
            .and_then(|limits| limits.max_lines)
            .unwrap_or(MAX_LINES_DEFAULT)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_to_line_index_single_line() {
        let tests = [("hello", 3), ("안녕하세요", 3), ("👩🏾‍🚒 💬👋🏾🗺️", 3)];

        for (text, chars_to_the_right) in tests {
            let mut content: text_editor::Content =
                text_editor::Content::with_text(text);

            for _ in 0..chars_to_the_right {
                content.perform(text_editor::Action::Move(
                    text_editor::Motion::Right,
                ));
            }

            let content_pos = content.cursor().position;

            let pos = char_to_line_index(text, chars_to_the_right);

            assert_eq!(
                pos, content_pos,
                "text: {text:?} chars_to_the_right: {chars_to_the_right}"
            );
        }
    }

    #[test]
    fn char_to_line_index_second_line() {
        let tests = [
            ("hello\nworld", 7),
            ("안녕하세요\n여러분", 7),
            ("👩🏾‍🚒 💬👋🏾\n🗺️", 6),
        ];

        for (text, chars_to_the_right) in tests {
            let mut content: text_editor::Content =
                text_editor::Content::with_text(text);

            for _ in 0..chars_to_the_right {
                content.perform(text_editor::Action::Move(
                    text_editor::Motion::Right,
                ));
            }

            let content_pos = content.cursor().position;

            let pos = char_to_line_index(text, chars_to_the_right);

            assert_eq!(
                pos, content_pos,
                "text: {text:?} chars_to_the_right: {chars_to_the_right}"
            );
        }
    }

    #[test]
    fn char_to_line_index_start_of_second_line() {
        let pos = char_to_line_index("hello\nworld", 6);
        assert_eq!(pos.line, 1);
        assert_eq!(pos.index, 0);
    }

    #[test]
    fn char_to_line_index_past_end_clamps() {
        let pos = char_to_line_index("hello", 100);
        assert_eq!(pos.line, 0);
        assert_eq!(pos.index, 5);
    }

    #[test]
    fn char_to_line_index_empty_string() {
        let pos = char_to_line_index("", 0);
        assert_eq!(pos.line, 0);
        assert_eq!(pos.index, 0);
    }

    #[test]
    fn adjust_char_pos_before_region_unchanged() {
        // cursor at 2, region at 5..8 — unaffected
        assert_eq!(adjust_char_pos(2, 5, 3, -3), 2);
    }

    #[test]
    fn adjust_char_pos_after_region_shifts() {
        // cursor at 10, region at 5..8, replaced with 1 char (delta -2)
        assert_eq!(adjust_char_pos(10, 5, 3, -2), 8);
    }

    #[test]
    fn adjust_char_pos_inside_region_clamps_to_end_of_replacement() {
        // cursor at 6, region at 5..8, replaced with 1 char (delta -2)
        // end of replacement = 5 + 3 - 2 = 6
        assert_eq!(adjust_char_pos(6, 5, 3, -2), 6);
    }

    #[test]
    fn adjust_char_pos_at_region_start_treated_as_inside() {
        // cursor exactly at replace_start is inside
        assert_eq!(adjust_char_pos(5, 5, 3, -2), 6);
    }

    #[test]
    fn adjust_char_pos_positive_delta() {
        // region at 5..8 replaced with 6 chars (delta +3), cursor at 10
        assert_eq!(adjust_char_pos(10, 5, 3, 3), 13);
    }

    fn set_cursor(
        content: &mut text_editor::Content,
        motion: i64,
        select: i64,
    ) {
        if motion > 0 {
            content.perform(text_editor::Action::Move(
                text_editor::Motion::DocumentStart,
            ));
            for _ in 0..motion {
                content.perform(text_editor::Action::Move(
                    text_editor::Motion::Right,
                ));
            }
        } else {
            content.perform(text_editor::Action::Move(
                text_editor::Motion::DocumentEnd,
            ));
            for _ in 0..-motion {
                content.perform(text_editor::Action::Move(
                    text_editor::Motion::Left,
                ));
            }
        }

        if select > 0 {
            for _ in 0..select {
                content.perform(text_editor::Action::Select(
                    text_editor::Motion::Right,
                ));
            }
        } else {
            for _ in 0..-select {
                content.perform(text_editor::Action::Select(
                    text_editor::Motion::Left,
                ));
            }
        }
    }

    #[test]
    fn cursor_after_ghost_replaced_with_url() {
        let tests = [
            (
                "hello world",
                2,
                "\nI will tell you what Royalty is\nit is a continuous cutting motion",
                "https://example.com/image.jpg",
                -40,
                10,
            ),
            (
                "hello world",
                2,
                "\nI will tell you what Royalty is\nit is a continuous cutting motion",
                "https://🗺.example.com/image.jpg",
                -12,
                4,
            ),
            (
                "안녕하세요 여러분\n",
                1,
                "\n시간이 쏜 살 같다",
                "https://example.com/image.jpg",
                -2,
                -2,
            ),
            (
                "안녕하세요 여러분\n",
                1,
                "\n시간이 쏜 살 같다",
                "https://🗺.example.com/image.jpg",
                5,
                -2,
            ),
            (
                "👩🏾‍🚒 (",
                1,
                ") 💬👋🏾🗺️",
                "https://example.com/image.jpg",
                -2,
                1,
            ),
        ];

        for (ghost_prefix, id, ghost_suffix, url, motion, select) in tests {
            let ghost = upload_ghost(id);

            let mut content: text_editor::Content =
                text_editor::Content::with_text(&format!(
                    "{ghost_prefix}{ghost}{ghost_suffix}"
                ));

            set_cursor(&mut content, motion, select);

            replace_ghost_with_url(
                &mut content,
                ghost.clone(),
                Some(url.to_string()),
            );

            let adjusted_cursor = content.cursor();

            content = text_editor::Content::with_text(&format!(
                "{ghost_prefix}{url}{ghost_suffix}"
            ));

            set_cursor(&mut content, motion, select);

            let cursor = content.cursor();

            assert_eq!(
                adjusted_cursor, cursor,
                "text: {ghost_prefix}{ghost}{ghost_suffix} url: {url} motion: {motion}"
            );
        }
    }

    #[test]
    fn composer_max_lines_uses_server_cap_when_unset() {
        let limits = MultilineLimits {
            max_bytes: 16384,
            max_lines: Some(16),
        };

        assert_eq!(composer_max_lines(None, Some(limits)), 16);
    }

    #[test]
    fn composer_max_lines_keeps_explicit_value() {
        let limits = MultilineLimits {
            max_bytes: 16384,
            max_lines: Some(16),
        };

        assert_eq!(composer_max_lines(Some(3), Some(limits)), 3);
        assert_eq!(composer_max_lines(Some(20), Some(limits)), 20);
    }

    #[test]
    fn composer_max_lines_falls_back_to_five() {
        assert_eq!(composer_max_lines(None, None), MAX_LINES_DEFAULT);

        let limits = MultilineLimits {
            max_bytes: 4096,
            max_lines: None,
        };

        assert_eq!(composer_max_lines(None, Some(limits)), MAX_LINES_DEFAULT);
    }
}
