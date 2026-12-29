use data::buffer::{self, BuffersContext};
use data::client::{self, ClientsContext};
use data::config::server::DEFAULT_CONFIRM_MESSAGE_DELIVERY_TIMEOUT;
use data::dashboard::BufferAction;
use data::history::filter::FilterChain;
use data::history::{self, model, storage};
use data::preview::{self, Previews};
use data::server::Server;
use data::target::{self, Target};
use data::user::{ChannelUsers, Nick};
use data::{Config, Image, Preview, User, message};
use iced::widget::{Space, column, container, row, stack};
use iced::{Length, Size, Task, Widget, padding};

use super::message_view::{ChannelQueryLayout, TargetInfo};
use super::{context_menu, input_view, message_focus, scroll_view, typing};
use crate::Theme;
use crate::widget::{Element, Renderer};

mod topic;

#[derive(Debug, Clone)]
pub enum Message {
    ScrollView(scroll_view::Message),
    InputView(input_view::Message),
    ContextMenu(context_menu::Message),
    Topic(topic::Message),
    FilehostUploadDone { id: u32, url: Option<String> },
    FilesDropped(Vec<std::path::PathBuf>),
}

pub enum Event {
    ContextMenu(context_menu::Event),
    OpenBuffers(Server, Vec<(Target, BufferAction)>),
    ShowBuffers(Server, Vec<(Target, BufferAction)>),
    OpenInternalBuffer(buffer::Internal),
    OpenServer(String),
    Reconnect(Server),
    LeaveBuffers(Vec<Target>, Option<String>),
    RequestOlderChathistory,
    PreviewChanged,
    HidePreview(history::Kind, history::Id, message::Time, url::Url),
    MarkAsRead(history::Kind),
    OpenUrl(String),
    ImagePreview(Image),
    ExpandMessage(message::Time, history::Id),
    ContractMessage(message::Time, history::Id),
    GoToMessage(buffer::Upstream, message::MessageLink, BufferAction),
    InputSent {
        open_buffers: Vec<(Target, BufferAction)>,
        was_join_command: bool,
    },
    FilehostUpload {
        server: Server,
        target: Option<Target>,
        file_paths: Vec<std::path::PathBuf>,
        upload_ids: Vec<u32>,
        abort_registrations: Vec<futures::future::AbortRegistration>,
    },
}

pub fn view<'a>(
    state: &'a Channel,
    typing_animation: Option<&'a typing::Animation>,
    clients: &'a data::client::Map,
    models: &'a model::Manager,
    previews: &'a preview::Collection,
    filter_chain: FilterChain,
    settings: Option<&'a buffer::Settings>,
    config: &'a Config,
    theme: &'a Theme,
    is_focused_pane: bool,
    is_focused_window: bool,
    channels_context: &'a dyn context_menu::ChannelsContext,
) -> impl Widget<Message, Theme, Renderer> + 'a {
    let server = &state.server;
    let connected = matches!(clients.status(server), client::Status::Connected);
    let can_send_reactions = clients.get_server_can_send_reactions(server);
    let can_send_unreactions = clients.get_server_can_send_unreactions(server);
    let can_redact = clients.get_server_can_redact(server);
    let can_send_replies = clients.get_server_can_send_replies(server);
    let chantypes = clients.get_server_chantypes_or_default(server);
    let casemapping = clients.get_server_casemapping_or_default(server);
    let prefix = clients.get_server_prefix_or_default(server);
    let registry = clients.get_registry(server);
    let channel = &state.target;
    let confirm_message_delivery = clients.get_server_supports_echoes(server)
        && clients
            .get_server_config(server)
            .is_some_and(|server_config| {
                server_config
                    .confirm_message_delivery
                    .is_target_channel_included(channel, server, casemapping)
            });
    let message_delivery_failed_after = clients
        .get_server_config(server)
        .map_or(DEFAULT_CONFIRM_MESSAGE_DELIVERY_TIMEOUT, |server_config| {
            server_config.confirm_message_delivery.failed_after
        })
        .into();
    let our_nick = clients.nickname(&state.server);

    let our_user = our_nick.cloned().map(User::from).and_then(|user| {
        clients.resolve_user_attributes(&state.server, channel, &user)
    });
    let show_typing = clients.get_server_show_typing(server);
    let typing_style = config.buffer.typing.style;
    let typing_text = state.typing_text(clients, filter_chain);
    let has_typing_text = typing_text.is_some();

    let users = clients.get_channel_users(&state.server, channel);

    let chathistory_state =
        clients.get_chathistory_state(server, &channel.to_target());

    let previews = Previews::new(
        previews,
        channel.as_targetref(),
        server,
        &config.preview,
        casemapping,
    );

    let message_formatter = ChannelQueryLayout {
        config,
        chantypes,
        casemapping,
        prefix,
        registry,
        confirm_message_delivery,
        message_delivery_failed_after,
        can_send_reactions,
        can_send_unreactions,
        can_redact,
        can_send_replies,
        our_nick,
        connected,
        server,
        theme,
        previews,
        target: TargetInfo::Channel {
            users,
            channel,
            our_user,
        },
    };

    let messages = container(
        scroll_view::view(
            &state.scroll_view,
            state.message_focus.focused(),
            history::KindRef::Channel(&state.server, channel),
            models,
            Some(previews),
            Some(|preview: &Preview, source: &message::Source| {
                preview.visible_for_source(
                    source,
                    Some(channel),
                    Some(server),
                    casemapping,
                    previews.cards_visibility(),
                    previews.images_visibility(),
                    &config.preview,
                )
            }),
            chathistory_state,
            typing::reserved_bottom_padding(
                has_typing_text,
                typing_style,
                config,
            ),
            config,
            theme,
            message_formatter,
            clients.get_registry(&state.server),
            channels_context,
        )
        .map(Message::ScrollView),
    )
    .width(Length::FillPortion(2))
    .height(Length::Fill);

    let nick_list = nick_list::view(
        server,
        prefix,
        channel,
        clients.get_registry(server),
        previews.collection(),
        users,
        our_user,
        config,
        theme,
    )
    .map(Message::ContextMenu);

    // If topic toggles from None to Some then it messes with messages' scroll state,
    // so produce a zero-height placeholder when topic is None.
    let topic = topic(
        state,
        clients,
        users,
        our_user,
        settings,
        config,
        theme,
        previews.collection(),
        channels_context,
    )
    .unwrap_or_else(|| Space::new().boxed());

    let show_text_input = match config.buffer.text_input.visibility {
        data::config::buffer::text_input::Visibility::Focused => {
            is_focused_pane
        }
        data::config::buffer::text_input::Visibility::Always => true,
    };

    let typing = typing::view(
        typing_text,
        typing_animation,
        config,
        theme,
        is_focused_window,
    );

    let filehost_url = clients.get_filehost(server);

    let channel_state = clients.channel_state(server, channel);
    let our_nick_user = our_nick
        .filter(|_| our_user.is_none())
        .cloned()
        .map(User::from);

    let text_input = show_text_input.then(|| {
        input_view::view(
            &state.input_view,
            our_user.or(our_nick_user.as_ref()),
            Some((channel, channel_state)),
            input_view::user_lookup(&state.buffer, clients),
            users,
            &state.server,
            registry,
            clients.get_multiline_limits(server),
            clients.get_server_can_send_mentions(server),
            config,
            theme,
            filehost_url,
        )
        .map(Message::InputView)
    });

    let content = column![topic, messages];

    let show_nicklist = settings
        .map_or(config.buffer.channel.nicklist.enabled, |settings| {
            settings.channel.nicklist.enabled
        });

    let content =
        match (show_nicklist, config.buffer.channel.nicklist.position) {
            (true, data::channel::Position::Left) => row![nick_list, content],
            (true, data::channel::Position::Right) => row![content, nick_list],
            (false, _) => { row![content] }.height(Length::Fill),
        }
        .spacing(4)
        .padding(padding::left(8).right(8));

    let body: Element<Message> =
        if typing::show_row(show_typing, typing_style, has_typing_text) {
            let typing_overlay: Element<'a, Message> = container(typing)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(padding::left(2))
                .align_y(iced::alignment::Vertical::Bottom)
                .boxed();

            column![
                stack![content, typing_overlay].height(Length::Fill),
                text_input
            ]
            .height(Length::Fill)
            .boxed()
        } else {
            column![stack![content].height(Length::Fill), text_input]
                .height(Length::Fill)
                .boxed()
        };

    container(body).width(Length::Fill).height(Length::Fill)
}

#[derive(Debug, Clone)]
pub struct Channel {
    pub buffer: buffer::Upstream,
    pub server: Server,
    pub target: target::Channel,
    pub scroll_view: scroll_view::State,
    pub input_view: input_view::State,
    pub message_focus: message_focus::Manager,
}

impl Channel {
    pub fn new(
        server: Server,
        target: target::Channel,
        clients: &data::client::Map,
        storage: &mut storage::Manager,
        pane_size: Size,
        config: &Config,
    ) -> Self {
        let buffer = buffer::Upstream::Channel(server.clone(), target.clone());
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
            target,
            scroll_view: scroll_view::State::new(
                pane_size, kind, storage, config,
            ),
            message_focus: message_focus::Manager::new(),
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
                    self.message_focus.focused_mut(),
                    config.buffer.chathistory.infinite_scroll,
                    history::KindRef::Channel(&self.server, &self.target),
                    Some(&self.buffer),
                    clients,
                    buffers_context,
                    focused_window,
                    models,
                    storage,
                    previews,
                    config,
                );

                if let Some(scroll_view::Event::ContextMenu(
                    context_menu::Event::Reply {
                        msgid,
                        time,
                        to_nick,
                    },
                )) = event
                {
                    let (reply_task, _) = self.input_view.update(
                        input_view::Message::SetDraftReply {
                            msgid: msgid.clone(),
                            time,
                            to_nick: to_nick.clone(),
                        },
                        self.message_focus.is_focused(),
                        &self.buffer,
                        clients,
                        buffers_context,
                        focused_window,
                        models,
                        storage,
                        config,
                    );

                    return (
                        Task::batch([
                            command.map(Message::ScrollView),
                            reply_task.map(Message::InputView),
                        ]),
                        Some(Event::ContextMenu(context_menu::Event::Reply {
                            msgid,
                            time,
                            to_nick,
                        })),
                    );
                }

                if let Some(event) = &event
                    && let Some((scroll_task, input_task, context_menu_event)) =
                        self.message_focus.handle_scroll_event(
                            event,
                            &mut self.scroll_view,
                            &mut self.input_view,
                            &self.buffer,
                            history::KindRef::Channel(
                                &self.server,
                                &self.target,
                            ),
                            clients,
                            buffers_context,
                            focused_window,
                            models,
                            storage,
                            previews,
                            config,
                        )
                {
                    return (
                        Task::batch([
                            command.map(Message::ScrollView),
                            scroll_task.map(Message::ScrollView),
                            input_task.map(Message::InputView),
                        ]),
                        context_menu_event.map(Event::ContextMenu),
                    );
                }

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
                    scroll_view::Event::GoToMessage(
                        buffer,
                        history_id,
                        buffer_action,
                    ) => Some(Event::GoToMessage(
                        buffer,
                        history_id,
                        buffer_action,
                    )),
                    scroll_view::Event::RequestOlderChathistory => {
                        Some(Event::RequestOlderChathistory)
                    }
                    scroll_view::Event::PreviewChanged => {
                        Some(Event::PreviewChanged)
                    }
                    scroll_view::Event::HidePreview(
                        kind,
                        history_id,
                        time,
                        url,
                    ) => Some(Event::HidePreview(kind, history_id, time, url)),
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
                let was_focused = self.message_focus.is_focused();
                let (command, event) = self.input_view.update(
                    message,
                    was_focused,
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
                    }) => {
                        let command = Task::batch(vec![
                            command,
                            self.scroll_view
                                .scroll_to_end(
                                    history::KindRef::Channel(
                                        &self.server,
                                        &self.target,
                                    ),
                                    storage,
                                    config,
                                )
                                .map(Message::ScrollView),
                        ]);

                        (
                            command,
                            Some(Event::InputSent {
                                open_buffers,
                                was_join_command,
                            }),
                        )
                    }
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
                        event @ (input_view::Event::NavigateFocus(..)
                        | input_view::Event::ExitFocus
                        | input_view::Event::FocusAction(_)),
                    ) => {
                        let (scroll_task, input_task, context_menu_event) =
                            self.message_focus.handle_input_event(
                                event,
                                &mut self.scroll_view,
                                &mut self.input_view,
                                &self.buffer,
                                history::KindRef::Channel(
                                    &self.server,
                                    &self.target,
                                ),
                                clients,
                                buffers_context,
                                focused_window,
                                models,
                                storage,
                                previews,
                                config,
                            );
                        (
                            Task::batch([
                                command,
                                scroll_task.map(Message::ScrollView),
                                input_task.map(Message::InputView),
                            ]),
                            context_menu_event.map(Event::ContextMenu),
                        )
                    }
                    None => (command, None),
                }
            }
            Message::ContextMenu(message) => (
                Task::none(),
                context_menu::update(message).map(Event::ContextMenu),
            ),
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
            Message::Topic(message) => (
                Task::none(),
                topic::update(message).map(|event| match event {
                    topic::Event::ContextMenu(event) => {
                        Event::ContextMenu(event)
                    }
                    topic::Event::OpenChannel(
                        server,
                        channel,
                        buffer_action,
                    ) => Event::OpenBuffers(
                        server,
                        vec![(Target::Channel(channel), buffer_action)],
                    ),
                    topic::Event::ShowChannel(
                        server,
                        channel,
                        buffer_action,
                    ) => Event::ShowBuffers(
                        server,
                        vec![(Target::Channel(channel), buffer_action)],
                    ),
                    topic::Event::OpenUrl(url) => Event::OpenUrl(url),
                }),
            ),
        }
    }

    pub fn focus(&self) -> Task<Message> {
        self.input_view.focus().map(Message::InputView)
    }

    pub fn reset(&mut self) {
        self.input_view.reset();
    }

    pub fn has_typing_activity(&self, clients: &data::client::Map) -> bool {
        clients.get_server_show_typing(&self.server)
            && clients.get_server_supports_typing(&self.server)
            && clients.has_channel_typing_users(&self.server, &self.target)
    }

    fn typing_text(
        &self,
        clients: &data::client::Map,
        filter_chain: FilterChain,
    ) -> Option<String> {
        let server = &self.server;
        let channel = &self.target;
        let casemapping = clients.get_server_casemapping_or_default(server);

        typing::typing_text(
            clients.get_server_show_typing(server),
            clients.get_server_supports_typing(server),
            clients.nickname(server).map(Nick::as_str),
            &typing::visible_nicks(
                &clients.get_channel_typing_users(server, channel),
                Some(channel),
                server,
                filter_chain,
                casemapping,
            ),
            casemapping,
        )
    }
}

fn topic<'a>(
    state: &'a Channel,
    clients: &'a data::client::Map,
    users: Option<&'a ChannelUsers>,
    our_user: Option<&'a User>,
    settings: Option<&'a buffer::Settings>,
    config: &'a Config,
    theme: &'a Theme,
    previews: &'a preview::Collection,
    channels_context: &'a dyn context_menu::ChannelsContext,
) -> Option<Element<'a, Message>> {
    let topic_enabled = settings
        .map_or(config.buffer.channel.topic_banner.enabled, |settings| {
            settings.channel.topic_banner.enabled
        });

    if !topic_enabled {
        return None;
    }

    let chantypes = clients.get_server_chantypes_or_default(&state.server);
    let casemapping = clients.get_server_casemapping_or_default(&state.server);
    let prefix = clients.get_server_prefix_or_default(&state.server);

    let topic = clients.get_channel_topic(&state.server, &state.target)?;

    Some(
        topic::view(
            &state.server,
            chantypes,
            casemapping,
            prefix,
            &state.target,
            topic.content.as_ref()?,
            topic.who.as_ref(),
            topic.time.as_ref(),
            config.buffer.channel.topic_banner.max_lines,
            users,
            our_user,
            config,
            theme,
            clients.get_registry(&state.server),
            previews,
            channels_context,
        )
        .map(Message::Topic)
        .boxed(),
    )
}

mod nick_list {
    use context_menu::Message;
    use data::user::ChannelUsers;
    use data::{Config, Server, User, isupport, metadata, target};
    use iced::widget::{Scrollable, scrollable};
    use iced::{Length, Widget};

    use crate::buffer::context_menu;
    use crate::widget::user_display::UserDisplay;
    use crate::widget::{Column, Renderer};
    use crate::{Theme, theme};

    pub fn view<'a>(
        server: &'a Server,
        prefix: &'a [isupport::PrefixMap],
        channel: &'a target::Channel,
        registry: &'a dyn metadata::Registry,
        previews: &'a data::preview::Collection,
        users: Option<&'a ChannelUsers>,
        our_user: Option<&'a User>,
        config: &'a Config,
        theme: &'a Theme,
    ) -> impl Widget<Message, Theme, Renderer> + 'a {
        let nicklist_config = &config.buffer.channel.nicklist;

        let mut max_width = 0.0_f32;
        let rows = users
            .into_iter()
            .flatten()
            .map(|user| {
                let user_display = UserDisplay::new(
                    user,
                    nicklist_config.show_access_levels,
                    nicklist_config.show_bot_icon,
                    false,
                    registry,
                    &config.display.nicklist_nickname,
                    nicklist_config
                        .truncate
                        .or(config.buffer.nickname.truncate),
                    config.display.truncation_character,
                    None,
                    true,
                );
                max_width = max_width.max(user_display.width(config));
                context_menu::user(
                    user_display.into_element(
                        user,
                        user.is_away(),
                        false,
                        None,
                        None,
                        false,
                        true,
                        false,
                        theme,
                        config,
                    ),
                    server,
                    prefix,
                    Some(channel),
                    registry,
                    previews,
                    user,
                    Some(user),
                    our_user,
                    None,
                    config,
                    theme,
                    config
                        .actions
                        .nicklist
                        .click_username
                        .as_ref()
                        .unwrap_or(&config.actions.buffer.click_username),
                )
            })
            .collect();

        let width = match nicklist_config.width {
            Some(width) => width,
            None => max_width + 1.0,
        };

        let content = Column::from_vec(rows);

        Scrollable::new(content)
            .direction(scrollable::Direction::Vertical(
                scrollable::Scrollbar::default()
                    .width(nicklist_config.scrollbar.width)
                    .scroller_width(nicklist_config.scrollbar.scroller_width)
                    .spacing(4),
            ))
            .width(Length::Fixed(width))
            .style(if nicklist_config.scrollbar.hidden {
                theme::scrollable::hidden
            } else {
                theme::scrollable::primary
            })
            .smooth_scroll(config.runtime.smooth_scrolling)
    }
}
