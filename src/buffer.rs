use std::borrow::Cow;
use std::fmt;

use data::buffer::{self, BuffersContext};
pub use data::buffer::{Internal, Settings, Upstream};
use data::config::buffer::text_input::Autocomplete;
use data::dashboard::BufferAction;
use data::history::filter::FilterChain;
use data::history::{self, model, storage};
use data::target::{self, Target, TargetRef};
use data::user::Nick;
use data::{Config, Image, client, file_transfer, input, message, preview};
use iced::advanced::widget;
use iced::advanced::widget::operation::focusable;
use iced::{Size, Task, Widget};

pub use self::channel::Channel;
pub use self::channel_discovery::ChannelDiscovery;
pub use self::config_editor::ConfigEditor;
pub use self::file_transfers::FileTransfers;
pub use self::input_view::FocusAction;
pub use self::logs::Logs;
pub use self::message_feed::MessageFeed;
pub use self::message_focus::FocusDirection;
pub use self::query::Query;
pub use self::search::Search;
pub use self::server::Server;
use crate::Theme;
use crate::screen::dashboard::sidebar;
use crate::widget::Renderer;

pub mod channel;
pub mod channel_discovery;
pub mod config_editor;
pub mod context_menu;
pub mod empty;
pub mod file_transfers;
mod input_view;
pub mod logs;
pub mod message_feed;
pub mod message_focus;
mod message_view;
pub mod query;
mod scroll_view;
pub mod search;
pub mod server;
pub mod typing;

pub type Highlights = MessageFeed;
pub type ChannelMonitor = MessageFeed;

#[derive(Clone, Debug)]
pub enum Buffer {
    Empty,
    Channel(Channel),
    Server(Server),
    Query(Query),
    FileTransfers(FileTransfers),
    Logs(Logs),
    Highlights(Highlights),
    ChannelMonitor(ChannelMonitor),
    ChannelDiscovery(ChannelDiscovery),
    ConfigEditor(ConfigEditor),
    Search(Search),
}

#[derive(Debug, Clone)]
pub enum Message {
    Channel(channel::Message),
    Server(server::Message),
    Query(query::Message),
    FileTransfers(file_transfers::Message),
    Logs(logs::Message),
    Highlights(message_feed::Message),
    ChannelMonitor(message_feed::Message),
    ChannelList(channel_discovery::Message),
    ConfigEditor(config_editor::Message),
    Search(search::Message),
}

pub enum Event {
    ContextMenu(context_menu::Event),
    OpenBuffers(data::Server, Vec<(Target, BufferAction)>),
    ShowBuffers(data::Server, Vec<(Target, BufferAction)>),
    OpenInternalBuffer(buffer::Internal),
    OpenServer(String),
    Reconnect(data::Server),
    LeaveBuffers(Vec<Target>, Option<String>),
    SelectedServer(data::Server),
    GoToMessage(buffer::Upstream, message::MessageLink, BufferAction),
    RequestOlderChathistory,
    PreviewChanged,
    HidePreview(history::Kind, history::Id, message::Time, url::Url),
    MarkAsRead(history::Kind),
    OpenUrl(String),
    ImagePreview(Image),
    ExpandMessage(message::Time, history::Id),
    ContractMessage(message::Time, history::Id),
    InputSent {
        open_buffers: Vec<(Target, BufferAction)>,
        was_join_command: bool,
    },
    SendUnsafeList(data::Server),
    ConfigSaved,
    FilehostUpload {
        server: data::Server,
        target: Option<Target>,
        file_paths: Vec<std::path::PathBuf>,
        upload_ids: Vec<u32>,
        abort_registrations: Vec<futures::future::AbortRegistration>,
    },
}

impl Buffer {
    pub fn from_data(
        buffer: data::Buffer,
        clients: &client::Map,
        storage: &mut storage::Manager,
        pane_size: Size,
        config: &Config,
    ) -> Self {
        match buffer {
            data::Buffer::Upstream(upstream) => match upstream {
                buffer::Upstream::Server(server) => Self::Server(Server::new(
                    server, clients, storage, pane_size, config,
                )),
                buffer::Upstream::Channel(server, channel) => {
                    Self::Channel(Channel::new(
                        server, channel, clients, storage, pane_size, config,
                    ))
                }
                buffer::Upstream::Query(server, query) => {
                    Self::Query(Query::new(
                        server, query, clients, storage, pane_size, config,
                    ))
                }
            },
            data::Buffer::Internal(internal) => match internal {
                buffer::Internal::FileTransfers => {
                    Self::FileTransfers(FileTransfers::new())
                }
                buffer::Internal::Logs => {
                    Self::Logs(Logs::new(pane_size, storage, config))
                }
                buffer::Internal::Highlights => {
                    Self::Highlights(Highlights::new(
                        message_feed::Kind::Highlights,
                        pane_size,
                        storage,
                        config,
                    ))
                }
                buffer::Internal::ChannelMonitor => {
                    Self::ChannelMonitor(ChannelMonitor::new(
                        message_feed::Kind::ChannelMonitor,
                        pane_size,
                        storage,
                        config,
                    ))
                }
                buffer::Internal::ChannelDiscovery(server) => {
                    Self::ChannelDiscovery(ChannelDiscovery::new(server))
                }
                buffer::Internal::ConfigEditor => {
                    Self::ConfigEditor(ConfigEditor::new())
                }
                buffer::Internal::Search(query) => {
                    Self::Search(Search::new(query))
                }
            },
        }
    }
    pub fn empty() -> Self {
        Self::Empty
    }

    pub fn upstream(&self) -> Option<&buffer::Upstream> {
        match self {
            Buffer::Channel(state) => Some(&state.buffer),
            Buffer::Server(state) => Some(&state.buffer),
            Buffer::Query(state) => Some(&state.buffer),
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => None,
        }
    }

    pub fn internal(&self) -> Option<buffer::Internal> {
        match self {
            Buffer::Empty
            | Buffer::Channel(_)
            | Buffer::Server(_)
            | Buffer::Query(_) => None,
            Buffer::FileTransfers(_) => Some(buffer::Internal::FileTransfers),
            Buffer::Logs(_) => Some(buffer::Internal::Logs),
            Buffer::Highlights(_) => Some(buffer::Internal::Highlights),
            Buffer::ChannelMonitor(_) => Some(buffer::Internal::ChannelMonitor),
            Buffer::ChannelDiscovery(state) => {
                Some(buffer::Internal::ChannelDiscovery(state.server.clone()))
            }
            Buffer::ConfigEditor(_) => Some(buffer::Internal::ConfigEditor),
            Buffer::Search(_) => Some(buffer::Internal::Search(None)),
        }
    }

    pub fn data(&self) -> Option<data::Buffer> {
        match self {
            Buffer::Empty => None,
            Buffer::Channel(state) => {
                Some(data::Buffer::Upstream(state.buffer.clone()))
            }
            Buffer::Server(state) => {
                Some(data::Buffer::Upstream(state.buffer.clone()))
            }
            Buffer::Query(state) => {
                Some(data::Buffer::Upstream(state.buffer.clone()))
            }
            Buffer::FileTransfers(_) => {
                Some(data::Buffer::Internal(buffer::Internal::FileTransfers))
            }
            Buffer::Logs(_) => {
                Some(data::Buffer::Internal(buffer::Internal::Logs))
            }
            Buffer::Highlights(_) => {
                Some(data::Buffer::Internal(buffer::Internal::Highlights))
            }
            Buffer::ChannelMonitor(_) => {
                Some(data::Buffer::Internal(buffer::Internal::ChannelMonitor))
            }
            Buffer::ChannelDiscovery(state) => Some(data::Buffer::Internal(
                buffer::Internal::ChannelDiscovery(state.server.clone()),
            )),
            Buffer::ConfigEditor(_) => {
                Some(data::Buffer::Internal(buffer::Internal::ConfigEditor))
            }
            Buffer::Search(_) => {
                Some(data::Buffer::Internal(buffer::Internal::Search(None)))
            }
        }
    }

    pub fn rename_server(&mut self, server: &data::Server) {
        match self {
            Buffer::Channel(state) if state.server == *server => {
                state.server = server.clone();
                state.buffer = buffer::Upstream::Channel(
                    server.clone(),
                    state.target.clone(),
                );
            }
            Buffer::Query(state) if state.server == *server => {
                state.server = server.clone();
                state.buffer = buffer::Upstream::Query(
                    server.clone(),
                    state.target.clone(),
                );
            }
            Buffer::Server(state) if state.server == *server => {
                state.server = server.clone();
                state.buffer = buffer::Upstream::Server(server.clone());
            }
            Buffer::ChannelDiscovery(state)
                if state.server.as_ref() == Some(server) =>
            {
                state.server = Some(server.clone());
            }
            _ => (),
        }
    }

    pub fn server(&self) -> Option<data::Server> {
        match self {
            Buffer::Channel(state) => Some(state.server.clone()),
            Buffer::Query(state) => Some(state.server.clone()),
            Buffer::Server(state) => Some(state.server.clone()),
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => None,
        }
    }

    pub fn target(&self) -> Option<Target> {
        match self {
            Buffer::Channel(state) => {
                Some(Target::Channel(state.target.clone()))
            }
            Buffer::Query(state) => Some(Target::Query(state.target.clone())),
            Buffer::Empty
            | Buffer::Server(_)
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => None,
        }
    }

    pub fn target_ref<'a>(&'a self) -> Option<TargetRef<'a>> {
        match self {
            Buffer::Channel(state) => Some(TargetRef::Channel(&state.target)),
            Buffer::Query(state) => Some(TargetRef::Query(&state.target)),
            Buffer::Empty
            | Buffer::Server(_)
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ConfigEditor(_) => None,
        }
    }

    fn scroll_view(&self) -> Option<&scroll_view::State> {
        match self {
            Buffer::Server(state) => Some(&state.scroll_view),
            Buffer::Channel(state) => Some(&state.scroll_view),
            Buffer::Query(state) => Some(&state.scroll_view),
            Buffer::Logs(state) => Some(&state.scroll_view),
            Buffer::Highlights(state) => Some(&state.scroll_view),
            Buffer::ChannelMonitor(state) => Some(&state.scroll_view),
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ConfigEditor(_) => None,
        }
    }

    fn scroll_view_mut_with_kind_ref(
        &mut self,
    ) -> Option<(&mut scroll_view::State, history::KindRef<'_>)> {
        match self {
            Buffer::Server(state) => Some((
                &mut state.scroll_view,
                history::KindRef::Server(&state.server),
            )),
            Buffer::Channel(state) => Some((
                &mut state.scroll_view,
                history::KindRef::Channel(&state.server, &state.target),
            )),
            Buffer::Query(state) => Some((
                &mut state.scroll_view,
                history::KindRef::Query(&state.server, &state.target),
            )),
            Buffer::Logs(state) => {
                Some((&mut state.scroll_view, history::KindRef::Logs))
            }
            Buffer::Highlights(state) => {
                Some((&mut state.scroll_view, history::KindRef::Highlights))
            }
            Buffer::ChannelMonitor(state) => {
                Some((&mut state.scroll_view, history::KindRef::ChannelMonitor))
            }
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ConfigEditor(_) => None,
        }
    }

    pub fn reaction_message(
        &self,
        msgid: message::Id,
        text: Cow<'static, str>,
        unreact: bool,
    ) -> Option<Message> {
        match self {
            Buffer::Channel(_) => Some(Message::Channel(
                channel::Message::ScrollView(if unreact {
                    scroll_view::Message::Unreacted { msgid, text }
                } else {
                    scroll_view::Message::Reacted { msgid, text }
                }),
            )),
            Buffer::Query(_) => {
                Some(Message::Query(query::Message::ScrollView(if unreact {
                    scroll_view::Message::Unreacted { msgid, text }
                } else {
                    scroll_view::Message::Reacted { msgid, text }
                })))
            }
            Buffer::Empty
            | Buffer::Server(_)
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => None,
        }
    }

    pub fn update(
        &mut self,
        message: Message,
        clients: &mut client::Map,
        buffers_context: &dyn BuffersContext,
        focused_window: &Option<iced::window::Id>,
        models: &model::Manager,
        storage: &mut storage::Manager,
        previews: &preview::Collection,
        file_transfers: &mut file_transfer::Manager,
        config: &Config,
    ) -> (Task<Message>, Option<Event>) {
        match (self, message) {
            (Buffer::Channel(state), Message::Channel(message)) => {
                let (command, event) = state.update(
                    message,
                    clients,
                    buffers_context,
                    focused_window,
                    models,
                    storage,
                    previews,
                    config,
                );

                let event = event.map(|event| match event {
                    channel::Event::ContextMenu(event) => {
                        Event::ContextMenu(event)
                    }
                    channel::Event::OpenBuffers(server, targets) => {
                        Event::OpenBuffers(server, targets)
                    }
                    channel::Event::ShowBuffers(server, targets) => {
                        Event::ShowBuffers(server, targets)
                    }
                    channel::Event::OpenInternalBuffer(buffer) => {
                        Event::OpenInternalBuffer(buffer)
                    }
                    channel::Event::OpenServer(server) => {
                        Event::OpenServer(server)
                    }
                    channel::Event::Reconnect(server) => {
                        Event::Reconnect(server)
                    }
                    channel::Event::LeaveBuffers(targets, reason) => {
                        Event::LeaveBuffers(targets, reason)
                    }
                    channel::Event::RequestOlderChathistory => {
                        Event::RequestOlderChathistory
                    }
                    channel::Event::PreviewChanged => Event::PreviewChanged,
                    channel::Event::HidePreview(
                        kind,
                        history_id,
                        time,
                        url,
                    ) => Event::HidePreview(kind, history_id, time, url),
                    channel::Event::MarkAsRead(kind) => Event::MarkAsRead(kind),
                    channel::Event::OpenUrl(url) => Event::OpenUrl(url),
                    channel::Event::ImagePreview(image) => {
                        Event::ImagePreview(image)
                    }
                    channel::Event::ExpandMessage(time, history_id) => {
                        Event::ExpandMessage(time, history_id)
                    }
                    channel::Event::ContractMessage(time, history_id) => {
                        Event::ContractMessage(time, history_id)
                    }
                    channel::Event::GoToMessage(
                        buffer,
                        hash,
                        buffer_action,
                    ) => Event::GoToMessage(buffer, hash, buffer_action),
                    channel::Event::InputSent {
                        open_buffers,
                        was_join_command,
                    } => Event::InputSent {
                        open_buffers,
                        was_join_command,
                    },
                    channel::Event::FilehostUpload {
                        server,
                        target,
                        file_paths,
                        upload_ids,
                        abort_registrations,
                    } => Event::FilehostUpload {
                        server,
                        target,
                        file_paths,
                        upload_ids,
                        abort_registrations,
                    },
                });

                (command.map(Message::Channel), event)
            }
            (Buffer::Server(state), Message::Server(message)) => {
                let (command, event) = state.update(
                    message,
                    clients,
                    buffers_context,
                    focused_window,
                    models,
                    storage,
                    previews,
                    config,
                );

                let event = event.map(|event| match event {
                    server::Event::ContextMenu(event) => {
                        Event::ContextMenu(event)
                    }
                    server::Event::OpenInternalBuffer(buffer) => {
                        Event::OpenInternalBuffer(buffer)
                    }
                    server::Event::OpenServer(server) => {
                        Event::OpenServer(server)
                    }
                    server::Event::Reconnect(server) => {
                        Event::Reconnect(server)
                    }
                    server::Event::OpenBuffers(server, targets) => {
                        Event::OpenBuffers(server, targets)
                    }
                    server::Event::ShowBuffers(server, targets) => {
                        Event::ShowBuffers(server, targets)
                    }
                    server::Event::LeaveBuffers(targets, reason) => {
                        Event::LeaveBuffers(targets, reason)
                    }
                    server::Event::MarkAsRead(kind) => Event::MarkAsRead(kind),
                    server::Event::OpenUrl(url) => Event::OpenUrl(url),
                    server::Event::ImagePreview(image) => {
                        Event::ImagePreview(image)
                    }
                    server::Event::ExpandMessage(time, history_id) => {
                        Event::ExpandMessage(time, history_id)
                    }
                    server::Event::ContractMessage(time, history_id) => {
                        Event::ContractMessage(time, history_id)
                    }
                    server::Event::InputSent {
                        open_buffers,
                        was_join_command,
                    } => Event::InputSent {
                        open_buffers,
                        was_join_command,
                    },
                    server::Event::FilehostUpload {
                        server,
                        target,
                        file_paths,
                        upload_ids,
                        abort_registrations,
                    } => Event::FilehostUpload {
                        server,
                        target,
                        file_paths,
                        upload_ids,
                        abort_registrations,
                    },
                });

                (command.map(Message::Server), event)
            }
            (Buffer::Query(state), Message::Query(message)) => {
                let (command, event) = state.update(
                    message,
                    clients,
                    buffers_context,
                    focused_window,
                    models,
                    storage,
                    previews,
                    config,
                );

                let event = event.map(|event| match event {
                    query::Event::ContextMenu(event) => {
                        Event::ContextMenu(event)
                    }
                    query::Event::OpenBuffers(server, targets) => {
                        Event::OpenBuffers(server, targets)
                    }
                    query::Event::ShowBuffers(server, targets) => {
                        Event::ShowBuffers(server, targets)
                    }
                    query::Event::OpenInternalBuffer(buffer) => {
                        Event::OpenInternalBuffer(buffer)
                    }
                    query::Event::OpenServer(server) => {
                        Event::OpenServer(server)
                    }
                    query::Event::Reconnect(server) => Event::Reconnect(server),
                    query::Event::LeaveBuffers(targets, reason) => {
                        Event::LeaveBuffers(targets, reason)
                    }
                    query::Event::RequestOlderChathistory => {
                        Event::RequestOlderChathistory
                    }
                    query::Event::PreviewChanged => Event::PreviewChanged,
                    query::Event::HidePreview(kind, history_id, time, url) => {
                        Event::HidePreview(kind, history_id, time, url)
                    }
                    query::Event::MarkAsRead(kind) => Event::MarkAsRead(kind),
                    query::Event::OpenUrl(url) => Event::OpenUrl(url),
                    query::Event::ImagePreview(image) => {
                        Event::ImagePreview(image)
                    }
                    query::Event::ExpandMessage(time, history_id) => {
                        Event::ExpandMessage(time, history_id)
                    }
                    query::Event::ContractMessage(time, history_id) => {
                        Event::ContractMessage(time, history_id)
                    }
                    query::Event::InputSent {
                        open_buffers,
                        was_join_command,
                    } => Event::InputSent {
                        open_buffers,
                        was_join_command,
                    },
                    query::Event::FilehostUpload {
                        server,
                        target,
                        file_paths,
                        upload_ids,
                        abort_registrations,
                    } => Event::FilehostUpload {
                        server,
                        target,
                        file_paths,
                        upload_ids,
                        abort_registrations,
                    },
                });

                (command.map(Message::Query), event)
            }
            (Buffer::FileTransfers(state), Message::FileTransfers(message)) => {
                let command = state.update(message, file_transfers, config);

                (command.map(Message::FileTransfers), None)
            }
            (
                Buffer::ChannelDiscovery(state),
                Message::ChannelList(message),
            ) => {
                let (command, event) = state.update(message, config);

                let event = event.map(|event| match event {
                    channel_discovery::Event::SelectedServer(server) => {
                        Event::SelectedServer(server)
                    }
                    channel_discovery::Event::SendUnsafeList(server) => {
                        Event::SendUnsafeList(server)
                    }
                    channel_discovery::Event::OpenUrl(url) => {
                        Event::OpenUrl(url)
                    }
                    channel_discovery::Event::OpenChannelForServer(
                        server,
                        channel,
                        buffer_action,
                        join,
                    ) => {
                        if join {
                            Event::OpenBuffers(
                                server,
                                vec![(Target::Channel(channel), buffer_action)],
                            )
                        } else {
                            Event::ShowBuffers(
                                server,
                                vec![(Target::Channel(channel), buffer_action)],
                            )
                        }
                    }
                    channel_discovery::Event::ContextMenu(event) => {
                        Event::ContextMenu(event)
                    }
                });

                (command.map(Message::ChannelList), event)
            }
            (Buffer::ConfigEditor(state), Message::ConfigEditor(message)) => {
                let (command, event) = state.update(message, config);

                let event = event.map(|event| match event {
                    config_editor::Event::ConfigSaved => Event::ConfigSaved,
                });

                (command.map(Message::ConfigEditor), event)
            }
            (Buffer::Search(state), Message::Search(message)) => {
                let (command, event) =
                    state.update(message, clients, storage, config);

                let event = event.map(|event| match event {
                    search::Event::ContextMenu(event) => {
                        Event::ContextMenu(event)
                    }
                    search::Event::OpenBuffer(
                        server,
                        target,
                        buffer_action,
                    ) => Event::OpenBuffers(
                        server,
                        vec![(target, buffer_action)],
                    ),
                    search::Event::ShowBuffer(
                        server,
                        target,
                        buffer_action,
                    ) => Event::ShowBuffers(
                        server,
                        vec![(target, buffer_action)],
                    ),
                    search::Event::GoToMessage(
                        buffer,
                        message,
                        buffer_action,
                    ) => Event::GoToMessage(buffer, message, buffer_action),
                    search::Event::OpenUrl(url) => Event::OpenUrl(url),
                });

                (command.map(Message::Search), event)
            }
            (Buffer::Logs(state), Message::Logs(message)) => {
                let (command, event) = state.update(
                    message,
                    clients,
                    buffers_context,
                    focused_window,
                    models,
                    storage,
                    previews,
                    config,
                );

                let event = event.map(|event| match event {
                    logs::Event::ContextMenu(event) => {
                        Event::ContextMenu(event)
                    }
                    logs::Event::MarkAsRead => {
                        Event::MarkAsRead(history::Kind::Logs)
                    }
                    logs::Event::OpenUrl(url) => Event::OpenUrl(url),
                    logs::Event::ImagePreview(image) => {
                        Event::ImagePreview(image)
                    }
                    logs::Event::ExpandMessage(time, history_id) => {
                        Event::ExpandMessage(time, history_id)
                    }
                    logs::Event::ContractMessage(time, history_id) => {
                        Event::ContractMessage(time, history_id)
                    }
                });

                (command.map(Message::Logs), event)
            }
            (Buffer::Highlights(state), Message::Highlights(message))
            | (
                Buffer::ChannelMonitor(state),
                Message::ChannelMonitor(message),
            ) => {
                let kind = state.kind;
                let (command, event) = state.update(
                    message,
                    clients,
                    buffers_context,
                    focused_window,
                    models,
                    storage,
                    previews,
                    config,
                );

                (
                    command.map(move |message| {
                        map_message_feed_message(kind, message)
                    }),
                    event.map(|event| {
                        map_message_feed_event(event, kind.history())
                    }),
                )
            }
            _ => (Task::none(), None),
        }
    }

    pub fn view<'a>(
        &'a self,
        typing_animation: Option<&'a typing::Animation>,
        clients: &'a client::Map,
        file_transfers: &'a file_transfer::Manager,
        models: &'a model::Manager,
        previews: &'a preview::Collection,
        filter_chain: FilterChain,
        settings: Option<&'a buffer::Settings>,
        config: &'a Config,
        theme: &'a Theme,
        sidebar: &'a sidebar::Sidebar,
        is_focused_pane: bool,
        is_focused_window: bool,
        channels_context: &'a dyn context_menu::ChannelsContext,
    ) -> impl Widget<Message, Theme, Renderer> + 'a {
        match self {
            Buffer::Empty => empty::view(config, sidebar).boxed(),
            Buffer::Channel(state) => channel::view(
                state,
                typing_animation,
                clients,
                models,
                previews,
                filter_chain,
                settings,
                config,
                theme,
                is_focused_pane,
                is_focused_window,
                channels_context,
            )
            .map(Message::Channel)
            .boxed(),
            Buffer::Server(state) => server::view(
                state,
                clients,
                models,
                previews,
                config,
                theme,
                is_focused_pane,
                channels_context,
            )
            .map(Message::Server)
            .boxed(),
            Buffer::Query(state) => query::view(
                state,
                typing_animation,
                clients,
                models,
                previews,
                filter_chain,
                config,
                theme,
                is_focused_pane,
                is_focused_window,
                channels_context,
            )
            .map(Message::Query)
            .boxed(),
            Buffer::FileTransfers(state) => {
                file_transfers::view(state, file_transfers, config, theme)
                    .map(Message::FileTransfers)
                    .boxed()
            }
            Buffer::Logs(state) => {
                logs::view(state, models, config, theme, channels_context)
                    .map(Message::Logs)
                    .boxed()
            }
            Buffer::Highlights(state) | Buffer::ChannelMonitor(state) => {
                let kind = state.kind;

                message_feed::view(
                    state,
                    clients,
                    models,
                    previews,
                    config,
                    theme,
                    channels_context,
                )
                .map(move |message| map_message_feed_message(kind, message))
                .boxed()
            }
            Buffer::ChannelDiscovery(state) => channel_discovery::view(
                state,
                clients,
                config,
                theme,
                channels_context,
            )
            .map(Message::ChannelList)
            .boxed(),
            Buffer::ConfigEditor(state) => {
                config_editor::view(state, config, theme)
                    .map(Message::ConfigEditor)
                    .boxed()
            }
            Buffer::Search(state) => search::view(
                state,
                clients,
                previews,
                filter_chain,
                config,
                theme,
                channels_context,
            )
            .map(Message::Search)
            .boxed(),
        }
    }

    pub fn has_typing_activity(&self, clients: &client::Map) -> bool {
        match self {
            Buffer::Channel(channel) => channel.has_typing_activity(clients),
            Buffer::Query(query) => query.has_typing_activity(clients),
            Buffer::Empty
            | Buffer::Server(_)
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => false,
        }
    }

    // TODO: Placeholder in case we need
    #[allow(unused)]
    pub fn get_server(&self, server: &data::Server) -> Option<&Server> {
        if let Buffer::Server(state) = self {
            (&state.server == server).then_some(state)
        } else {
            None
        }
    }

    // TODO: Placeholder in case we need
    #[allow(unused)]
    pub fn get_channel(
        &self,
        server: &data::Server,
        channel: &target::Channel,
    ) -> Option<&Channel> {
        if let Buffer::Channel(state) = self {
            (&state.server == server && state.target == *channel)
                .then_some(state)
        } else {
            None
        }
    }

    pub fn focus(&self) -> Task<Message> {
        match self {
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelMonitor(_) => {
                widget::operate(focusable::unfocus())
            }
            Buffer::ConfigEditor(config_editor) => {
                config_editor.focus().map(Message::ConfigEditor)
            }
            Buffer::Channel(channel) => channel.focus().map(Message::Channel),
            Buffer::Server(server) => server.focus().map(Message::Server),
            Buffer::Query(query) => query.focus().map(Message::Query),
            Buffer::ChannelDiscovery(channel_discovery) => {
                channel_discovery.focus().map(Message::ChannelList)
            }
            Buffer::Search(search) => search.focus().map(Message::Search),
        }
    }

    pub fn reset(&mut self) {
        match self {
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => {}
            Buffer::Channel(channel) => channel.reset(),
            Buffer::Server(server) => server.reset(),
            Buffer::Query(query) => query.reset(),
        }
    }

    pub fn insert_user_to_input(
        &mut self,
        nick: Nick,
        storage: &mut storage::Manager,
        autocomplete: &Autocomplete,
    ) {
        match self {
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => (),
            Buffer::Server(state) => state.input_view.insert_user(
                nick,
                state.buffer.clone(),
                storage,
                autocomplete,
            ),
            Buffer::Channel(state) => state.input_view.insert_user(
                nick,
                state.buffer.clone(),
                storage,
                autocomplete,
            ),
            Buffer::Query(state) => state.input_view.insert_user(
                nick,
                state.buffer.clone(),
                storage,
                autocomplete,
            ),
        }
    }

    pub fn process_input_completion_and_notice(
        &mut self,
        clients: &client::Map,
        storage: &storage::Manager,
        config: &Config,
    ) {
        match self {
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => (),
            Buffer::Server(state) => {
                state.input_view.process_completion_and_notice(
                    &state.buffer,
                    clients,
                    storage,
                    config,
                );
            }
            Buffer::Channel(state) => {
                state.input_view.process_completion_and_notice(
                    &state.buffer,
                    clients,
                    storage,
                    config,
                );
            }
            Buffer::Query(state) => {
                state.input_view.process_completion_and_notice(
                    &state.buffer,
                    clients,
                    storage,
                    config,
                );
            }
        }
    }

    pub fn scroll_up_page(&mut self) -> Task<Message> {
        let focus_task = self.clear_focus_mode_and_refocus();

        let mut scroll_task = Task::none();

        if let Buffer::ConfigEditor(state) = self {
            state.scroll_up_page();
        } else if let Some((scroll_view, kind_ref)) =
            self.scroll_view_mut_with_kind_ref()
        {
            let kind = history::Kind::from(kind_ref);

            scroll_task = scroll_view.scroll_up_page().map(move |message| {
                map_scroll_view_message(kind.clone(), message)
            });
        }

        focus_task.chain(scroll_task)
    }

    pub fn scroll_down_page(&mut self) -> Task<Message> {
        let focus_task = self.clear_focus_mode_and_refocus();

        let mut scroll_task = Task::none();

        if let Buffer::ConfigEditor(state) = self {
            state.scroll_down_page();
        } else if let Some((scroll_view, kind_ref)) =
            self.scroll_view_mut_with_kind_ref()
        {
            let kind = history::Kind::from(kind_ref);

            scroll_task = scroll_view.scroll_down_page().map(move |message| {
                map_scroll_view_message(kind.clone(), message)
            });
        }

        focus_task.chain(scroll_task)
    }

    pub fn scroll_to_start(
        &mut self,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> Task<Message> {
        let focus_task = self.clear_focus_mode_and_refocus();

        let mut scroll_task = Task::none();

        match self {
            Buffer::ConfigEditor(state) => {
                state.scroll_to_start();
            }
            Buffer::ChannelDiscovery(state) => {
                scroll_task = state.scroll_to_start().map(Message::ChannelList);
            }
            Buffer::Search(state) => {
                scroll_task = state.scroll_to_start().map(Message::Search);
            }
            _ => {
                if let Some((scroll_view, kind_ref)) =
                    self.scroll_view_mut_with_kind_ref()
                {
                    let kind = history::Kind::from(kind_ref);

                    scroll_task = scroll_view
                        .scroll_to_start(kind_ref, storage, config)
                        .map(move |message| {
                            map_scroll_view_message(kind.clone(), message)
                        });
                }
            }
        }

        focus_task.chain(scroll_task)
    }

    pub fn scroll_to_end(
        &mut self,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> Task<Message> {
        let focus_task = self.clear_focus_mode_and_refocus();

        let mut scroll_task = Task::none();

        match self {
            Buffer::ConfigEditor(state) => {
                state.scroll_to_end();
            }
            Buffer::ChannelDiscovery(state) => {
                scroll_task = state.scroll_to_end().map(Message::ChannelList);
            }
            Buffer::Search(state) => {
                scroll_task = state.scroll_to_end().map(Message::Search);
            }
            _ => {
                if let Some((scroll_view, kind_ref)) =
                    self.scroll_view_mut_with_kind_ref()
                {
                    let kind = history::Kind::from(kind_ref);

                    scroll_task = scroll_view
                        .scroll_to_end(kind_ref, storage, config)
                        .map(move |message| {
                            map_scroll_view_message(kind.clone(), message)
                        });
                }
            }
        }

        focus_task.chain(scroll_task)
    }

    pub fn scroll_to_message(
        &mut self,
        history_id: history::Id,
        time: message::Time,
        models: &model::Manager,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> Task<Message> {
        if let Some((scroll_view, kind_ref)) =
            self.scroll_view_mut_with_kind_ref()
        {
            let kind = history::Kind::from(kind_ref);

            scroll_view
                .scroll_to_message(
                    history_id,
                    time,
                    kind_ref,
                    models,
                    storage,
                    config,
                    true,
                    scroll_view::ScrollAnchor::Top,
                )
                .map(move |message| {
                    map_scroll_view_message(kind.clone(), message)
                })
        } else {
            Task::none()
        }
    }

    pub fn scroll_to_backlog(
        &mut self,
        models: &model::Manager,
        storage: &mut storage::Manager,
        config: &Config,
        highlight: bool,
    ) -> Task<Message> {
        if let Some((scroll_view, kind_ref)) =
            self.scroll_view_mut_with_kind_ref()
        {
            let kind = history::Kind::from(kind_ref);

            scroll_view
                .scroll_to_backlog(kind_ref, models, storage, config, highlight)
                .map(move |message| {
                    map_scroll_view_message(kind.clone(), message)
                })
        } else {
            Task::none()
        }
    }

    pub fn has_scroll_to(&self) -> bool {
        self.scroll_view()
            .is_some_and(scroll_view::State::has_scroll_to)
    }

    pub fn is_scrolled_to_bottom(&self) -> Option<bool> {
        self.scroll_view()
            .map(scroll_view::State::is_scrolled_to_bottom)
    }

    pub fn close_picker(&mut self) -> bool {
        match self {
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => false,
            Buffer::Server(state) => state.input_view.close_picker(),
            Buffer::Channel(state) => state.input_view.close_picker(),
            Buffer::Query(state) => state.input_view.close_picker(),
        }
    }

    pub fn clear_draft_reply(
        &mut self,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> bool {
        match self {
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => false,
            Buffer::Server(state) => state.input_view.clear_draft_reply(
                &state.buffer,
                storage,
                config,
            ),
            Buffer::Channel(state) => state.input_view.clear_draft_reply(
                &state.buffer,
                storage,
                config,
            ),
            Buffer::Query(state) => state.input_view.clear_draft_reply(
                &state.buffer,
                storage,
                config,
            ),
        }
    }

    pub fn update_pane_size(
        &mut self,
        pane_size: Size,
        models: &model::Manager,
        storage: &mut storage::Manager,
        config: &Config,
    ) {
        if let Some((scroll_view, kind_ref)) =
            self.scroll_view_mut_with_kind_ref()
        {
            scroll_view
                .update_pane_size(pane_size, kind_ref, models, storage, config);
        }
    }

    pub fn get_draft_reply(&mut self) -> Option<&input::DraftReply> {
        match self {
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => None,
            Buffer::Server(state) => state.input_view.draft_reply(),
            Buffer::Channel(state) => state.input_view.draft_reply(),
            Buffer::Query(state) => state.input_view.draft_reply(),
        }
    }

    pub fn set_reply_preview(&mut self, reply_preview: message::ReplyPreview) {
        match self {
            Buffer::Empty
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::Search(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_) => (),
            Buffer::Server(state) => {
                state.input_view.set_reply_preview(reply_preview);
            }
            Buffer::Channel(state) => {
                state.input_view.set_reply_preview(reply_preview);
            }
            Buffer::Query(state) => {
                state.input_view.set_reply_preview(reply_preview);
            }
        }
    }

    pub fn in_focus_mode(&self) -> bool {
        match self {
            Buffer::Channel(state) => state.message_focus.is_focused(),
            Buffer::Query(state) => state.message_focus.is_focused(),
            _ => false,
        }
    }

    // Returns whether the buffer was in focus mode
    pub fn clear_focus_mode(&mut self) -> bool {
        match self {
            Buffer::Channel(state) => state.message_focus.clear(),
            Buffer::Query(state) => state.message_focus.clear(),
            _ => false,
        }
    }

    pub fn clear_focus_mode_and_refocus(&mut self) -> Task<Message> {
        if self.clear_focus_mode() {
            self.focus()
        } else {
            Task::none()
        }
    }

    pub fn in_focus_menu(&self) -> bool {
        match self {
            Buffer::Channel(state) => state.message_focus.has_menu(),
            Buffer::Query(state) => state.message_focus.has_menu(),
            _ => false,
        }
    }

    pub fn has_focused_component(&self) -> bool {
        match self {
            Buffer::Channel(state) => {
                state.message_focus.has_focused_component()
            }
            Buffer::Query(state) => state.message_focus.has_focused_component(),
            _ => false,
        }
    }

    pub fn activate_focused_message_message(&self) -> Option<Message> {
        match self {
            Buffer::Channel(_) => {
                Some(Message::Channel(channel::Message::ScrollView(
                    scroll_view::Message::ActivateFocusedMessage,
                )))
            }
            Buffer::Query(_) => {
                Some(Message::Query(query::Message::ScrollView(
                    scroll_view::Message::ActivateFocusedMessage,
                )))
            }
            _ => None,
        }
    }

    pub fn open_focus_menu_message(&self) -> Option<Message> {
        match self {
            Buffer::Channel(_) => {
                Some(Message::Channel(channel::Message::ScrollView(
                    scroll_view::Message::OpenFocusMenu,
                )))
            }
            Buffer::Query(_) => Some(Message::Query(
                query::Message::ScrollView(scroll_view::Message::OpenFocusMenu),
            )),
            _ => None,
        }
    }

    pub fn close_focus_menu_message(&self) -> Option<Message> {
        match self {
            Buffer::Channel(_) => {
                Some(Message::Channel(channel::Message::ScrollView(
                    scroll_view::Message::FocusMenuClose,
                )))
            }
            Buffer::Query(_) => {
                Some(Message::Query(query::Message::ScrollView(
                    scroll_view::Message::FocusMenuClose,
                )))
            }
            _ => None,
        }
    }

    pub fn focus_navigate_message(
        &self,
        direction: FocusDirection,
        repeat: bool,
    ) -> Option<Message> {
        match self {
            Buffer::Channel(_) => {
                Some(Message::Channel(channel::Message::InputView(
                    input_view::Message::NavigateFocus(direction, repeat),
                )))
            }
            Buffer::Query(_) => {
                Some(Message::Query(query::Message::InputView(
                    input_view::Message::NavigateFocus(direction, repeat),
                )))
            }
            _ => None,
        }
    }

    pub fn focus_action_message(
        &self,
        action: input_view::FocusAction,
        clients: &client::Map,
    ) -> Option<Message> {
        // Gate the action on the same server capabilities the right-click
        // menu uses, so an unsupported keybind is a no-op.
        let server = self.server()?;
        let permitted = match action {
            FocusAction::CopyText | FocusAction::OpenLink => true,
            FocusAction::Reply => clients.get_server_can_send_replies(&server),
            FocusAction::OpenReactionModal => {
                clients.get_server_can_send_reactions(&server)
            }
            FocusAction::Redact => clients.get_server_can_redact(&server),
        };

        if !permitted {
            return None;
        }

        match self {
            Buffer::Channel(_) => {
                Some(Message::Channel(channel::Message::InputView(
                    input_view::Message::FocusAction(action),
                )))
            }
            Buffer::Query(_) => {
                Some(Message::Query(query::Message::InputView(
                    input_view::Message::FocusAction(action),
                )))
            }
            _ => None,
        }
    }

    pub fn exit_focus_mode_message(&self) -> Option<Message> {
        match self {
            Buffer::Channel(_) => Some(Message::Channel(
                channel::Message::InputView(input_view::Message::ExitFocus),
            )),
            Buffer::Query(_) => Some(Message::Query(
                query::Message::InputView(input_view::Message::ExitFocus),
            )),
            _ => None,
        }
    }
}

fn map_scroll_view_message(
    kind: history::Kind,
    message: scroll_view::Message,
) -> Message {
    match kind {
        history::Kind::Server(..) => {
            Message::Server(server::Message::ScrollView(message))
        }
        history::Kind::Channel(..) => {
            Message::Channel(channel::Message::ScrollView(message))
        }
        history::Kind::Query(..) => {
            Message::Query(query::Message::ScrollView(message))
        }
        history::Kind::Logs => {
            Message::Logs(logs::Message::ScrollView(message))
        }
        history::Kind::Highlights => {
            Message::Highlights(message_feed::Message::ScrollView(message))
        }
        history::Kind::ChannelMonitor => {
            Message::ChannelMonitor(message_feed::Message::ScrollView(message))
        }
    }
}

fn map_message_feed_message(
    kind: message_feed::Kind,
    message: message_feed::Message,
) -> Message {
    match kind {
        message_feed::Kind::Highlights => Message::Highlights(message),
        message_feed::Kind::ChannelMonitor => Message::ChannelMonitor(message),
    }
}

fn map_message_feed_event(
    event: message_feed::Event,
    kind: history::Kind,
) -> Event {
    match event {
        message_feed::Event::ContextMenu(event) => Event::ContextMenu(event),
        message_feed::Event::OpenBuffer(server, target, buffer_action) => {
            Event::OpenBuffers(server, vec![(target, buffer_action)])
        }
        message_feed::Event::ShowBuffer(server, target, buffer_action) => {
            Event::ShowBuffers(server, vec![(target, buffer_action)])
        }
        message_feed::Event::GoToMessage(buffer, message, buffer_action) => {
            Event::GoToMessage(buffer, message, buffer_action)
        }
        message_feed::Event::MarkAsRead => Event::MarkAsRead(kind),
        message_feed::Event::OpenUrl(url) => Event::OpenUrl(url),
        message_feed::Event::ImagePreview(image) => Event::ImagePreview(image),
        message_feed::Event::ExpandMessage(time, history_id) => {
            Event::ExpandMessage(time, history_id)
        }
        message_feed::Event::ContractMessage(time, history_id) => {
            Event::ContractMessage(time, history_id)
        }
    }
}

impl fmt::Display for Buffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Buffer::Empty => write!(f, "Empty"),
            Buffer::Channel(Channel { target, .. }) => write!(f, "{target}"),
            Buffer::Server(Server { server, .. }) => write!(f, "{server}"),
            Buffer::Query(Query { target, .. }) => write!(f, "{target}"),
            Buffer::FileTransfers(_) => write!(f, "File Transfers"),
            Buffer::Logs(_) => write!(f, "Logs"),
            Buffer::Highlights(_) => write!(f, "Highlights"),
            Buffer::ChannelDiscovery(_) => write!(f, "Channel Discovery"),
            Buffer::ChannelMonitor(_) => write!(f, "Channel Monitor"),
            Buffer::ConfigEditor(_) => write!(f, "Config Editor"),
            Buffer::Search(_) => write!(f, "Search"),
        }
    }
}
