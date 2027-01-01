use data::buffer::{self, BuffersContext, RightAlignmentWidths};
use data::client::{self, ClientsContext};
use data::dashboard::BufferAction;
use data::history::{self, model, storage};
use data::target::Target;
use data::{Config, Image, Preview, User, message, preview};
use iced::advanced::text;
use iced::widget::{Space, column, container, row, space};
use iced::{Color, Length, Size, Task, Widget, padding};

use super::context_menu::{self, Context, UrlContext, UserContext};
use super::{input_view, scroll_view};
use crate::widget::message_content::NickExclusion;
use crate::widget::user_display::UserDisplay;
use crate::widget::{Element, Renderer, message_content, selectable_text};
use crate::{Theme, font, theme};

fn row_with_timestamp<'a>(
    timestamp: Option<Element<'a, scroll_view::Message>>,
    content: Element<'a, scroll_view::Message>,
) -> impl Widget<scroll_view::Message, Theme, Renderer> + 'a {
    container(row![timestamp, selectable_text(" "), content])
}

fn row_with_timestamp_and_nick<'a>(
    timestamp: Option<Element<'a, scroll_view::Message>>,
    nick: Element<'a, scroll_view::Message>,
    content: Element<'a, scroll_view::Message>,
) -> impl Widget<scroll_view::Message, Theme, Renderer> + 'a {
    container(row![
        timestamp,
        selectable_text(" "),
        nick,
        selectable_text(" "),
        content
    ])
}

#[derive(Debug, Clone)]
pub enum Message {
    ScrollView(scroll_view::Message),
    InputView(input_view::Message),
    FilehostUploadDone { id: u32, url: Option<String> },
    FilesDropped(Vec<std::path::PathBuf>),
}

pub enum Event {
    ContextMenu(context_menu::Event),
    OpenBuffers(data::server::Server, Vec<(Target, BufferAction)>),
    ShowBuffers(data::server::Server, Vec<(Target, BufferAction)>),
    OpenInternalBuffer(buffer::Internal),
    OpenServer(String),
    Reconnect(data::server::Server),
    LeaveBuffers(Vec<Target>, Option<String>),
    MarkAsRead(history::Kind),
    OpenUrl(String),
    ImagePreview(Image),
    ExpandMessage(message::Time, history::Id),
    ContractMessage(message::Time, history::Id),
    InputSent {
        open_buffers: Vec<(Target, BufferAction)>,
        was_join_command: bool,
    },
    FilehostUpload {
        server: data::server::Server,
        target: Option<Target>,
        file_paths: Vec<std::path::PathBuf>,
        upload_ids: Vec<u32>,
        abort_registrations: Vec<futures::future::AbortRegistration>,
    },
}

pub fn view<'a>(
    state: &'a Server,
    clients: &'a data::client::Map,
    models: &'a model::Manager,
    previews: &'a preview::Collection,
    config: &'a Config,
    theme: &'a Theme,
    is_focused: bool,
    channels_context: &'a dyn context_menu::ChannelsContext,
) -> impl Widget<Message, Theme, Renderer> + 'a {
    let chantypes = clients.get_server_chantypes_or_default(&state.server);
    let prefix = clients.get_server_prefix_or_default(&state.server);
    let casemapping = clients.get_server_casemapping_or_default(&state.server);
    let our_nick = clients.nickname(&state.server);
    let our_user = our_nick.cloned().map(User::from);
    let registry = clients.get_registry(&state.server);

    let layout = move |message: &'a data::MessageDisplay,
                       right_alignment_widths: Option<RightAlignmentWidths>,
                       _,
                       hide_nickname| {
        let link_entries = move |link: &message::Link| {
            context_menu::Entry::link_list(
                link,
                Some(|user| {
                    context_menu::Entry::user_list(
                        false,
                        None,
                        None,
                        config.file_transfer.enabled,
                        context_menu::has_user_metadata(user, registry, config),
                        None,
                        true,
                    )
                }),
                Some(|_| context_menu::Entry::url_list(None)),
                Some(|server, channel| {
                    channels_context.channel_entries(server, channel)
                }),
            )
        };

        let link_entry =
            move |link: &message::Link, entry: context_menu::Entry, length| {
                let context = Context::link(
                    link,
                    None,
                    Some(|user| UserContext {
                        server: &state.server,
                        prefix,
                        channel: None,
                        registry,
                        avatar: context_menu::user_avatar(
                            user,
                            registry,
                            previews,
                            config.metadata.avatar_size(),
                        ),
                        user,
                        current_user: None,
                        relayed_by: None,
                        message: Some(&message.inner),
                    }),
                    Some(|url| UrlContext {
                        url,
                        message: Some(&message.inner),
                    }),
                    Some(|server, channel| {
                        channels_context.channel_context(
                            server,
                            channel,
                            Some(message),
                        )
                    }),
                );

                entry
                    .view(context, length, config, theme, false)
                    .map(scroll_view::Message::ContextMenu)
                    .boxed()
            };

        let timestamp = config
            .buffer
            .format_timestamp(&message.inner.time.utc)
            .map(|timestamp| {
                context_menu::timestamp(
                    selectable_text(timestamp)
                        .font_maybe(
                            theme::font_style::timestamp(theme).map(font::get),
                        )
                        .style(theme::selectable_text::timestamp),
                    &message.inner.time.utc,
                    config,
                    theme,
                )
                .map(scroll_view::Message::ContextMenu)
                .boxed()
            });

        match &message.inner.source {
            message::Source::Server(server) => {
                let text_content = message_content::with_context(
                    &message.inner.content,
                    &[],
                    &state.server,
                    registry,
                    chantypes,
                    casemapping,
                    theme,
                    scroll_view::Message::Link,
                    scroll_view::Message::OpenUrl,
                    None,
                    move |theme| {
                        theme::selectable_text::server(theme, server.as_ref())
                    },
                    move |theme| {
                        theme::font_style::server(theme, server.as_ref())
                    },
                    Option::<fn(Color) -> Color>::None,
                    link_entries,
                    link_entry,
                    None,
                    config,
                    None,
                    None,
                );

                Some(context_menu::message(
                    row_with_timestamp(timestamp, text_content),
                    message,
                    false,
                    false,
                    false,
                    config,
                    theme,
                ))
            }
            message::Source::Internal(message::source::Internal::Status(
                status,
            )) => {
                let content = message_content(
                    &message.inner.content,
                    &[],
                    &state.server,
                    registry,
                    chantypes,
                    casemapping,
                    theme,
                    scroll_view::Message::Link,
                    scroll_view::Message::OpenUrl,
                    None,
                    move |theme| theme::selectable_text::status(theme, *status),
                    move |theme| theme::font_style::status(theme, *status),
                    Option::<fn(Color) -> Color>::None,
                    None,
                    config,
                    None,
                );

                Some(row_with_timestamp(timestamp, content).boxed())
            }
            message::Source::User(user) => {
                let user_display = UserDisplay::new(
                    user,
                    config.buffer.nickname.show_access_levels,
                    config.buffer.nickname.show_bot_icon,
                    message.inner.is_rerouted(),
                    registry,
                    &config.display.nickname,
                    config.buffer.nickname.truncate,
                    config.display.truncation_character,
                    Some(&config.buffer.nickname.brackets),
                    true,
                );

                let nick: Element<_> = if hide_nickname {
                    let width = match config.buffer.nickname.alignment {
                        data::buffer::Alignment::Left
                        | data::buffer::Alignment::Top => {
                            user_display.width(config)
                        }
                        data::buffer::Alignment::Right => {
                            if let Some(right_alignment_widths) =
                                right_alignment_widths
                            {
                                right_alignment_widths.middle
                            } else {
                                user_display.width(config)
                            }
                        }
                    };

                    Space::new().width(width).boxed()
                } else {
                    let mut nick_text = user_display.into_element(
                        user, false, false, None, None, false, true, false,
                        theme, config,
                    );

                    if let Some(right_alignment_widths) = right_alignment_widths
                    {
                        nick_text = container(nick_text)
                            .width(right_alignment_widths.middle)
                            .align_x(text::Alignment::Right)
                            .boxed();
                    }

                    context_menu::user(
                        nick_text,
                        &state.server,
                        prefix,
                        None,
                        registry,
                        previews,
                        user,
                        None,
                        None,
                        message.inner.relayed_by.as_ref(),
                        config,
                        theme,
                        &config.actions.buffer.click_username,
                    )
                    .map(scroll_view::Message::ContextMenu)
                    .boxed()
                    .boxed()
                };

                let rerouted_message = message.inner.is_rerouted();

                let content = message_content(
                    &message.inner.content,
                    &[],
                    &state.server,
                    registry,
                    chantypes,
                    casemapping,
                    theme,
                    scroll_view::Message::Link,
                    scroll_view::Message::OpenUrl,
                    None,
                    move |theme| {
                        if rerouted_message {
                            theme::selectable_text::tertiary(theme)
                        } else {
                            theme::selectable_text::default(theme)
                        }
                    },
                    theme::font_style::primary,
                    Option::<fn(Color) -> Color>::None,
                    None,
                    config,
                    Some(NickExclusion::new(
                        config,
                        casemapping,
                        &message.inner.mentions,
                    )),
                );

                Some(context_menu::message(
                    row_with_timestamp_and_nick(timestamp, nick, content),
                    message,
                    false,
                    false,
                    false,
                    config,
                    theme,
                ))
            }
            _ => None,
        }
    };

    let messages = container(
        scroll_view::view(
            &state.scroll_view,
            &None,
            history::KindRef::Server(&state.server),
            models,
            None,
            Option::<fn(&Preview, &message::Source) -> bool>::None,
            None,
            0.0,
            config,
            theme,
            layout,
            clients.get_registry(&state.server),
            channels_context,
        )
        .map(Message::ScrollView),
    )
    .height(Length::Fill)
    .padding(padding::left(8).right(8));

    let show_text_input = match config.buffer.text_input.visibility {
        data::config::buffer::text_input::Visibility::Focused => is_focused,
        data::config::buffer::text_input::Visibility::Always => true,
    };

    let filehost_url = clients.get_filehost(&state.server);

    let text_input = show_text_input.then(|| {
        column![
            space::vertical().height(4),
            input_view::view(
                &state.input_view,
                our_user.as_ref(),
                None,
                input_view::mentions::Context::new(
                    &state.buffer,
                    clients,
                    config,
                ),
                None,
                &state.server,
                registry,
                clients.get_multiline_limits(&state.server),
                config,
                theme,
                filehost_url,
            )
            .map(Message::InputView)
        ]
        .width(Length::Fill)
    });

    let scrollable = column![messages, text_input,].height(Length::Fill);

    container(scrollable)
        .width(Length::Fill)
        .height(Length::Fill)
}

#[derive(Debug, Clone)]
pub struct Server {
    pub buffer: buffer::Upstream,
    pub server: data::server::Server,
    pub scroll_view: scroll_view::State,
    pub input_view: input_view::State,
}

impl Server {
    pub fn new(
        server: data::server::Server,
        clients: &client::Map,
        storage: &mut storage::Manager,
        pane_size: Size,
        config: &Config,
    ) -> Self {
        let buffer = buffer::Upstream::Server(server.clone());
        let kind = history::Kind::from_upstream_buffer(buffer.clone());

        Self {
            input_view: input_view::State::new(
                storage.input(&buffer),
                &buffer,
                clients,
                storage,
                config,
            ),
            buffer,
            server,
            scroll_view: scroll_view::State::new(
                pane_size, kind, storage, config,
            ),
        }
    }

    pub fn update(
        &mut self,
        message: Message,
        clients: &mut data::client::Map,
        buffers_context: &dyn BuffersContext,
        focused_window: &Option<iced::window::Id>,
        models: &model::Manager,
        storage: &mut storage::Manager,
        previews: &preview::Collection,
        config: &Config,
    ) -> (Task<Message>, Option<Event>) {
        match message {
            Message::ScrollView(message) => {
                let (command, event) = self.scroll_view.update(
                    message,
                    &mut None,
                    false,
                    history::KindRef::Server(&self.server),
                    Some(&self.buffer),
                    clients,
                    buffers_context,
                    focused_window,
                    models,
                    storage,
                    previews,
                    config,
                );

                let event = event.and_then(|event| match event {
                    scroll_view::Event::ContextMenu(event) => {
                        Some(Event::ContextMenu(event))
                    }
                    scroll_view::Event::OpenBuffer(
                        server,
                        target,
                        buffer_action,
                    ) => Some(Event::OpenBuffers(
                        server,
                        vec![(target, buffer_action)],
                    )),
                    scroll_view::Event::ShowBuffer(
                        server,
                        target,
                        buffer_action,
                    ) => Some(Event::ShowBuffers(
                        server,
                        vec![(target, buffer_action)],
                    )),
                    scroll_view::Event::GoToMessage(..) => None,
                    scroll_view::Event::RequestOlderChathistory => None,
                    scroll_view::Event::PreviewChanged => None,
                    scroll_view::Event::HidePreview(..) => None,
                    scroll_view::Event::MarkAsRead => {
                        history::Kind::from_buffer(data::Buffer::Upstream(
                            self.buffer.clone(),
                        ))
                        .map(Event::MarkAsRead)
                    }
                    scroll_view::Event::OpenUrl(url) => {
                        Some(Event::OpenUrl(url))
                    }
                    scroll_view::Event::ImagePreview(image) => {
                        Some(Event::ImagePreview(image))
                    }
                    scroll_view::Event::ExpandMessage(time, history_id) => {
                        Some(Event::ExpandMessage(time, history_id))
                    }
                    scroll_view::Event::ContractMessage(time, history_id) => {
                        Some(Event::ContractMessage(time, history_id))
                    }
                    scroll_view::Event::ExitFocus(_)
                    | scroll_view::Event::FocusAction(_)
                    | scroll_view::Event::FocusContextAction(_) => None,
                });

                (command.map(Message::ScrollView), event)
            }
            Message::InputView(message) => {
                let (command, event) = self.input_view.update(
                    message,
                    false,
                    &self.buffer,
                    clients,
                    buffers_context,
                    focused_window,
                    models,
                    storage,
                    config,
                );
                let command = command.map(Message::InputView);

                match event {
                    Some(input_view::Event::InputSent {
                        open_buffers,
                        was_join_command,
                    }) => (
                        Task::batch(vec![
                            command,
                            self.scroll_view
                                .scroll_to_end(
                                    history::KindRef::Server(&self.server),
                                    storage,
                                    config,
                                )
                                .map(Message::ScrollView),
                        ]),
                        Some(Event::InputSent {
                            open_buffers,
                            was_join_command,
                        }),
                    ),
                    Some(input_view::Event::OpenBuffers {
                        server,
                        targets,
                    }) => (command, Some(Event::OpenBuffers(server, targets))),
                    Some(input_view::Event::ShowBuffers {
                        server,
                        targets,
                    }) => (command, Some(Event::ShowBuffers(server, targets))),
                    Some(input_view::Event::LeaveBuffers {
                        targets,
                        reason,
                    }) => (command, Some(Event::LeaveBuffers(targets, reason))),
                    Some(input_view::Event::OpenInternalBuffer(buffer)) => {
                        (command, Some(Event::OpenInternalBuffer(buffer)))
                    }
                    Some(input_view::Event::OpenServer(server)) => {
                        (command, Some(Event::OpenServer(server)))
                    }
                    Some(input_view::Event::Reconnect(server)) => {
                        (command, Some(Event::Reconnect(server)))
                    }
                    Some(input_view::Event::FilehostUpload {
                        server,
                        target,
                        file_paths,
                        upload_ids,
                        abort_registrations,
                    }) => (
                        command,
                        Some(Event::FilehostUpload {
                            server,
                            target,
                            file_paths,
                            upload_ids,
                            abort_registrations,
                        }),
                    ),
                    Some(
                        input_view::Event::NavigateFocus(..)
                        | input_view::Event::ExitFocus
                        | input_view::Event::FocusAction(_),
                    )
                    | None => (command, None),
                }
            }
            Message::FilehostUploadDone { id, url } => {
                let (task, _) = self.input_view.update(
                    input_view::Message::FilehostUploadDone { id, url },
                    false,
                    &self.buffer,
                    clients,
                    buffers_context,
                    focused_window,
                    models,
                    storage,
                    config,
                );
                (task.map(Message::InputView), None)
            }
            Message::FilesDropped(paths) => {
                let (task, event) = self.input_view.update(
                    input_view::Message::FilesSelected(paths),
                    false,
                    &self.buffer,
                    clients,
                    buffers_context,
                    focused_window,
                    models,
                    storage,
                    config,
                );
                (
                    task.map(Message::InputView),
                    event.and_then(|e| match e {
                        input_view::Event::FilehostUpload {
                            server,
                            target,
                            file_paths,
                            upload_ids,
                            abort_registrations,
                        } => Some(Event::FilehostUpload {
                            server,
                            target,
                            file_paths,
                            upload_ids,
                            abort_registrations,
                        }),
                        _ => None,
                    }),
                )
            }
        }
    }

    pub fn focus(&self) -> Task<Message> {
        self.input_view.focus().map(Message::InputView)
    }

    pub fn reset(&mut self) {
        self.input_view.reset();
    }
}
