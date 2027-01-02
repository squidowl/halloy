use std::collections::VecDeque;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{convert, slice};

use data::buffer::{
    BufferContextSnapshot, BuffersContext, BuffersContextSnapshot,
};
use data::client::{self, ClientsContext};
use data::config::buffer::{ScrollPosition, UsernameFormat};
use data::dashboard::{self, BufferAction};
use data::environment::{RELEASE_WEBSITE, WIKI_WEBSITE};
use data::history::filter::FilterChain;
use data::history::{self, model, storage};
use data::isupport::{self};
use data::message::source::Status;
use data::rate_limit::TokenPriority;
use data::target::{self, Target};
use data::{
    Config, Image, Notification, Server, User, Version, cache, command, config,
    environment, file_transfer, format, message, preview, server, server_icon,
    stream,
};
use hashbrown::{HashMap, HashSet, hash_map};
use iced::widget::pane_grid::{self, PaneGrid};
use iced::widget::{Space, center, container, stack, text};
use iced::{Length, Size, Task, Vector, Widget, clipboard, padding};
use itertools::Itertools;
use jiff::Timestamp;

use self::command_bar::CommandBar;
use self::modal::{reaction as reaction_modal, redaction as redaction_modal};
use self::pane::Pane;
use self::sidebar::Sidebar;
use self::theme_editor::ThemeEditor;
use crate::buffer::context_menu::ChannelsContext;
use crate::buffer::{self, Buffer, FocusDirection};
use crate::notification::{self, Notifications, toast};
use crate::widget::{
    Column, Element, Renderer, Row, context_menu, selectable_text, shortcut,
};
use crate::window::Window;
use crate::{
    Theme, event, filehost, open_url, platform_specific, theme, window,
};

mod command_bar;
pub mod modal;
pub mod pane;
pub mod sidebar;
mod theme_editor;

const FOCUS_HISTORY_LEN: usize = 8;
const SAVE_AFTER: Duration = Duration::from_secs(3);

pub struct Dashboard {
    panes: Panes,
    side_menu: Sidebar,
    models: model::Manager,
    last_changed: Option<Instant>,
    command_bar: Option<CommandBar>,
    command_bar_window: Option<window::Id>,
    file_transfers: file_transfer::Manager,
    theme_editor: Option<ThemeEditor>,
    previews: preview::Collection,
    previews_cache: Arc<cache::FileCache>,
    server_icons: server_icon::Manager,
    typing_animation: Option<buffer::typing::Animation>,
    http_client: Option<Arc<reqwest::Client>>,
    buffer_settings: dashboard::BufferSettings,
    pub filehost: filehost::Manager,
    reloading_config: bool,
    pending_navigation: Option<Arc<()>>,
}

#[derive(Debug)]
pub enum Message {
    Pane(window::Id, pane::Message),
    Sidebar(sidebar::Message),
    SelectedText(Vec<(RangeInclusive<f32>, String)>, clipboard::ClipboardKind),
    DashboardSaved(Result<(), data::dashboard::Error>),
    Task(command_bar::Message),
    Shortcut(shortcut::Command, bool),
    FileTransfer(file_transfer::task::Update),
    SendFileSelected(Server, User, Option<PathBuf>),
    CloseContextMenu(window::Id, bool),
    ThemeEditor(theme_editor::Message),
    ConfigReloaded(Result<Config, config::Error>),
    ConfigEditorReloaded(Result<Config, config::Error>),
    ServerIcon(server_icon::Message),
    LoadPreview((url::Url, Result<data::Preview, data::preview::LoadError>)),
    NewWindow(window::Id, Pane),
    Filehost(filehost::Message),
    ProceedWithFilehostUpload,
    CancelFilehostUpload,
    ConfigReloadComplete,
    Model(model::Message),
    Indexed,
}

#[derive(Debug)]
pub enum Event {
    ConfigReloaded(Result<Config, config::Error>),
    ReloadThemes,
    QuitServer(Server, Option<String>),
    IrcError(anyhow::Error),
    Exit,
    OpenUrl(String, bool),
    OpenAbout {
        version: String,
        commit: String,
        system_information: Option<iced::system::Information>,
    },
    OpenServer(String),
    ImagePreview(Image),
    ToggleFullscreen,
    Remove(Server),
    PromptBeforeFileUpload {
        upload_url: String,
        has_credentials: bool,
        window: window::Id,
    },
}

impl Dashboard {
    pub fn empty(
        main_window: &Window,
        config: &Config,
    ) -> (Self, Task<Message>) {
        let (main_panes, pane) =
            pane_grid::State::new(Pane::new(Buffer::Empty));

        let (sidebar, sidebar_task) = Sidebar::new(false);

        let dashboard = Dashboard {
            panes: Panes {
                main_window: main_window.id,
                main: main_panes,
                popout: HashMap::new(),
                focus: Focus {
                    window: main_window.id,
                    pane,
                },
                focus_history: VecDeque::new(),
            },
            side_menu: sidebar,
            models: model::Manager::default(),
            last_changed: None,
            command_bar: None,
            command_bar_window: None,
            file_transfers: file_transfer::Manager::default(),
            theme_editor: None,
            previews: preview::Collection::default(),
            previews_cache: Arc::new(preview_cache(&config.preview)),
            server_icons: server_icon::Manager::default(),
            typing_animation: None,
            http_client: http_client_from_config(config).map(Arc::new),
            buffer_settings: dashboard::BufferSettings::default(),
            filehost: filehost::Manager::new(),
            reloading_config: false,
            pending_navigation: None,
        };

        let sidebar_task = sidebar_task.map(Message::Sidebar);

        (dashboard, sidebar_task)
    }

    pub fn restore(
        mut dashboard: data::Dashboard,
        storage: &mut storage::Manager,
        config: &Config,
        main_window: &Window,
    ) -> (Self, Task<Message>) {
        if !config.pane.restore_on_launch {
            dashboard.pane = data::Pane::Empty;
            dashboard.popout_panes.clear();
            dashboard.focus_buffer = None;
        }

        Dashboard::from_data(dashboard, storage, config, main_window)
    }

    pub fn buffers_context(&self) -> &dyn BuffersContext {
        &self.panes
    }

    pub fn buffers_context_snapshot(&self) -> BuffersContextSnapshot {
        self.panes.buffers_context_snapshot()
    }

    pub fn get_focused(&self) -> Option<(window::Id, pane_grid::Pane, &Pane)> {
        self.panes.get_focused()
    }

    pub fn get_focused_mut(
        &mut self,
    ) -> Option<(window::Id, pane_grid::Pane, &mut Pane)> {
        self.panes.get_focused_mut()
    }

    pub fn update_channel_discoveries(
        &self,
        clients: &mut client::Map,
        server: &data::Server,
    ) {
        if self.panes.iter().any(|(_, _, pane)| {
            if let Some(data::Buffer::Internal(
                buffer::Internal::ChannelDiscovery(Some(pane_server)),
            )) = pane.buffer.data()
            {
                pane_server == *server
            } else {
                false
            }
        }) {
            Self::send_list_command_if_needed(server, clients);
        }
    }

    pub fn refresh_cache_limits(&mut self, config: &Config) {
        self.previews_cache = Arc::new(preview_cache(&config.preview));
    }

    pub fn reload_visible_previews(
        &mut self,
        clients: &client::Map,
        config: &Config,
    ) -> Task<Message> {
        Task::batch(
            self.visible_preview_urls_with_preview_clients(
                clients,
                &config.preview,
            )
            .into_iter()
            .map(|(url, client)| {
                Task::perform(
                    data::preview::load(
                        url.clone(),
                        client.clone(),
                        config.preview.clone(),
                        self.previews_cache.clone(),
                    ),
                    move |result| Message::LoadPreview((url.clone(), result)),
                )
            }),
        )
    }

    pub fn update(
        &mut self,
        message: Message,
        clients: &mut client::Map,
        controllers: &mut stream::Map,
        servers: &server::Map,
        storage: &mut storage::Manager,
        theme: &mut Theme,
        version: &Version,
        config: &Config,
        main_window: &Window,
        focused_window: &Option<iced::window::Id>,
    ) -> (Task<Message>, Option<Event>) {
        match message {
            Message::Pane(window, message) => {
                match message {
                    pane::Message::PaneClicked(pane) => {
                        return (self.focus_pane(window, pane), None);
                    }
                    pane::Message::PaneResized(pane_grid::ResizeEvent {
                        split,
                        ratio,
                    }) => {
                        // Pane grid interactions only enabled for main window panegrid
                        self.panes.main.resize(split, ratio);
                        self.last_changed = Some(Instant::now());
                    }
                    pane::Message::PaneDragged(
                        pane_grid::DragEvent::Dropped { pane, target },
                    ) => {
                        // Pane grid interactions only enabled for main window panegrid
                        self.panes.main.drop(pane, target);
                        self.last_changed = Some(Instant::now());
                    }
                    pane::Message::PaneDragged(_) => {}
                    pane::Message::ClosePane => {
                        return (
                            self.close_pane(
                                clients,
                                storage,
                                config,
                                self.panes.focus.window,
                                self.panes.focus.pane,
                            ),
                            None,
                        );
                    }
                    pane::Message::SplitPane(axis) => {
                        return (self.split_pane(axis), None);
                    }
                    pane::Message::Buffer(id, message) => {
                        let buffers_context_snapshot =
                            self.panes.buffers_context_snapshot();

                        if let Some(pane) = self.panes.get_mut(window, id) {
                            let (command, event) = pane.buffer.update(
                                message,
                                clients,
                                &buffers_context_snapshot,
                                focused_window,
                                &self.models,
                                storage,
                                &self.previews,
                                &mut self.file_transfers,
                                config,
                            );

                            let task = command.map(move |message| {
                                Message::Pane(
                                    window,
                                    pane::Message::Buffer(id, message),
                                )
                            });

                            let Some(event) = event else {
                                return (task, None);
                            };

                            let (buffer_task, buffer_event) = self
                                .handle_buffer_event(
                                    window,
                                    id,
                                    event,
                                    clients,
                                    controllers,
                                    storage,
                                    config,
                                    focused_window,
                                );

                            return (
                                Task::batch(vec![task, buffer_task]),
                                buffer_event,
                            );
                        }
                    }
                    pane::Message::ToggleShowUserList => {
                        if let Some((_, _, pane)) = self.panes.get_focused_mut()
                        {
                            if let Some(buffer) = pane.buffer.data() {
                                let settings = self.buffer_settings.entry(
                                    &buffer,
                                    Some(config.buffer.clone().into()),
                                );
                                settings.channel.nicklist.toggle_visibility();
                            }

                            self.last_changed = Some(Instant::now());
                            return (Task::none(), None);
                        }
                    }
                    pane::Message::ToggleShowTopic => {
                        if let Some((_, _, pane)) = self.panes.get_focused_mut()
                        {
                            if let Some(buffer) = pane.buffer.data() {
                                let settings = self.buffer_settings.entry(
                                    &buffer,
                                    Some(config.buffer.clone().into()),
                                );
                                settings
                                    .channel
                                    .topic_banner
                                    .toggle_visibility();
                            }

                            self.last_changed = Some(Instant::now());
                            return (Task::none(), None);
                        }
                    }
                    pane::Message::MaximizePane => self.maximize_pane(),
                    pane::Message::Popout => {
                        return (
                            self.popout_pane(clients, storage, config),
                            None,
                        );
                    }
                    pane::Message::Merge => {
                        return (
                            self.merge_pane(clients, storage, config),
                            None,
                        );
                    }
                    pane::Message::ScrollToBottom => {
                        let Focus { window, pane } = self.panes.focus;

                        if let Some(state) = self.panes.get_mut(window, pane) {
                            let task = state
                                .buffer
                                .scroll_to_end(storage, config)
                                .map(move |message| {
                                    Message::Pane(
                                        window,
                                        pane::Message::Buffer(pane, message),
                                    )
                                });

                            if config.buffer.mark_as_read.on_scroll_to_bottom
                                && let Some(kind) = state
                                    .buffer
                                    .data()
                                    .and_then(history::Kind::from_buffer)
                            {
                                storage.mark_as_read(kind);
                            }

                            return (task, None);
                        }
                    }
                    pane::Message::ScrollToBacklog => {
                        let Focus { window, pane } = self.panes.focus;

                        if let Some(state) = self.panes.get_mut(window, pane) {
                            let task = state
                                .buffer
                                .scroll_to_backlog(
                                    &self.models,
                                    storage,
                                    config,
                                    true,
                                )
                                .map(move |message| {
                                    Message::Pane(
                                        window,
                                        pane::Message::Buffer(pane, message),
                                    )
                                });

                            return (task, None);
                        }
                    }
                    pane::Message::MarkAsRead => {
                        if let Some((_, _, pane)) = self.panes.get_focused_mut()
                            && let Some(kind) = pane
                                .buffer
                                .data()
                                .and_then(history::Kind::from_buffer)
                        {
                            storage.mark_as_read(kind);
                        }
                    }
                    pane::Message::ClearBuffer => {
                        if let Some((_, _, pane)) = self.panes.get_focused_mut()
                            && let Some(kind) = pane
                                .buffer
                                .data()
                                .and_then(history::Kind::from_buffer)
                        {
                            storage.clear_model(kind);

                            return (Task::none(), None);
                        }
                    }
                    pane::Message::ContentResized(id, size) => {
                        if let Some(state) = self.panes.get_mut(window, id) {
                            state.size = size;
                            state.buffer.update_pane_size(
                                size,
                                &self.models,
                                storage,
                                config,
                            );
                        }
                    }
                    pane::Message::Modal(id, message) => {
                        let (task, buffer_event) = {
                            let buffers_context_snapshot =
                                self.panes.buffers_context_snapshot();

                            let Some(pane) = self.panes.get_mut(window, id)
                            else {
                                return (Task::none(), None);
                            };

                            let Some(event) = pane
                                .modal
                                .as_mut()
                                .and_then(|modal| modal.update(message))
                            else {
                                return (Task::none(), None);
                            };

                            match event {
                                modal::Event::ToggleReaction {
                                    msgid,
                                    text,
                                    unreact,
                                } => {
                                    pane.close_buffer_modal();

                                    let Some(buffer_message) = pane
                                        .buffer
                                        .reaction_message(msgid, text, unreact)
                                    else {
                                        return (self.refocus_pane(), None);
                                    };

                                    let (command, event) = pane.buffer.update(
                                        buffer_message,
                                        clients,
                                        &buffers_context_snapshot,
                                        focused_window,
                                        &self.models,
                                        storage,
                                        &self.previews,
                                        &mut self.file_transfers,
                                        config,
                                    );

                                    let task = self.refocus_pane().chain(
                                        command.map(move |message| {
                                            Message::Pane(
                                                window,
                                                pane::Message::Buffer(
                                                    id, message,
                                                ),
                                            )
                                        }),
                                    );

                                    (task, event)
                                }
                                modal::Event::RedactReason {
                                    msgid,
                                    reason,
                                } => {
                                    pane.close_buffer_modal();

                                    if let Some(buffer) = pane.buffer.upstream()
                                        && let Some(target) = buffer.target()
                                    {
                                        clients.send_from_buffer(
                                            buffer,
                                            command::Irc::Redact {
                                                target: target.to_string(),
                                                msgid: msgid.clone(),
                                                reason: if reason.is_empty() {
                                                    None
                                                } else {
                                                    Some(reason.clone())
                                                },
                                            },
                                            None,
                                            None,
                                            TokenPriority::User,
                                        );
                                    }

                                    (self.refocus_pane(), None)
                                }
                            }
                        };

                        let Some(event) = buffer_event else {
                            return (task, None);
                        };

                        let (buffer_task, buffer_event) = self
                            .handle_buffer_event(
                                window,
                                id,
                                event,
                                clients,
                                controllers,
                                storage,
                                config,
                                focused_window,
                            );

                        return (
                            Task::batch(vec![task, buffer_task]),
                            buffer_event,
                        );
                    }
                    pane::Message::CloseBufferModal(id) => {
                        if let Some(state) = self.panes.get_mut(window, id) {
                            state.close_buffer_modal();
                        }
                        return (self.refocus_pane(), None);
                    }
                }
            }
            Message::Sidebar(message) => {
                let (command, event) = self.side_menu.update(message);

                let Some(event) = event else {
                    return (command.map(Message::Sidebar), None);
                };

                let (event_task, events) = match event {
                    sidebar::Event::CloseAllQueries(server, queries) => (
                        self.leave_all_queries(
                            clients, storage, config, server, queries,
                        ),
                        None,
                    ),
                    sidebar::Event::QuitApplication => {
                        (Task::none(), Some(Event::Exit))
                    }
                    sidebar::Event::New(buffer) => (
                        self.open_buffer(
                            buffer,
                            BufferAction::NewPane,
                            clients,
                            storage,
                            config,
                        ),
                        None,
                    ),
                    sidebar::Event::Popout(buffer) => (
                        self.open_buffer(
                            buffer,
                            BufferAction::NewWindow,
                            clients,
                            storage,
                            config,
                        ),
                        None,
                    ),
                    sidebar::Event::Focus(window, pane) => {
                        (self.focus_pane(window, pane), None)
                    }
                    sidebar::Event::Replace(buffer) => (
                        self.open_buffer(
                            buffer,
                            BufferAction::ReplacePane,
                            clients,
                            storage,
                            config,
                        ),
                        None,
                    ),
                    sidebar::Event::Close(window, pane) => (
                        self.close_pane(clients, storage, config, window, pane),
                        None,
                    ),
                    sidebar::Event::Swap(window, pane) => {
                        (self.swap_pane_with_focus(window, pane), None)
                    }
                    sidebar::Event::Detach(buffer) => {
                        if let Some((server, target)) =
                            buffer.into_server_target()
                        {
                            (
                                self.leave_server_target(
                                    clients,
                                    storage,
                                    config,
                                    server,
                                    target,
                                    Some("detach".to_string()),
                                ),
                                None,
                            )
                        } else {
                            (Task::none(), None)
                        }
                    }
                    sidebar::Event::Join(buffer) => {
                        if let buffer::Upstream::Channel(server, channel) =
                            buffer
                        {
                            clients.join(&server, slice::from_ref(&channel));
                        }

                        (Task::none(), None)
                    }
                    sidebar::Event::Part(buffer) => {
                        if let buffer::Upstream::Channel(_, channel) = &buffer {
                            clients.send_from_buffer(
                                &buffer,
                                command::Irc::Part(
                                    channel.to_string(),
                                    config
                                        .buffer
                                        .commands
                                        .part
                                        .default_reason
                                        .clone(),
                                ),
                                None,
                                None,
                                TokenPriority::User,
                            );
                        }

                        (Task::none(), None)
                    }
                    sidebar::Event::Leave(buffer) => {
                        self.leave_buffer(clients, storage, config, buffer)
                    }
                    sidebar::Event::ToggleCommandBar => (
                        self.toggle_command_bar(
                            servers,
                            clients,
                            &closed_upstream_buffers(self, servers, clients),
                            version,
                            config,
                            theme,
                        ),
                        None,
                    ),
                    sidebar::Event::ReloadConfigFile => {
                        (self.save_config_editor_or_reload_config(), None)
                    }
                    sidebar::Event::OpenReleaseWebsite => {
                        let _ = open_url::open(RELEASE_WEBSITE);
                        (Task::none(), None)
                    }
                    sidebar::Event::ToggleThemeEditor => {
                        (self.toggle_theme_editor(main_window, config), None)
                    }
                    sidebar::Event::OpenDocumentation => {
                        let _ = open_url::open(WIKI_WEBSITE);
                        (Task::none(), None)
                    }
                    sidebar::Event::OpenAbout {
                        version,
                        commit,
                        system_information,
                    } => (
                        Task::none(),
                        Some(Event::OpenAbout {
                            version,
                            commit,
                            system_information,
                        }),
                    ),
                    sidebar::Event::MarkServerAsRead(server) => {
                        storage.mark_server_as_read(&server);

                        (Task::none(), None)
                    }
                    sidebar::Event::OpenChannelDiscovery(server) => {
                        Self::send_list_command_if_needed(&server, clients);

                        (
                            self.open_buffer(
                                buffer::Internal::ChannelDiscovery(Some(
                                    server,
                                ))
                                .into(),
                                config.actions.buffer.open_internal,
                                clients,
                                storage,
                                config,
                            ),
                            None,
                        )
                    }
                    sidebar::Event::MarkAsRead(buffer) => {
                        if let Some(kind) = history::Kind::from_buffer(buffer) {
                            storage.mark_as_read(kind);
                        }

                        (Task::none(), None)
                    }
                    sidebar::Event::Connect(server) => {
                        connect_server(server, controllers, servers);

                        (Task::none(), None)
                    }
                    sidebar::Event::DisableAutoconnect(server) => {
                        controllers.disable_autoconnect(&server);

                        (Task::none(), None)
                    }
                    sidebar::Event::Remove(server) => {
                        (Task::none(), Some(Event::Remove(server)))
                    }
                    sidebar::Event::ShowMutedBuffers(show_muted_buffers) => {
                        self.buffer_settings.show_muted = show_muted_buffers;
                        (Task::none(), None)
                    }
                };

                let window = main_window.id;

                return (
                    Task::batch(vec![
                        context_menu::close(convert::identity).map(
                            move |any_closed| {
                                Message::CloseContextMenu(window, any_closed)
                            },
                        ),
                        event_task,
                        command.map(Message::Sidebar),
                    ]),
                    events,
                );
            }
            Message::SelectedText(contents, clipboard_kind) => {
                let mut last_y_range: Option<RangeInclusive<f32>> = None;
                let contents = contents.into_iter().fold(
                    String::new(),
                    |acc, (y_range, content)| {
                        let content = if let Some(last_y_range) = &last_y_range
                        {
                            // If the widget's y ranges do not overlap, then add
                            // a new line before appending the selected content.
                            let new_line = if y_range.start()
                                < last_y_range.end()
                                && last_y_range.start() < y_range.end()
                            {
                                ""
                            } else {
                                "\n"
                            };

                            format!("{acc}{new_line}{content}")
                        } else {
                            content
                        };

                        last_y_range = Some(y_range);

                        content
                    },
                );

                if !contents.is_empty() {
                    return (
                        match clipboard_kind {
                            clipboard::ClipboardKind::Standard => {
                                clipboard::write(contents)
                            }
                            clipboard::ClipboardKind::Primary => {
                                clipboard::write_primary(contents)
                            }
                        }
                        .discard(),
                        None,
                    );
                }
            }
            Message::DashboardSaved(Ok(())) => {
                log::debug!("dashboard saved");
            }
            Message::DashboardSaved(Err(error)) => {
                log::warn!("error saving dashboard: {error}");
            }
            Message::Task(message) => {
                let Some(command_bar) = &mut self.command_bar else {
                    return (Task::none(), None);
                };

                match command_bar.update(message) {
                    Some(command_bar::Event::ThemePreview(preview)) => {
                        match preview {
                            Some(preview) => *theme = theme.preview(preview),
                            None => *theme = theme.selected(),
                        }
                    }
                    Some(command_bar::Event::Command(command)) => {
                        let (command, event) = self.handle_command_bar_command(
                            command,
                            clients,
                            controllers,
                            servers,
                            storage,
                            theme,
                            config,
                            main_window,
                        );

                        return (
                            Task::batch(vec![
                                command,
                                self.toggle_command_bar(
                                    servers,
                                    clients,
                                    &closed_upstream_buffers(
                                        self, servers, clients,
                                    ),
                                    version,
                                    config,
                                    theme,
                                ),
                            ]),
                            event,
                        );
                    }
                    Some(command_bar::Event::Unfocused) => {
                        return (
                            self.toggle_command_bar(
                                servers,
                                clients,
                                &closed_upstream_buffers(
                                    self, servers, clients,
                                ),
                                version,
                                config,
                                theme,
                            ),
                            None,
                        );
                    }
                    None => {}
                }
            }
            Message::Shortcut(shortcut, repeat) => {
                use shortcut::Command::*;

                // Only works on main window / pane_grid
                let mut move_focus = |direction: pane_grid::Direction| {
                    let Focus { window, pane } = self.panes.focus;

                    if window == self.main_window()
                        && let Some(adjacent) =
                            self.panes.main.adjacent(pane, direction)
                    {
                        return self.focus_pane(window, adjacent);
                    }

                    Task::none()
                };

                match shortcut {
                    MoveUp => {
                        return (move_focus(pane_grid::Direction::Up), None);
                    }
                    MoveDown => {
                        return (move_focus(pane_grid::Direction::Down), None);
                    }
                    MoveLeft => {
                        return (move_focus(pane_grid::Direction::Left), None);
                    }
                    MoveRight => {
                        return (move_focus(pane_grid::Direction::Right), None);
                    }
                    NewHorizontalBuffer => {
                        return (
                            self.new_pane(pane_grid::Axis::Horizontal),
                            None,
                        );
                    }
                    NewVerticalBuffer => {
                        return (
                            self.new_pane(pane_grid::Axis::Vertical),
                            None,
                        );
                    }
                    CloseBuffer => {
                        let Focus { window, pane } = self.panes.focus;

                        return (
                            self.close_pane(
                                clients, storage, config, window, pane,
                            ),
                            None,
                        );
                    }
                    MaximizeBuffer => {
                        let Focus { window, pane } = self.panes.focus;
                        // Only main window has >1 pane to maximize
                        if window == self.main_window() {
                            self.panes.main.maximize(pane);
                        }
                    }
                    RestoreBuffer => {
                        self.panes.main.restore();
                    }
                    CycleNextBuffer => {
                        let cycle_buffers = self.side_menu.visible_buffers(
                            servers,
                            clients,
                            &self.models,
                            &self.panes,
                            config,
                            self.buffer_settings.show_muted,
                            config.actions.sidebar.cycle.include_collapsed(),
                        );

                        let open_buffers = open_buffers(self);

                        if let Some((_, _, state)) =
                            self.panes.get_focused_mut()
                            && let Some(buffer) = cycle_next_buffer(
                                state.buffer.data().as_ref(),
                                cycle_buffers,
                                &open_buffers,
                            )
                        {
                            return (
                                self.open_buffer(
                                    buffer,
                                    BufferAction::ReplacePane,
                                    clients,
                                    storage,
                                    config,
                                ),
                                None,
                            );
                        }
                    }
                    CyclePreviousBuffer => {
                        let cycle_buffers = self.side_menu.visible_buffers(
                            servers,
                            clients,
                            &self.models,
                            &self.panes,
                            config,
                            self.buffer_settings.show_muted,
                            config.actions.sidebar.cycle.include_collapsed(),
                        );

                        let open_buffers = open_buffers(self);

                        if let Some((_, _, state)) =
                            self.panes.get_focused_mut()
                            && let Some(buffer) = cycle_previous_buffer(
                                state.buffer.data().as_ref(),
                                cycle_buffers,
                                &open_buffers,
                            )
                        {
                            return (
                                self.open_buffer(
                                    buffer,
                                    BufferAction::ReplacePane,
                                    clients,
                                    storage,
                                    config,
                                ),
                                None,
                            );
                        }
                    }
                    LeaveBuffer => {
                        if let Some((_, _, state)) =
                            self.panes.get_focused_mut()
                            && let Some(buffer) =
                                state.buffer.upstream().cloned()
                        {
                            return self.leave_buffer(
                                clients, storage, config, buffer,
                            );
                        }
                    }
                    ToggleNicklist => {
                        if let Some((_, _, pane)) = self.panes.get_focused_mut()
                        {
                            if let Some(buffer) = pane.buffer.data() {
                                let settings = self.buffer_settings.entry(
                                    &buffer,
                                    Some(config.buffer.clone().into()),
                                );
                                settings.channel.nicklist.toggle_visibility();
                            }

                            self.last_changed = Some(Instant::now());
                            return (Task::none(), None);
                        }
                    }
                    ToggleTopic => {
                        if let Some((_, _, pane)) = self.panes.get_focused_mut()
                        {
                            if let Some(buffer) = pane.buffer.data() {
                                let settings = self.buffer_settings.entry(
                                    &buffer,
                                    Some(config.buffer.clone().into()),
                                );
                                settings
                                    .channel
                                    .topic_banner
                                    .toggle_visibility();
                            }

                            self.last_changed = Some(Instant::now());
                            return (Task::none(), None);
                        }
                    }
                    ToggleSidebar => {
                        self.toggle_sidebar();
                    }
                    CommandBar => {
                        return (
                            self.toggle_command_bar(
                                servers,
                                clients,
                                &closed_upstream_buffers(
                                    self, servers, clients,
                                ),
                                version,
                                config,
                                theme,
                            ),
                            None,
                        );
                    }
                    ReloadConfiguration => {
                        return (
                            self.save_config_editor_or_reload_config(),
                            None,
                        );
                    }
                    FileTransfers => {
                        if config.file_transfer.enabled {
                            return (
                                self.toggle_internal_buffer(
                                    clients,
                                    storage,
                                    config,
                                    buffer::Internal::FileTransfers,
                                ),
                                None,
                            );
                        }
                    }
                    Logs => {
                        return (
                            self.toggle_internal_buffer(
                                clients,
                                storage,
                                config,
                                buffer::Internal::Logs,
                            ),
                            None,
                        );
                    }
                    ThemeEditor => {
                        return (
                            self.toggle_theme_editor(main_window, config),
                            None,
                        );
                    }
                    Highlights => {
                        return (
                            self.toggle_internal_buffer(
                                clients,
                                storage,
                                config,
                                buffer::Internal::Highlights,
                            ),
                            None,
                        );
                    }
                    Search => {
                        return (
                            self.toggle_internal_buffer(
                                clients,
                                storage,
                                config,
                                buffer::Internal::Search(None),
                            ),
                            None,
                        );
                    }
                    ChannelMonitor => {
                        return (
                            self.toggle_internal_buffer(
                                clients,
                                storage,
                                config,
                                buffer::Internal::ChannelMonitor,
                            ),
                            None,
                        );
                    }
                    ToggleFullscreen => {
                        return (
                            window::toggle_fullscreen(),
                            Some(Event::ToggleFullscreen),
                        );
                    }
                    QuitApplication => {
                        return (Task::none(), Some(Event::Exit));
                    }
                    ScrollUpPage => {
                        return (
                            self.panes.get_focused_mut().map_or_else(
                                Task::none,
                                |(window, pane, state)| {
                                    state.buffer.scroll_up_page().map(
                                        move |message| {
                                            Message::Pane(
                                                window,
                                                pane::Message::Buffer(
                                                    pane, message,
                                                ),
                                            )
                                        },
                                    )
                                },
                            ),
                            None,
                        );
                    }
                    ScrollDownPage => {
                        return (
                            self.panes.get_focused_mut().map_or_else(
                                Task::none,
                                |(window, pane, state)| {
                                    state.buffer.scroll_down_page().map(
                                        move |message| {
                                            Message::Pane(
                                                window,
                                                pane::Message::Buffer(
                                                    pane, message,
                                                ),
                                            )
                                        },
                                    )
                                },
                            ),
                            None,
                        );
                    }
                    ScrollToTop => {
                        if config.buffer.chathistory.infinite_scroll
                            && let Some((_, _, state)) =
                                self.panes.get_focused()
                            && let Some(buffer) = state.buffer.data()
                            && let Some(upstream) = buffer.upstream()
                            && let Some(target) = upstream.target()
                        {
                            clients.request_older_chathistory(
                                upstream.as_server(),
                                target,
                                TokenPriority::User,
                                storage,
                            );
                        }

                        return (
                            self.panes.get_focused_mut().map_or_else(
                                Task::none,
                                |(window, id, pane)| {
                                    pane.buffer
                                        .scroll_to_start(storage, config)
                                        .map(move |message| {
                                            Message::Pane(
                                                window,
                                                pane::Message::Buffer(
                                                    id, message,
                                                ),
                                            )
                                        })
                                },
                            ),
                            None,
                        );
                    }
                    ScrollToBottom => {
                        let task = self.panes.get_focused_mut().map_or_else(
                            Task::none,
                            |(window, pane, state)| {
                                let task = state
                                    .buffer
                                    .scroll_to_end(storage, config)
                                    .map(move |message| {
                                        Message::Pane(
                                            window,
                                            pane::Message::Buffer(
                                                pane, message,
                                            ),
                                        )
                                    });

                                if config
                                    .buffer
                                    .mark_as_read
                                    .on_scroll_to_bottom
                                    && let Some(kind) = state
                                        .buffer
                                        .data()
                                        .and_then(history::Kind::from_buffer)
                                {
                                    storage.mark_as_read(kind);
                                }

                                task
                            },
                        );

                        return (task, None);
                    }
                    ScrollToBacklog => {
                        let task = self.panes.get_focused_mut().map_or_else(
                            Task::none,
                            |(window, pane, state)| {
                                state
                                    .buffer
                                    .scroll_to_backlog(
                                        &self.models,
                                        storage,
                                        config,
                                        true,
                                    )
                                    .map(move |message| {
                                        Message::Pane(
                                            window,
                                            pane::Message::Buffer(
                                                pane, message,
                                            ),
                                        )
                                    })
                            },
                        );

                        return (task, None);
                    }
                    CycleNextUnreadBuffer => {
                        let cycle_buffers =
                            self.side_menu.visible_buffers_with_has_unread(
                                servers,
                                clients,
                                &self.models,
                                &self.panes,
                                config,
                                self.buffer_settings.show_muted,
                                config
                                    .actions
                                    .sidebar
                                    .cycle
                                    .include_collapsed(),
                            );

                        let open_buffers = open_buffers(self);

                        if let Some((_, _, state)) =
                            self.panes.get_focused_mut()
                            && let Some(buffer) = cycle_next_unread_buffer(
                                state.buffer.data().as_ref(),
                                cycle_buffers,
                                &open_buffers,
                            )
                        {
                            return (
                                self.open_buffer(
                                    buffer.clone(),
                                    BufferAction::ReplacePane,
                                    clients,
                                    storage,
                                    config,
                                ),
                                None,
                            );
                        }
                    }
                    CyclePreviousUnreadBuffer => {
                        let cycle_buffers =
                            self.side_menu.visible_buffers_with_has_unread(
                                servers,
                                clients,
                                &self.models,
                                &self.panes,
                                config,
                                self.buffer_settings.show_muted,
                                config
                                    .actions
                                    .sidebar
                                    .cycle
                                    .include_collapsed(),
                            );

                        let open_buffers = open_buffers(self);

                        if let Some((_, _, state)) =
                            self.panes.get_focused_mut()
                            && let Some(buffer) = cycle_previous_unread_buffer(
                                state.buffer.data().as_ref(),
                                cycle_buffers,
                                &open_buffers,
                            )
                        {
                            return (
                                self.open_buffer(
                                    buffer.clone(),
                                    BufferAction::ReplacePane,
                                    clients,
                                    storage,
                                    config,
                                ),
                                None,
                            );
                        }
                    }
                    MarkAsRead => {
                        if let Some((_, _, pane)) = self.panes.get_focused_mut()
                            && let Some(kind) = pane
                                .buffer
                                .data()
                                .and_then(history::Kind::from_buffer)
                        {
                            storage.mark_as_read(kind);
                        }
                    }
                    ConfigEditorSave => {
                        if let Some(task) = self.save_config_editor(true) {
                            return (task, None);
                        }
                    }
                    OpenConfigEditor => {
                        return (
                            self.toggle_internal_buffer(
                                clients,
                                storage,
                                config,
                                buffer::Internal::ConfigEditor,
                            ),
                            None,
                        );
                    }
                    OpenConfigFile => {
                        let _ = open_url::open(Config::path());
                    }
                    ShowMutedBuffers => {
                        self.buffer_settings.show_muted = true;
                    }
                    HideMutedBuffers => {
                        self.buffer_settings.show_muted = false;
                    }
                    FocusUp | FocusDown | FocusLeft | FocusRight => {
                        if let Some((window, pane, state)) =
                            self.panes.get_focused()
                        {
                            let direction = match shortcut {
                                FocusUp => FocusDirection::Up,
                                FocusDown => FocusDirection::Down,
                                FocusLeft => FocusDirection::Left,
                                FocusRight => FocusDirection::Right,
                                _ => unreachable!(),
                            };

                            if let Some(message) = state
                                .buffer
                                .focus_navigate_message(direction, repeat)
                            {
                                return (
                                    Task::done(message).map(move |message| {
                                        Message::Pane(
                                            window,
                                            pane::Message::Buffer(
                                                pane, message,
                                            ),
                                        )
                                    }),
                                    None,
                                );
                            }
                        }
                    }
                }
            }
            Message::FileTransfer(update) => {
                self.file_transfers.update(update, config);
            }
            Message::SendFileSelected(server, to, path) => {
                if let Some(server_handle) = clients.get_server_handle(&server)
                {
                    let query = target::Query::from(&to);

                    if let Some(path) = path
                        && let Some(event) = self.file_transfers.send(
                            file_transfer::SendRequest {
                                to,
                                path,
                                server: server.clone(),
                                server_handle: server_handle.clone(),
                            },
                            config,
                        )
                    {
                        return (
                            self.handle_file_transfer_event(
                                &server,
                                &query,
                                event,
                                clients,
                                storage,
                                config,
                                focused_window,
                            ),
                            None,
                        );
                    }
                }
            }
            Message::CloseContextMenu(window, any_closed) => {
                if !any_closed {
                    if let Some((window, pane, state)) = self.get_focused_mut()
                    {
                        if state.buffer.in_focus_mode()
                            && let Some(msg) =
                                state.buffer.exit_focus_mode_message()
                        {
                            return (
                                Task::done(Message::Pane(
                                    window,
                                    pane::Message::Buffer(pane, msg),
                                )),
                                None,
                            );
                        }
                        if state.buffer.close_picker() {
                            return (Task::none(), None);
                        // We only want to call clear_draft_reply if
                        // close_picker does not return true.
                        } else if state
                            .buffer
                            .clear_draft_reply(storage, config)
                        {
                            return (Task::none(), None);
                        }
                    }

                    if self.is_pane_maximized() && window == self.main_window()
                    {
                        self.panes.main.restore();
                    }
                }
            }
            Message::ThemeEditor(message) => {
                let mut tasks = vec![];
                let mut event = None;

                if let Some(editor) = self.theme_editor.as_mut() {
                    let (editor_task, editor_event) =
                        editor.update(message, theme);

                    tasks.push(editor_task.map(Message::ThemeEditor));

                    match editor_event {
                        Some(theme_editor::Event::Close) => {
                            tasks.push(self.close_theme_editor());
                        }
                        Some(theme_editor::Event::ReloadThemes) => {
                            event = Some(Event::ReloadThemes);
                        }
                        None => (),
                    }
                }

                return (Task::batch(tasks), event);
            }
            Message::ConfigReloaded(config_result) => {
                for (_, _, state) in self.panes.iter_mut() {
                    if let Buffer::ConfigEditor(editor) = &mut state.buffer {
                        editor.config_reloaded(config_result.as_ref().err());
                    }
                }

                return (
                    Task::none(),
                    Some(Event::ConfigReloaded(config_result)),
                );
            }
            Message::ConfigEditorReloaded(config_result) => {
                for (_, _, state) in self.panes.iter_mut() {
                    if let Buffer::ConfigEditor(editor) = &mut state.buffer {
                        editor.config_reloaded(config_result.as_ref().err());
                    }
                }

                // Errors are surfaced within the config editor instead of
                // the reload error modal.
                if config_result.is_ok() {
                    return (
                        Task::none(),
                        Some(Event::ConfigReloaded(config_result)),
                    );
                } else {
                    self.reloading_config = false;
                }
            }
            Message::LoadPreview((url, Ok(preview))) => {
                log::trace!("Preview loaded for {url}");
                if let hash_map::Entry::Occupied(mut entry) =
                    self.previews.entry(url)
                {
                    *entry.get_mut() = preview::State::Loaded(preview);
                }
            }
            Message::ServerIcon(message) => {
                self.server_icons.update(message);
            }
            Message::LoadPreview((url, Err(error))) => {
                if matches!(error, preview::LoadError::Disabled) {
                    log::trace!("Failed to load preview for {url}: {error}");
                } else {
                    log::debug!("Failed to load preview for {url}: {error}");
                }
                if self.previews.contains_key(&url) {
                    self.previews.insert(url, preview::State::Error(error));
                }
            }
            Message::NewWindow(window, pane) => {
                let (state, pane) = pane_grid::State::new(pane);
                self.panes.popout.insert(window, state);

                return (self.focus_pane(window, pane), None);
            }
            Message::Filehost(message) => {
                return self.handle_filehost_message(
                    message,
                    clients,
                    storage,
                    config,
                    focused_window,
                );
            }
            Message::ProceedWithFilehostUpload => {
                let task = self
                    .filehost
                    .proceed(clients, self.http_client.clone(), &config.proxy)
                    .map(Message::Filehost);
                return (task, None);
            }
            Message::CancelFilehostUpload => {
                let task = self.filehost.cancel().map(Message::Filehost);
                return (task, None);
            }
            Message::ConfigReloadComplete => {
                self.reloading_config = false;
            }
            Message::Indexed => {
                let tasks = self
                    .panes
                    .iter_mut()
                    .filter_map(|(window, pane, state)| {
                        let Buffer::Search(search) = &mut state.buffer else {
                            return None;
                        };
                        Some(search.indexed(storage).map(move |message| {
                            Message::Pane(
                                window,
                                pane::Message::Buffer(
                                    pane,
                                    buffer::Message::Search(message),
                                ),
                            )
                        }))
                    })
                    .collect::<Vec<_>>();

                return (Task::batch(tasks), None);
            }
            Message::Model(message) => {
                let event = self
                    .models
                    .update(message, &config.buffer.server_messages.condense);

                match event {
                    Some(model::Event::Opened(kind)) => {
                        if let Some((window, pane, state)) =
                            self.panes.get_mut_by_history_kind(&kind)
                        {
                            // TODO: Look in storage to generate a reply preview
                            // if it's not available in the model.
                            if let Some(draft_reply) =
                                state.buffer.get_draft_reply()
                                && let Some(reply_preview) =
                                    self.models.generate_reply_preview(
                                        &kind,
                                        &draft_reply.id,
                                        &draft_reply.time,
                                    )
                            {
                                state.buffer.set_reply_preview(reply_preview);
                            }

                            if matches!(
                                config.buffer.scroll_position_on_open,
                                ScrollPosition::OldestUnread
                            ) {
                                return (
                                    state
                                        .buffer
                                        .scroll_to_backlog(
                                            &self.models,
                                            storage,
                                            config,
                                            false,
                                        )
                                        .map(move |message| {
                                            Message::Pane(
                                                window,
                                                pane::Message::Buffer(
                                                    pane, message,
                                                ),
                                            )
                                        }),
                                    None,
                                );
                            }
                        }
                    }
                    Some(model::Event::GoToMessage(navigation))
                        if navigation.token.strong_count() != 0 =>
                    {
                        self.pending_navigation = None;
                        return (
                            self.go_to_message(
                                navigation, clients, storage, config,
                            ),
                            None,
                        );
                    }
                    Some(model::Event::GoToMessage(_)) | None => (),
                }
            }
        }

        (Task::none(), None)
    }

    pub fn view_window<'a>(
        &'a self,
        window: window::Id,
        servers: &'a server::Map,
        clients: &'a client::Map,
        version: &'a Version,
        filter_chain: FilterChain,
        config: &'a Config,
        theme: &'a Theme,
        is_focused_window: bool,
    ) -> impl Widget<Message, Theme, Renderer> + 'a {
        if let Some(state) = self.panes.popout.get(&window) {
            let pane_gap = config.pane.gap.outer;
            let top_padding =
                platform_specific::popped_out_window_padding(config) + pane_gap;
            let padding = padding::all(pane_gap).top(top_padding as f32);

            let content = container(
                PaneGrid::new(state, |id, pane, _maximized| {
                    let is_focused_pane =
                        self.panes.focus == Focus { window, pane: id };
                    let buffer = pane.buffer.data();
                    let settings = buffer
                        .as_ref()
                        .and_then(|b| self.buffer_settings.get(b));

                    pane.view(
                        id,
                        1,
                        false,
                        self.typing_animation.as_ref(),
                        clients,
                        &self.file_transfers,
                        &self.models,
                        &self.previews,
                        &self.side_menu,
                        filter_chain,
                        config,
                        theme,
                        settings,
                        is_focused_pane,
                        is_focused_window,
                        window != self.main_window(),
                        self,
                    )
                })
                .spacing(config.pane.gap.inner)
                .on_click(pane::Message::PaneClicked),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(padding);

            let base = content
                .boxed()
                .map(move |message| Message::Pane(window, message));
            let base = self.with_command_bar_overlay(
                base.boxed(),
                window,
                servers,
                clients,
                version,
                config,
            );

            return self.with_keyboard_shortcuts(base, config);
        } else if let Some(editor) = self.theme_editor.as_ref()
            && editor.window == window
        {
            return editor
                .view(config, theme)
                .map(Message::ThemeEditor)
                .boxed();
        }

        Space::new().boxed()
    }

    pub fn view<'a>(
        &'a self,
        servers: &'a server::Map,
        clients: &'a client::Map,
        version: &'a Version,
        filter_chain: FilterChain,
        config: &'a Config,
        theme: &'a Theme,
        is_focused_window: bool,
    ) -> impl Widget<Message, Theme, Renderer> + 'a {
        let pane_grid: Element<_> =
            PaneGrid::new(&self.panes.main, |id, pane, maximized| {
                let is_focused_pane = self.panes.focus
                    == Focus {
                        window: self.main_window(),
                        pane: id,
                    };
                let panes = self.panes.main.panes.len();
                let buffer = pane.buffer.data();
                let settings =
                    buffer.as_ref().and_then(|b| self.buffer_settings.get(b));

                pane.view(
                    id,
                    panes,
                    maximized,
                    self.typing_animation.as_ref(),
                    clients,
                    &self.file_transfers,
                    &self.models,
                    &self.previews,
                    &self.side_menu,
                    filter_chain,
                    config,
                    theme,
                    settings,
                    is_focused_pane,
                    is_focused_window,
                    false,
                    self,
                )
            })
            .on_click(pane::Message::PaneClicked)
            .on_resize(6, pane::Message::PaneResized)
            .on_drag(pane::Message::PaneDragged)
            .spacing(config.pane.gap.inner)
            .boxed();

        let pane_padding = match config.sidebar.position {
            data::config::sidebar::Position::Left => {
                padding::all(config.pane.gap.outer).left(config.pane.gap.inner)
            }
            data::config::sidebar::Position::Top => {
                padding::all(config.pane.gap.outer).top(config.pane.gap.inner)
            }
            data::config::sidebar::Position::Right => {
                padding::all(config.pane.gap.outer).right(config.pane.gap.inner)
            }
            data::config::sidebar::Position::Bottom => {
                padding::all(config.pane.gap.outer)
                    .bottom(config.pane.gap.inner)
            }
        };

        let pane_grid =
            container(pane_grid.map(move |message| {
                Message::Pane(self.main_window(), message)
            }))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(pane_padding);

        let side_menu = self
            .side_menu
            .view(
                servers,
                clients,
                &self.models,
                &self.panes,
                &self.server_icons,
                config,
                &self.file_transfers,
                version,
                theme,
                self.buffer_settings.show_muted,
                self.typing_animation.as_ref(),
                is_focused_window,
            )
            .map(|e| e.map(Message::Sidebar).boxed());

        let content = match config.sidebar.position {
            data::config::sidebar::Position::Left
            | data::config::sidebar::Position::Top => {
                vec![
                    side_menu.unwrap_or_else(|| Space::new().boxed()),
                    pane_grid.boxed(),
                ]
            }
            data::config::sidebar::Position::Right
            | data::config::sidebar::Position::Bottom => {
                vec![
                    pane_grid.boxed(),
                    side_menu.unwrap_or_else(|| Space::new().boxed()).boxed(),
                ]
            }
        };

        let base: Element<Message> = if config.sidebar.position.is_horizontal()
        {
            Column::with_children(content)
                .width(Length::Fill)
                .height(Length::Fill)
                .boxed()
        } else {
            Row::with_children(content)
                .width(Length::Fill)
                .height(Length::Fill)
                .boxed()
        };

        let base = self.with_command_bar_overlay(
            base,
            self.main_window(),
            servers,
            clients,
            version,
            config,
        );

        self.with_keyboard_shortcuts(base, config)
    }

    fn with_command_bar_overlay<'a>(
        &'a self,
        base: Element<'a, Message>,
        window: window::Id,
        servers: &'a server::Map,
        clients: &'a client::Map,
        version: &'a Version,
        config: &'a Config,
    ) -> Element<'a, Message> {
        let command_bar = self
            .command_bar
            .as_ref()
            .filter(|_| self.command_bar_window == Some(window))
            .map(|command_bar| {
                container(
                    command_bar
                        .view(
                            servers,
                            clients,
                            &all_upstream_buffers(
                                servers,
                                clients,
                                &self.models,
                            ),
                            self.panes.focus,
                            self.buffer_resize_action(),
                            version,
                            config,
                            self.main_window(),
                            self.buffer_settings.show_muted,
                        )
                        .map(Message::Task),
                )
                .padding(10.0)
                .width(Length::Fill)
                .align_x(iced::Alignment::Center)
                .boxed()
            });

        let base = crate::widget::modal::top(
            base,
            command_bar,
            || Message::Task(command_bar::Message::Unfocused),
            0.7,
        );

        let focused_target_info = self
            .panes
            .get(self.panes.focus.window, self.panes.focus.pane)
            .and_then(|pane| {
                let target = pane.buffer.target()?;
                let server = pane.buffer.server()?;
                Some((target, server))
            });

        if self.filehost.file_being_hovered {
            let (overlay_text, is_error) = if !config.filehost.file_drop() {
                (String::from("File drop is disabled here"), true)
            } else if let Some((target, server)) = focused_target_info {
                (format!("Drop to upload file to {target} @ {server}"), false)
            } else {
                (String::from("Upload is not valid here"), true)
            };

            let text_style: fn(&Theme) -> iced::widget::text::Style =
                if is_error {
                    theme::text::error
                } else {
                    theme::text::primary
                };

            stack![
                base,
                container(
                    center(
                        container(text(overlay_text).style(text_style))
                            .style(theme::container::tooltip)
                            .padding(8),
                    )
                    .width(Length::Fill)
                    .height(Length::Fill),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .style(theme::container::transparent_overlay),
            ]
            .boxed()
        } else {
            // Wrap in stack so iced can track base properly
            stack![base].boxed()
        }
    }

    fn with_keyboard_shortcuts<'a>(
        &'a self,
        base: Element<'a, Message>,
        config: &'a Config,
    ) -> Element<'a, Message> {
        shortcut(base, config.keyboard.shortcuts(), Message::Shortcut).boxed()
    }

    pub fn handle_buffer_event(
        &mut self,
        window: window::Id,
        id: pane_grid::Pane,
        event: buffer::Event,
        clients: &mut client::Map,
        controllers: &mut stream::Map,
        storage: &mut storage::Manager,
        config: &Config,
        focused_window: &Option<iced::window::Id>,
    ) -> (Task<Message>, Option<Event>) {
        let Some(pane) = self.panes.get_mut(window, id) else {
            return (Task::none(), None);
        };

        match event {
            buffer::Event::OpenInternalBuffer(buffer) => {
                // If opening channel discovery with a server, send LIST command if needed
                if let buffer::Internal::ChannelDiscovery(Some(server)) =
                    &buffer
                {
                    Self::send_list_command_if_needed(server, clients);
                }

                return (
                    self.open_buffer(
                        data::Buffer::Internal(buffer),
                        config.actions.buffer.open_internal,
                        clients,
                        storage,
                        config,
                    ),
                    None,
                );
            }
            buffer::Event::ContextMenu(event) => {
                let mut tasks = if matches!(
                    event,
                    buffer::context_menu::Event::LoadUserAvatar(..)
                ) {
                    vec![]
                } else {
                    vec![context_menu::close(convert::identity).map(
                        move |any_closed| {
                            Message::CloseContextMenu(window, any_closed)
                        },
                    )]
                };

                let event = match event {
                    buffer::context_menu::Event::LoadUserAvatar(
                        server,
                        url,
                    ) => {
                        let client = if clients
                            .get_server_proxy_config(&server)
                            .is_some()
                        {
                            clients.get_server_http_client(&server)
                        } else {
                            self.http_client.clone()
                        };

                        if let Some(client) = client
                            && !self.previews.contains_key(&url)
                        {
                            self.previews
                                .insert(url.clone(), preview::State::Loading);
                            tasks.push(Task::perform(
                                data::preview::load_avatar(
                                    url.clone(),
                                    client,
                                    config.metadata.avatar.clone(),
                                    config.preview.clone(),
                                    self.previews_cache.clone(),
                                ),
                                move |result| {
                                    Message::LoadPreview((url.clone(), result))
                                },
                            ));
                        }

                        None
                    }
                    buffer::context_menu::Event::CopyText(text) => {
                        tasks.push(clipboard::write(text).discard());
                        None
                    }
                    buffer::context_menu::Event::OpenUrl(url) => {
                        Some(Event::OpenUrl(
                            url,
                            config.buffer.url.prompt_before_open,
                        ))
                    }
                    buffer::context_menu::Event::HidePreview(
                        origin,
                        history_id,
                        time,
                        url,
                    ) => {
                        let kind = origin.or_else(|| {
                            pane.buffer
                                .data()
                                .and_then(history::Kind::from_buffer)
                        });
                        let parsed = url::Url::parse(&url).ok();

                        if let (Some(kind), Some(url)) = (kind, parsed) {
                            let history_update = storage::Update::HidePreview(
                                kind, history_id, time, url,
                            );

                            storage.write(
                                vec![history_update],
                                clients,
                                &self.panes,
                                focused_window,
                                config,
                            );
                        }

                        None
                    }
                    buffer::context_menu::Event::ShowPreview(
                        origin,
                        history_id,
                        time,
                        url,
                    ) => {
                        let kind = origin.or_else(|| {
                            pane.buffer
                                .data()
                                .and_then(history::Kind::from_buffer)
                        });
                        let parsed = url::Url::parse(&url).ok();

                        if let (Some(kind), Some(url)) = (kind, parsed) {
                            let history_update = storage::Update::ShowPreview(
                                kind, history_id, time, url,
                            );

                            storage.write(
                                vec![history_update],
                                clients,
                                &self.panes,
                                focused_window,
                                config,
                            );
                        }

                        None
                    }
                    buffer::context_menu::Event::ToggleAccessLevel(
                        server,
                        channel,
                        nick,
                        mode,
                    ) => {
                        let buffer = buffer::Upstream::Channel(
                            server.clone(),
                            channel.clone(),
                        );

                        clients.send_from_buffer(
                            &buffer,
                            command::Irc::Mode(
                                channel.to_string(),
                                Some(mode),
                                Some(vec![nick.to_string()]),
                            ),
                            None,
                            None,
                            TokenPriority::User,
                        );

                        None
                    }
                    buffer::context_menu::Event::SendWhois(server, nick) => {
                        let buffer =
                            pane.buffer.upstream().cloned().unwrap_or_else(
                                || buffer::Upstream::Server(server.clone()),
                            );

                        clients.send_from_buffer(
                            &buffer,
                            command::Irc::Whois(None, nick.to_string()),
                            None,
                            None,
                            TokenPriority::User,
                        );

                        None
                    }
                    buffer::context_menu::Event::SendWhowas(server, nick) => {
                        let buffer =
                            pane.buffer.upstream().cloned().unwrap_or_else(
                                || buffer::Upstream::Server(server.clone()),
                            );

                        clients.send_from_buffer(
                            &buffer,
                            command::Irc::Whowas(nick.to_string(), None),
                            None,
                            None,
                            TokenPriority::User,
                        );

                        None
                    }
                    buffer::context_menu::Event::SearchMessages(nick) => {
                        tasks.push(
                            self.open_buffer(
                                buffer::Internal::Search(Some(format!(
                                    "from:{nick} "
                                )))
                                .into(),
                                config.actions.buffer.open_internal,
                                clients,
                                storage,
                                config,
                            ),
                        );

                        None
                    }
                    buffer::context_menu::Event::OpenTarget(
                        server,
                        target,
                        buffer_action,
                    ) => {
                        tasks.push(self.open_target(
                            server,
                            target,
                            clients,
                            storage,
                            buffer_action,
                            config,
                            true,
                        ));

                        None
                    }
                    buffer::context_menu::Event::InsertNickname(nick) => {
                        if let Some((_, _, pane)) = self.get_focused_mut() {
                            pane.buffer.insert_user_to_input(
                                nick,
                                storage,
                                &config.buffer.text_input.autocomplete,
                            );
                        }

                        None
                    }
                    buffer::context_menu::Event::SendFile(server, nick) => {
                        tasks.push(Task::perform(
                            async move {
                                rfd::AsyncFileDialog::new()
                                    .pick_file()
                                    .await
                                    .map(|handle| handle.path().to_path_buf())
                            },
                            move |file| {
                                Message::SendFileSelected(
                                    server.clone(),
                                    nick.clone(),
                                    file,
                                )
                            },
                        ));

                        None
                    }
                    buffer::context_menu::Event::CtcpRequest(
                        command,
                        server,
                        nick,
                        params,
                    ) => {
                        let buffer =
                            pane.buffer.upstream().cloned().unwrap_or_else(
                                || buffer::Upstream::Server(server.clone()),
                            );

                        clients.send_from_buffer(
                            &buffer,
                            command::Irc::Ctcp(
                                command,
                                nick.to_string(),
                                params,
                            ),
                            None,
                            None,
                            TokenPriority::High,
                        );

                        None
                    }
                    buffer::context_menu::Event::CopyTimestamp(date_time) => {
                        let date_time =
                            config.buffer.format_copy_timestamp(&date_time);

                        tasks.push(clipboard::write(date_time).discard());

                        None
                    }
                    buffer::context_menu::Event::DeleteMessage(
                        time,
                        history_id,
                    ) => {
                        if let Some(buffer) = pane.buffer.upstream() {
                            let kind = history::Kind::from(buffer.clone());

                            let history_update =
                                storage::Update::Remove(kind, history_id, time);

                            storage.write(
                                vec![history_update],
                                clients,
                                &self.panes,
                                focused_window,
                                config,
                            );
                        }

                        None
                    }
                    buffer::context_menu::Event::ResendMessage(
                        time,
                        history_id,
                    ) => {
                        if let Some(buffer) = pane.buffer.upstream() {
                            clients.request_resend_message(
                                buffer.clone(),
                                history_id,
                                time,
                                storage,
                            );
                        }

                        None
                    }
                    buffer::context_menu::Event::OpenReactionModal(
                        msgid,
                        server_time,
                    ) => {
                        if let Some(kind_ref) =
                            pane.buffer.upstream().map(history::KindRef::from)
                            && let Some(server) = kind_ref.as_server()
                            && let Some(message) =
                                self.models.find_message_by_id(
                                    &msgid,
                                    kind_ref,
                                    &server_time,
                                )
                        {
                            let selected_reactions = message
                                .inner
                                .selected_reactions(clients.nickname(server));

                            tasks.push(
                                pane.open_modal(
                                    id,
                                    modal::Modal::AddReaction(
                                        reaction_modal::State::new(
                                            msgid,
                                            selected_reactions,
                                        ),
                                    ),
                                )
                                .map(
                                    move |message| {
                                        Message::Pane(window, message)
                                    },
                                ),
                            );
                        }

                        None
                    }
                    buffer::context_menu::Event::RedactMessage(msgid) => {
                        tasks.push(
                            pane.open_modal(
                                id,
                                modal::Modal::RedactReason(
                                    redaction_modal::State::new(msgid),
                                ),
                            )
                            .map(move |message| Message::Pane(window, message)),
                        );

                        None
                    }
                    buffer::context_menu::Event::Reply { .. } => {
                        tasks.push(self.focus_pane(window, id));

                        None
                    }
                    buffer::context_menu::Event::ExpandMessage(
                        time,
                        history_id,
                    ) => {
                        if let Some(kind) = pane
                            .buffer
                            .upstream()
                            .map(|buffer| history::Kind::from(buffer.clone()))
                        {
                            self.models.expand_message(
                                &kind,
                                &history_id,
                                &time,
                                &config.buffer.server_messages.condense,
                            );
                        }

                        None
                    }
                    buffer::context_menu::Event::ContractMessage(
                        time,
                        history_id,
                    ) => {
                        if let Some(kind) = pane
                            .buffer
                            .upstream()
                            .map(|buffer| history::Kind::from(buffer.clone()))
                        {
                            self.models.contract_message(
                                &kind,
                                &history_id,
                                &time,
                                &config.buffer.server_messages.condense,
                            );
                        }

                        None
                    }
                };

                return (Task::batch(tasks), event);
            }
            buffer::Event::OpenBuffers(server, targets) => {
                let mut tasks = vec![];

                for (target, buffer_action) in targets {
                    tasks.push(self.open_target(
                        server.clone(),
                        target,
                        clients,
                        storage,
                        buffer_action,
                        config,
                        true,
                    ));
                }

                return (Task::batch(tasks), None);
            }
            buffer::Event::ShowBuffers(server, targets) => {
                let mut tasks = vec![];

                for (target, buffer_action) in targets {
                    // joined channels already request chathistory on JOIN
                    if let Target::Channel(channel) = &target
                        && !clients.contains_channel(&server, channel)
                    {
                        storage.show_in_sidebar(
                            history::Kind::Channel(
                                server.clone(),
                                channel.clone(),
                            ),
                            true,
                        );

                        clients.request_latest_chathistory(
                            &server,
                            target.clone(),
                            TokenPriority::High,
                            storage,
                        );
                    }

                    tasks.push(self.open_target(
                        server.clone(),
                        target,
                        clients,
                        storage,
                        buffer_action,
                        config,
                        false,
                    ));
                }

                return (Task::batch(tasks), None);
            }
            buffer::Event::LeaveBuffers(targets, reason) => {
                if let Some(server) = pane
                    .buffer
                    .upstream()
                    .map(buffer::Upstream::as_server)
                    .cloned()
                {
                    let mut tasks = vec![];

                    for target in targets {
                        tasks.push(self.leave_server_target(
                            clients,
                            storage,
                            config,
                            server.clone(),
                            target,
                            reason.clone(),
                        ));
                    }

                    return (Task::batch(tasks), None);
                }
            }
            buffer::Event::GoToMessage(
                upstream,
                destination,
                buffer_action,
            ) => {
                self.pending_navigation = None;
                let mut navigation = model::Navigation {
                    buffer: upstream,
                    message: None,
                    buffer_action,
                    token: std::sync::Weak::new(),
                };
                match destination {
                    message::MessageLink::Message(history_id, time) => {
                        navigation.message = Some((history_id, time));
                        return (
                            self.go_to_message(
                                navigation, clients, storage, config,
                            ),
                            None,
                        );
                    }
                    message::MessageLink::Highlight(highlight) => {
                        let token = Arc::new(());
                        navigation.token = Arc::downgrade(&token);
                        self.pending_navigation = Some(token);
                        storage.request_highlight_source(navigation, highlight);
                    }
                }
            }
            buffer::Event::RequestOlderChathistory => {
                if let Some((server, target)) =
                    pane.buffer.upstream().and_then(|upstream| {
                        upstream
                            .target()
                            .map(|target| (upstream.as_server(), target))
                    })
                {
                    clients.request_older_chathistory(
                        server,
                        target,
                        TokenPriority::User,
                        storage,
                    );

                    return (Task::none(), None);
                }
            }
            buffer::Event::PreviewChanged => {
                let visible = self.visible_preview_urls_with_preview_clients(
                    clients,
                    &config.preview,
                );
                let tracking =
                    self.previews.keys().cloned().collect::<HashSet<_>>();
                let missing = visible
                    .iter()
                    .filter(|&(url, _)| !tracking.contains(url))
                    .map(|(url, preview_client)| {
                        (url.clone(), preview_client.clone())
                    })
                    .collect::<Vec<_>>();
                let removed = tracking
                    .into_iter()
                    .filter(|url| !visible.contains_key(url))
                    .collect::<HashSet<_>>();

                for (url, _) in &missing {
                    self.previews.insert(url.clone(), preview::State::Loading);
                }

                for url in removed {
                    self.previews.remove(&url);
                }

                return (
                    Task::batch(missing.into_iter().map(
                        |(url, preview_client)| {
                            Task::perform(
                                data::preview::load(
                                    url.clone(),
                                    preview_client.clone(),
                                    config.preview.clone(),
                                    self.previews_cache.clone(),
                                ),
                                move |result| {
                                    Message::LoadPreview((url.clone(), result))
                                },
                            )
                        },
                    )),
                    None,
                );
            }
            buffer::Event::HidePreview(kind, history_id, time, url) => {
                let history_update =
                    storage::Update::HidePreview(kind, history_id, time, url);

                storage.write(
                    vec![history_update],
                    clients,
                    &self.panes,
                    focused_window,
                    config,
                );
            }
            buffer::Event::MarkAsRead(kind) => {
                storage.mark_as_read(kind);
            }
            buffer::Event::OpenUrl(url) => {
                return (
                    Task::none(),
                    Some(Event::OpenUrl(
                        url,
                        config.buffer.url.prompt_before_open,
                    )),
                );
            }
            buffer::Event::ImagePreview(image) => {
                return (Task::none(), Some(Event::ImagePreview(image)));
            }
            buffer::Event::ExpandMessage(time, history_id) => {
                if let Some(kind) =
                    pane.buffer.data().and_then(history::Kind::from_buffer)
                {
                    self.models.expand_message(
                        &kind,
                        &history_id,
                        &time,
                        &config.buffer.server_messages.condense,
                    );
                }
            }
            buffer::Event::ContractMessage(time, history_id) => {
                if let Some(kind) =
                    pane.buffer.data().and_then(history::Kind::from_buffer)
                {
                    self.models.contract_message(
                        &kind,
                        &history_id,
                        &time,
                        &config.buffer.server_messages.condense,
                    );
                }
            }
            buffer::Event::InputSent {
                open_buffers,
                was_join_command,
            } => {
                let mut tasks = vec![];

                if let Some(server) = pane
                    .buffer
                    .upstream()
                    .map(buffer::Upstream::as_server)
                    .cloned()
                {
                    for (target, buffer_action) in open_buffers {
                        tasks.push(self.open_target(
                            server.clone(),
                            target,
                            clients,
                            storage,
                            buffer_action,
                            config,
                            !was_join_command,
                        ));
                    }
                }

                return (Task::batch(tasks), None);
            }
            buffer::Event::SelectedServer(server) => {
                Self::send_list_command_if_needed(&server, clients);

                self.last_changed = Some(Instant::now());

                return (Task::none(), None);
            }
            buffer::Event::SendUnsafeList(server) => {
                Self::send_list_command(&server, clients);

                return (Task::none(), None);
            }
            buffer::Event::ConfigSaved => {
                return (self.reload_config(), None);
            }
            buffer::Event::OpenServer(server) => {
                return (Task::none(), Some(Event::OpenServer(server)));
            }
            buffer::Event::Reconnect(server) => {
                controllers.connect(&server);
            }
            buffer::Event::FilehostUpload {
                server,
                target,
                file_paths,
                upload_ids,
                abort_registrations,
            } => {
                let Some(upload_url) =
                    clients.get_filehost(&server).map(String::from)
                else {
                    let history_update = storage::Update::Message(
                        Some(server),
                        message::Message::status(
                            Status::Error,
                            target.into(),
                            "no filehost configured for server {server}"
                                .to_string(),
                            Timestamp::now(),
                        ),
                    );

                    storage.write(
                        vec![history_update],
                        clients,
                        &self.panes,
                        focused_window,
                        config,
                    );

                    return (Task::none(), None);
                };

                let pending = filehost::PendingUpload {
                    window,
                    pane_id: id,
                    is_override_url: clients.get_filehost_is_override(&server),
                    has_credentials: clients
                        .get_filehost_auth(&server)
                        .is_some(),
                    server,
                    target,
                    upload_url,
                    file_paths,
                    upload_ids,
                    abort_registrations,
                };

                let (task, event) = self.filehost.upload(
                    pending,
                    clients,
                    self.http_client.clone(),
                    &config.proxy,
                );

                let task = task.map(Message::Filehost);

                if let Some(filehost::Event::PromptBeforeUpload {
                    upload_url,
                    has_credentials,
                    window,
                }) = event
                {
                    return (
                        task,
                        Some(Event::PromptBeforeFileUpload {
                            upload_url,
                            has_credentials,
                            window,
                        }),
                    );
                }

                return (task, None);
            }
        }

        (Task::none(), None)
    }

    fn handle_filehost_message(
        &mut self,
        msg: filehost::Message,
        clients: &client::Map,
        storage: &mut storage::Manager,
        config: &Config,
        focused_window: &Option<iced::window::Id>,
    ) -> (Task<Message>, Option<Event>) {
        match msg {
            filehost::Message::UploadDone {
                window,
                pane_id,
                target,
                id,
                url,
            } => {
                let buf_msg = match &target {
                    Some(Target::Channel(_)) => buffer::Message::Channel(
                        buffer::channel::Message::FilehostUploadDone {
                            id,
                            url,
                        },
                    ),
                    Some(Target::Query(_)) => buffer::Message::Query(
                        buffer::query::Message::FilehostUploadDone { id, url },
                    ),
                    None => buffer::Message::Server(
                        buffer::server::Message::FilehostUploadDone { id, url },
                    ),
                };
                (
                    Task::done(Message::Pane(
                        window,
                        pane::Message::Buffer(pane_id, buf_msg),
                    )),
                    None,
                )
            }
            filehost::Message::UploadFailed {
                window,
                pane_id,
                server,
                target,
                id,
                error,
            } => {
                let decrement_msg = match &target {
                    Some(Target::Channel(_)) => buffer::Message::Channel(
                        buffer::channel::Message::FilehostUploadDone {
                            id,
                            url: None,
                        },
                    ),
                    Some(Target::Query(_)) => buffer::Message::Query(
                        buffer::query::Message::FilehostUploadDone {
                            id,
                            url: None,
                        },
                    ),
                    None => buffer::Message::Server(
                        buffer::server::Message::FilehostUploadDone {
                            id,
                            url: None,
                        },
                    ),
                };

                let decrement_task = Task::done(Message::Pane(
                    window,
                    pane::Message::Buffer(pane_id, decrement_msg),
                ));

                let history_update = storage::Update::Message(
                    Some(server),
                    message::Message::status(
                        Status::Error,
                        target.into(),
                        format!(
                            "Upload failed: {}",
                            // Full error may contain HTML body, so truncate it
                            // after ~4 lines of graphemes.
                            format::truncate_text(&error, 240)
                        ),
                        Timestamp::now(),
                    ),
                );

                storage.write(
                    vec![history_update],
                    clients,
                    &self.panes,
                    focused_window,
                    config,
                );

                (decrement_task, None)
            }
            filehost::Message::KnownSaved(Err(error)) => {
                log::error!("failed to save known filehost URLs: {error}");

                (Task::none(), None)
            }
            filehost::Message::KnownSaved(Ok(())) => (Task::none(), None),
        }
    }

    pub fn handle_event(
        &mut self,
        window: window::Id,
        event: event::Event,
        servers: &server::Map,
        clients: &mut client::Map,
        version: &Version,
        config: &Config,
        theme: &mut Theme,
    ) -> Task<Message> {
        use event::Event::*;

        match event {
            Escape => {
                if let Some((window, pane, state)) = self.get_focused() {
                    // A focus menu swallows Escape to close itself, leaving
                    // the message focused
                    if state.buffer.in_focus_menu()
                        && let Some(msg) =
                            state.buffer.close_focus_menu_message()
                    {
                        return Task::done(Message::Pane(
                            window,
                            pane::Message::Buffer(pane, msg),
                        ));
                    }

                    if state.buffer.in_focus_mode()
                        && let Some(msg) =
                            state.buffer.exit_focus_mode_message()
                    {
                        return Task::done(Message::Pane(
                            window,
                            pane::Message::Buffer(pane, msg),
                        ));
                    }
                }

                // Order of operations
                //
                // - Close command bar (if this window owns it)
                // - Close theme editor (if this window owns it)
                // - Close context menu
                // - Close command/emoji picker
                // - Restore maximized pane (if main window)
                if self.command_bar_window == Some(window) {
                    self.toggle_command_bar(
                        servers,
                        clients,
                        &closed_upstream_buffers(self, servers, clients),
                        version,
                        config,
                        theme,
                    )
                } else if self.theme_editor.as_ref().map(|e| e.window)
                    == Some(window)
                {
                    // Remove preview to discard it
                    *theme = theme.selected();

                    self.close_theme_editor()
                } else {
                    context_menu::close(convert::identity).map(
                        move |any_closed| {
                            Message::CloseContextMenu(window, any_closed)
                        },
                    )
                }
            }
            Copy => {
                if let Some((window, pane, state)) = self.get_focused()
                    && state.buffer.in_focus_mode()
                    && let Some(msg) = state.buffer.focus_action_message(
                        buffer::FocusAction::CopyText,
                        clients,
                    )
                {
                    return Task::done(Message::Pane(
                        window,
                        pane::Message::Buffer(pane, msg),
                    ));
                }

                selectable_text::selected(|selected_text| {
                    Message::SelectedText(
                        selected_text,
                        clipboard::ClipboardKind::Standard,
                    )
                })
            }
            LeftClick => {
                #[cfg(target_os = "macos")]
                window::macos::handle_titlebar_double_click();

                self.exit_focus_mode_task()
                    .unwrap_or_else(|| self.refocus_pane())
            }
            ResetFocus => {
                // While the action menu is open, its overlay handles clicks
                if self
                    .get_focused()
                    .is_some_and(|(_, _, state)| state.buffer.in_focus_menu())
                {
                    return Task::none();
                }
                self.exit_focus_mode_task().unwrap_or_else(Task::none)
            }
            UpdatePrimaryClipboard => {
                selectable_text::selected(|selected_text| {
                    Message::SelectedText(
                        selected_text,
                        clipboard::ClipboardKind::Primary,
                    )
                })
            }
            Key(key_bind, repeat) => {
                use data::shortcut::FocusCommand;

                let Some((window, pane, state)) = self.get_focused() else {
                    return Task::none();
                };

                if state.buffer.in_focus_menu() {
                    return Task::none();
                }

                let in_focus = state.buffer.in_focus_mode();

                let Some(command) =
                    config.keyboard.focus_command(&key_bind, in_focus)
                else {
                    return Task::none();
                };

                let msg = match command {
                    FocusCommand::Up
                    | FocusCommand::Down
                    | FocusCommand::Left
                    | FocusCommand::Right => {
                        let direction = match command {
                            FocusCommand::Up => FocusDirection::Up,
                            FocusCommand::Down => FocusDirection::Down,
                            FocusCommand::Left => FocusDirection::Left,
                            FocusCommand::Right => FocusDirection::Right,
                            _ => unreachable!(),
                        };

                        state.buffer.focus_navigate_message(direction, repeat)
                    }
                    FocusCommand::Activate | FocusCommand::ActivateAlt
                        if !in_focus =>
                    {
                        None
                    }
                    FocusCommand::Activate
                        if state.buffer.has_focused_component() =>
                    {
                        state.buffer.focus_action_message(
                            buffer::FocusAction::OpenLink,
                            clients,
                        )
                    }
                    FocusCommand::Activate => {
                        state.buffer.activate_focused_message_message()
                    }
                    FocusCommand::ActivateAlt => {
                        state.buffer.open_focus_menu_message()
                    }
                    FocusCommand::Reply => in_focus
                        .then_some(state.buffer.focus_action_message(
                            buffer::FocusAction::Reply,
                            clients,
                        ))
                        .flatten(),
                    FocusCommand::React => in_focus
                        .then_some(state.buffer.focus_action_message(
                            buffer::FocusAction::OpenReactionModal,
                            clients,
                        ))
                        .flatten(),
                    FocusCommand::Redact => in_focus
                        .then_some(state.buffer.focus_action_message(
                            buffer::FocusAction::Redact,
                            clients,
                        ))
                        .flatten(),
                };

                msg.map_or_else(Task::none, |msg| {
                    Task::done(Message::Pane(
                        window,
                        pane::Message::Buffer(pane, msg),
                    ))
                })
            }
        }
    }

    fn handle_command_bar_command(
        &mut self,
        command: command_bar::Command,
        clients: &mut client::Map,
        controllers: &mut stream::Map,
        servers: &server::Map,
        storage: &mut storage::Manager,
        theme: &mut Theme,
        config: &Config,
        main_window: &Window,
    ) -> (Task<Message>, Option<Event>) {
        match command {
            command_bar::Command::Version(command) => match command {
                command_bar::Version::Application(_) => {
                    let _ = open_url::open(RELEASE_WEBSITE);
                    (Task::none(), None)
                }
            },
            command_bar::Command::Buffer(command) => match command {
                command_bar::Buffer::Maximize(_) => {
                    self.maximize_pane();
                    (Task::none(), None)
                }
                command_bar::Buffer::NewHorizontal => {
                    (self.new_pane(pane_grid::Axis::Horizontal), None)
                }
                command_bar::Buffer::NewVertical => {
                    (self.new_pane(pane_grid::Axis::Vertical), None)
                }
                command_bar::Buffer::Close => {
                    let Focus { window, pane } = self.panes.focus;
                    (
                        self.close_pane(clients, storage, config, window, pane),
                        None,
                    )
                }
                command_bar::Buffer::Replace(buffer) => (
                    self.open_buffer(
                        buffer,
                        BufferAction::ReplacePane,
                        clients,
                        storage,
                        config,
                    ),
                    None,
                ),
                command_bar::Buffer::Popout => {
                    (self.popout_pane(clients, storage, config), None)
                }
                command_bar::Buffer::Merge => {
                    (self.merge_pane(clients, storage, config), None)
                }
                command_bar::Buffer::ShowMutedBuffers(show_muted_buffers) => {
                    self.buffer_settings.show_muted = show_muted_buffers;
                    (Task::none(), None)
                }
            },
            command_bar::Command::Configuration(command) => match command {
                command_bar::Configuration::OpenConfigDirectory => {
                    let _ = open_url::open(Config::config_dir());
                    (Task::none(), None)
                }
                command_bar::Configuration::OpenCacheDirectory => {
                    let _ = open_url::open(environment::cache_dir());
                    (Task::none(), None)
                }
                command_bar::Configuration::OpenDataDirectory => {
                    let _ = open_url::open(environment::data_dir());
                    (Task::none(), None)
                }
                command_bar::Configuration::OpenWebsite => {
                    let _ = open_url::open(environment::WIKI_WEBSITE);
                    (Task::none(), None)
                }
                command_bar::Configuration::Reload => {
                    (self.save_config_editor_or_reload_config(), None)
                }
                command_bar::Configuration::OpenConfigFile => {
                    let _ = open_url::open(Config::path());
                    (Task::none(), None)
                }
            },
            command_bar::Command::Theme(command) => match command {
                command_bar::Theme::Switch(new) => {
                    *theme = Theme::from(new);
                    (Task::none(), None)
                }
                command_bar::Theme::OpenEditor => {
                    if let Some(editor) = &self.theme_editor {
                        (window::gain_focus(editor.window), None)
                    } else {
                        let (editor, task) =
                            ThemeEditor::open(main_window, config);

                        self.theme_editor = Some(editor);

                        (task.then(|_| Task::none()), None)
                    }
                }
                command_bar::Theme::OpenThemesWebsite => {
                    let _ = open_url::open(environment::THEME_WEBSITE);
                    (Task::none(), None)
                }
            },
            command_bar::Command::Application(application) => match application
            {
                command_bar::Application::Quit => {
                    (Task::none(), Some(Event::Exit))
                }
                command_bar::Application::ToggleFullscreen => {
                    (window::toggle_fullscreen(), Some(Event::ToggleFullscreen))
                }
                command_bar::Application::ToggleSidebarVisibility => {
                    self.toggle_sidebar();
                    (Task::none(), None)
                }
            },
            command_bar::Command::Server(server) => match server {
                command_bar::Server::Connect(server) => {
                    connect_server(server, controllers, servers);
                    (Task::none(), None)
                }
                command_bar::Server::Disconnect(server) => (
                    Task::none(),
                    Some(Event::QuitServer(
                        server,
                        config.buffer.commands.quit.default_reason.clone(),
                    )),
                ),
                command_bar::Server::ReloadIcon(server) => (
                    self.remove_server_icon(clients, &server)
                        .chain(self.request_server_icon(clients, &server)),
                    None,
                ),
            },
        }
    }

    fn close_theme_editor(&mut self) -> Task<Message> {
        if let Some(editor) = self.theme_editor.take() {
            window::close(editor.window)
        } else {
            Task::none()
        }
    }

    fn toggle_theme_editor(
        &mut self,
        main_window: &Window,
        config: &Config,
    ) -> Task<Message> {
        if self.theme_editor.is_some() {
            self.close_theme_editor()
        } else {
            let (editor, task) = ThemeEditor::open(main_window, config);

            self.theme_editor = Some(editor);

            task.then(|_| Task::none())
        }
    }

    fn toggle_internal_buffer(
        &mut self,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
        buffer: buffer::Internal,
    ) -> Task<Message> {
        let open = self.panes.iter().find_map(|(window_id, pane, state)| {
            (state.buffer.internal().as_ref() == Some(&buffer))
                .then_some((window_id, pane))
        });

        if let Some((window, pane)) = open {
            self.close_pane(clients, storage, config, window, pane)
        } else {
            self.open_buffer(
                buffer.into(),
                config.actions.buffer.open_internal,
                clients,
                storage,
                config,
            )
        }
    }

    fn send_list_command_if_needed(
        server: &data::Server,
        clients: &mut client::Map,
    ) {
        let is_needed = if clients.get_server_supports_list(server) {
            clients.get_channel_discovery_manager(server).is_none_or(
                data::channel_discovery::Manager::needs_fetch_or_refetch,
            )
        } else {
            clients
                .get_channel_discovery_manager(server)
                .is_some_and(data::channel_discovery::Manager::needs_refetch)
        };

        if is_needed {
            Self::send_list_command(server, clients);
        }
    }

    fn send_list_command(server: &data::Server, clients: &mut client::Map) {
        if let Ok(encoded) =
            message::Encoded::try_from(command::Irc::List(None, None))
        {
            clients.send(server, encoded, TokenPriority::User);
        }
    }

    fn go_to_message(
        &mut self,
        navigation: model::Navigation,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> Task<Message> {
        let buffer = data::Buffer::Upstream(navigation.buffer);

        let mut tasks = vec![];

        if self.panes.get_mut_by_buffer(&buffer).is_none() {
            tasks.push(self.open_buffer(
                buffer.clone(),
                navigation.buffer_action,
                clients,
                storage,
                config,
            ));
        }

        if let Some((history_id, time)) = navigation.message
            && history_id != history::Id::Undetermined
            && let Some((window, pane, state)) =
                self.panes.get_mut_by_buffer(&buffer)
        {
            tasks.push(
                state
                    .buffer
                    .scroll_to_message(
                        history_id,
                        time,
                        &self.models,
                        storage,
                        config,
                    )
                    .map(move |message| {
                        Message::Pane(
                            window,
                            pane::Message::Buffer(pane, message),
                        )
                    }),
            );
        }

        Task::batch(tasks)
    }

    fn open_buffer(
        &mut self,
        buffer: data::Buffer,
        buffer_action: BufferAction,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> Task<Message> {
        self.pending_navigation = None;

        if let data::Buffer::Internal(buffer::Internal::Search(Some(query))) =
            &buffer
        {
            let open =
                self.panes.iter_mut().find_map(|(window, pane, state)| {
                    let Buffer::Search(search) = &mut state.buffer else {
                        return None;
                    };
                    search.set_query(query.clone());
                    Some((window, pane))
                });

            if let Some((window, pane)) = open {
                return self.focus_pane(window, pane);
            }
        }

        let open_in = self.panes.iter().find_map(|(window, pane, state)| {
            (state.buffer.data().as_ref() == Some(&buffer))
                .then_some((window, pane))
        });

        self.last_changed = Some(Instant::now());

        if let Some(upstream) = buffer.upstream() {
            match upstream {
                buffer::Upstream::Channel(server, channel) => {
                    clients.prioritize_who_poll(server, channel);
                }
                buffer::Upstream::Query(server, query) => {
                    storage.show_in_sidebar(
                        history::Kind::Query(server.clone(), query.clone()),
                        true,
                    );

                    clients.add_query(server, query.clone());
                }
                buffer::Upstream::Server(..) => (),
            }
        } else if let Some(internal) = buffer.internal() {
            match internal {
                buffer::Internal::ChannelMonitor => {
                    if open_in.is_none() {
                        storage.reload_channel_monitor(
                            clients,
                            &config.channel_monitor,
                        );
                    }
                }
                buffer::Internal::FileTransfers
                | buffer::Internal::Logs
                | buffer::Internal::Highlights
                | buffer::Internal::ChannelDiscovery(_)
                | buffer::Internal::ConfigEditor
                | buffer::Internal::Search(_) => (),
            }
        }

        match buffer_action {
            BufferAction::ReplacePane => {
                // If buffer already is open, we swap it with focused pane.
                if let Some((window, pane)) = open_in {
                    if window != self.panes.focus.window
                        || pane != self.panes.focus.pane
                    {
                        return self.swap_pane_with_focus(window, pane);
                    } else {
                        return Task::none();
                    }
                }

                let Focus { window, pane } = self.panes.focus;

                if let Some(state) = self.panes.get_mut(window, pane) {
                    if config.buffer.mark_as_read.on_buffer_close.mark_as_read(
                        state.buffer.is_scrolled_to_bottom().is_some_and(
                            |is_scrolled_to_bottom| is_scrolled_to_bottom,
                        ),
                    ) && let Some(kind) =
                        state.buffer.data().and_then(history::Kind::from_buffer)
                    {
                        storage.mark_as_read(kind);
                    }

                    if let Some(buffer::Upstream::Channel(server, channel)) =
                        state.buffer.upstream()
                    {
                        clients.deprioritize_who_poll(server, channel);
                    }

                    Dashboard::close_buffer(
                        &state.buffer,
                        clients,
                        storage,
                        config,
                        true,
                    );

                    state.buffer = Buffer::from_data(
                        buffer, clients, storage, state.size, config,
                    );
                    self.last_changed = Some(Instant::now());

                    Task::batch(vec![
                        self.reset_pane(window, pane),
                        self.focus_pane(window, pane),
                    ])
                } else {
                    log::error!("Didn't find any panes to replace");
                    Task::none()
                }
            }
            BufferAction::NewPane => {
                // If buffer already is open, we focus it.
                if let Some((window, pane)) = open_in {
                    self.panes.focus = Focus { window, pane };

                    return self.focus_pane(window, pane);
                }

                // If we only have one pane, and its empty, we replace it.
                if self.panes.len() == 1 {
                    let pane = self
                        .panes
                        .main
                        .iter()
                        .next()
                        .and_then(|(pane, state)| {
                            matches!(state.buffer, Buffer::Empty)
                                .then_some(pane)
                        })
                        .copied();

                    if let Some(pane) = pane {
                        self.panes.main.panes.entry(pane).and_modify(|p| {
                            p.buffer = Buffer::from_data(
                                buffer.clone(),
                                clients,
                                storage,
                                p.size,
                                config,
                            );
                        });
                        self.last_changed = Some(Instant::now());

                        return self.focus_pane(self.main_window(), pane);
                    }
                }

                let (pane_to_split, pane_to_split_state) = {
                    if matches!(
                        config.pane.split_axis,
                        config::pane::SplitAxis::LargestShorter
                    ) && let Some((pane, pane_state)) =
                        self.panes.main.panes.iter().reduce(
                            |(acc_pane, acc_pane_state), (pane, pane_state)| {
                                let pane_area = pane_state.size.width
                                    * pane_state.size.height;
                                let acc_pane_area = acc_pane_state.size.width
                                    * acc_pane_state.size.height;

                                if pane_area > acc_pane_area {
                                    (pane, pane_state)
                                } else {
                                    (acc_pane, acc_pane_state)
                                }
                            },
                        )
                    {
                        (*pane, pane_state)
                    } else if self.panes.focus.window == self.main_window()
                        && let Some(pane_state) =
                            self.panes.main.panes.get(&self.panes.focus.pane)
                    {
                        (self.panes.focus.pane, pane_state)
                    } else if let Some((pane, pane_state)) =
                        self.panes.main.panes.iter().last()
                    {
                        (*pane, pane_state)
                    } else {
                        log::error!("Didn't find any panes to split");
                        return Task::none();
                    }
                };

                let split_axis = match config.pane.split_axis {
                    config::pane::SplitAxis::Horizontal => {
                        pane_grid::Axis::Horizontal
                    }
                    config::pane::SplitAxis::Vertical => {
                        pane_grid::Axis::Vertical
                    }
                    config::pane::SplitAxis::Shorter
                    | config::pane::SplitAxis::LargestShorter => {
                        if pane_to_split_state.size.height
                            < pane_to_split_state.size.width
                        {
                            pane_grid::Axis::Vertical
                        } else {
                            pane_grid::Axis::Horizontal
                        }
                    }
                };

                let result = self.panes.main.split(
                    split_axis,
                    pane_to_split,
                    Pane::new(Buffer::from_data(
                        buffer,
                        clients,
                        storage,
                        pane_to_split_state.size,
                        config,
                    )),
                );

                if let Some((pane, _)) = result {
                    return self.focus_pane(self.main_window(), pane);
                }

                Task::none()
            }
            BufferAction::NewWindow => {
                iced::window::position(self.main_window()).then({
                    let pane = Pane::new(Buffer::from_data(
                        buffer.clone(),
                        clients,
                        storage,
                        Size::default(),
                        config,
                    ));

                    let config = config.clone();
                    move |main_window_position| {
                        let (_, task) = window::open(window::Settings {
                            // Just big enough to show all components in combobox
                            position: main_window_position.map_or_default(
                                |point| {
                                    window::Position::Specific(
                                        point + Vector::new(20.0, 20.0),
                                    )
                                },
                            ),
                            exit_on_close_request: false,
                            ..window::settings(&config)
                        });

                        task.map({
                            let pane = pane.clone();
                            move |id| Message::NewWindow(id, pane.clone())
                        })
                    }
                })
            }
        }
    }

    pub fn leave_all_queries(
        &mut self,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
        server: Server,
        queries: Vec<target::Query>,
    ) -> Task<Message> {
        let tasks: Vec<Task<Message>> = queries
            .into_iter()
            .map(|query| {
                self.leave_server_target(
                    clients,
                    storage,
                    config,
                    server.clone(),
                    query.clone().into_target(),
                    None,
                )
            })
            .collect();

        Task::batch(tasks)
    }

    pub fn leave_buffer(
        &mut self,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
        buffer: buffer::Upstream,
    ) -> (Task<Message>, Option<Event>) {
        match buffer {
            buffer::Upstream::Server(server) => {
                let open =
                    self.panes.iter().find_map(|(window, pane, state)| {
                        state
                            .buffer
                            .upstream()
                            .is_some_and(|buffer| {
                                if let buffer::Upstream::Server(buffer_server) =
                                    buffer
                                {
                                    *buffer_server == server
                                } else {
                                    false
                                }
                            })
                            .then_some((window, pane))
                    });

                // Close pane
                let task = if let Some((window, pane)) = open {
                    self.close_pane(clients, storage, config, window, pane)
                } else {
                    Task::none()
                };

                let event = Some(Event::QuitServer(
                    server,
                    config.buffer.commands.quit.default_reason.clone(),
                ));

                (task, event)
            }
            buffer::Upstream::Channel(server, channel) => (
                self.leave_server_target(
                    clients,
                    storage,
                    config,
                    server,
                    Target::Channel(channel),
                    None,
                ),
                None,
            ),
            buffer::Upstream::Query(server, query) => (
                self.leave_server_target(
                    clients,
                    storage,
                    config,
                    server,
                    Target::Query(query),
                    None,
                ),
                None,
            ),
        }
    }

    pub fn leave_server_target(
        &mut self,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
        server: Server,
        target: Target,
        reason: Option<String>,
    ) -> Task<Message> {
        let open = self.panes.iter().find_map(|(window, pane, state)| {
            (state.buffer.server().as_ref() == Some(&server)
                && state.buffer.target().as_ref() == Some(&target))
            .then_some((window, pane))
        });

        let kind = match target {
            Target::Channel(channel) => {
                // Send part & close history file
                if clients.contains_channel(&server, &channel) {
                    clients.send_from_buffer(
                        &buffer::Upstream::Channel(
                            server.clone(),
                            channel.clone(),
                        ),
                        command::Irc::Part(
                            channel.to_string(),
                            reason.or_else(|| {
                                config
                                    .buffer
                                    .commands
                                    .part
                                    .default_reason
                                    .clone()
                            }),
                        ),
                        None,
                        None,
                        TokenPriority::High,
                    );
                }

                history::Kind::Channel(server, channel)
            }
            Target::Query(query) => {
                // No PART to send, just remove query.
                clients.remove_query(&server, &query);

                history::Kind::Query(server, query)
            }
        };

        storage.show_in_sidebar(kind, false);

        // Close pane
        if let Some((window, pane)) = open {
            self.close_pane(clients, storage, config, window, pane)
        } else {
            Task::none()
        }
    }

    pub fn close_server_buffers(
        &mut self,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
        server: &Server,
    ) -> Task<Message> {
        let open = self
            .panes
            .iter()
            .filter(|(_, _, state)| match &state.buffer {
                Buffer::ChannelDiscovery(state) => {
                    state.server.as_ref() == Some(server)
                }
                buffer => buffer.server().as_ref() == Some(server),
            })
            .map(|(window, pane, _)| (window, pane))
            .collect::<Vec<_>>();

        Task::batch(open.into_iter().map(|(window, pane)| {
            self.close_pane(clients, storage, config, window, pane)
        }))
    }

    pub fn rename_server(&mut self, server: &Server) {
        for (_, _, pane) in self.panes.iter_mut() {
            pane.buffer.rename_server(server);
        }
    }

    pub fn remove_server_icon(
        &mut self,
        clients: &mut client::Map,
        server: &Server,
    ) -> Task<Message> {
        let icon_url = clients.get_icon_url(server);

        self.server_icons
            .remove(server, icon_url)
            .map(Message::ServerIcon)
    }

    pub fn request_server_icon(
        &mut self,
        clients: &mut client::Map,
        server: &Server,
    ) -> Task<Message> {
        let icon_url = clients.get_icon_url(server);

        let http_client = if clients.get_server_proxy_config(server).is_some() {
            clients.get_server_http_client(server)
        } else {
            self.http_client.clone()
        };

        self.server_icons
            .request(server, icon_url, http_client)
            .map(Message::ServerIcon)
    }

    pub fn request_override_server_icons(
        &mut self,
        servers: &server::Map,
    ) -> Task<Message> {
        Task::batch(servers.entries().filter_map(|entry| {
            if entry.config.icon.enabled
                && let Some(override_url) = &entry.config.icon.override_url
            {
                let http_client =
                    if let Some(proxy_config) = &entry.config.proxy {
                        config::proxy::build_client(Some(proxy_config), None)
                            .ok()
                            .map(Arc::from)
                    } else {
                        self.http_client.clone()
                    };

                Some(
                    self.server_icons
                        .request(&entry.server, Some(override_url), http_client)
                        .map(Message::ServerIcon),
                )
            } else {
                None
            }
        }))
    }

    fn exit_focus_mode_task(&self) -> Option<Task<Message>> {
        let (window, pane, state) = self.panes.get_focused()?;

        if !state.buffer.in_focus_mode() {
            return None;
        }

        let msg = state.buffer.exit_focus_mode_message()?;

        Some(Task::done(Message::Pane(
            window,
            pane::Message::Buffer(pane, msg),
        )))
    }

    /// Focus the window & pane recorded as focused.
    pub fn refocus_pane(&mut self) -> Task<Message> {
        let Focus { window, pane } = self.panes.focus;

        return self
            .panes
            .iter()
            .find_map(|(w, p, state)| {
                (w == window && p == pane).then(|| {
                    state.buffer.focus().map(move |message| {
                        Message::Pane(
                            window,
                            pane::Message::Buffer(pane, message),
                        )
                    })
                })
            })
            .unwrap_or_else(Task::none);
    }

    fn focus_pane(
        &mut self,
        window: window::Id,
        pane: pane_grid::Pane,
    ) -> Task<Message> {
        self.pending_navigation = None;
        if (self.panes.focus != Focus { window, pane })
            || self.panes.focus_history.is_empty()
        {
            // Clear focus mode on the buffer losing focus
            let old_focus = self.panes.focus;
            if let Some(state) =
                self.panes.get_mut(old_focus.window, old_focus.pane)
            {
                state.buffer.clear_focus_mode();
            }

            self.panes.focus = Focus { window, pane };

            self.last_changed = Some(Instant::now());

            if window == self.main_window() {
                self.panes.focus_history.push_front(pane);

                self.panes.focus_history.truncate(FOCUS_HISTORY_LEN);

                if self.is_pane_maximized() {
                    self.panes.main.restore();
                    self.panes.main.maximize(pane);
                }
            }
        }

        self.refocus_pane()
    }

    fn focus_first_pane(&mut self, window: window::Id) -> Task<Message> {
        let pane = self
            .panes
            .iter()
            .find_map(|(w, pane, _)| (w == window).then_some(pane));

        pane.map_or_else(Task::none, |pane| self.focus_pane(window, pane))
    }

    pub fn focus_window_pane(&mut self, window: window::Id) -> Task<Message> {
        if self.panes.focus.window == window {
            Task::none()
        } else if let Some(pane) = self.panes.focus_history.front()
            && window == self.main_window()
        {
            self.focus_pane(window, *pane)
        } else {
            self.focus_first_pane(window)
        }
    }

    pub fn focus_window(&mut self, window: window::Id) -> Task<Message> {
        let task = self.focus_window_pane(window);

        window::gain_focus(window).chain(task)
    }

    fn maximize_pane(&mut self) {
        if self.is_pane_maximized() {
            self.panes.main.restore();
        } else if self.panes.focus.window == self.main_window() {
            self.panes.main.maximize(self.panes.focus.pane);
        }
    }

    fn is_pane_maximized(&self) -> bool {
        self.panes.main.maximized().is_some()
    }

    fn new_pane(&mut self, axis: pane_grid::Axis) -> Task<Message> {
        if self.panes.focus.window == self.main_window() {
            // If there is any focused pane on main window, split it
            return self.split_pane(axis);
        } else {
            // If there is no focused pane, split the last pane or create a new empty grid
            let pane =
                self.panes.main.iter().last().map(|(pane, _)| pane).copied();

            if let Some(pane) = pane {
                let result =
                    self.panes.main.split(axis, pane, Pane::new(Buffer::Empty));
                self.last_changed = Some(Instant::now());

                if let Some((pane, _)) = result {
                    return self.focus_pane(self.main_window(), pane);
                }
            } else {
                let (state, pane) =
                    pane_grid::State::new(Pane::new(Buffer::Empty));
                self.panes.main = state;
                self.last_changed = Some(Instant::now());
                return self.focus_pane(self.main_window(), pane);
            }
        }

        Task::none()
    }

    fn split_pane(&mut self, axis: pane_grid::Axis) -> Task<Message> {
        if self.panes.focus.window == self.main_window() {
            let result = self.panes.main.split(
                axis,
                self.panes.focus.pane,
                Pane::new(Buffer::Empty),
            );
            self.last_changed = Some(Instant::now());
            if let Some((pane, _)) = result {
                return self.focus_pane(self.main_window(), pane);
            }
        }

        Task::none()
    }

    fn reset_pane(
        &mut self,
        window: window::Id,
        pane: pane_grid::Pane,
    ) -> Task<Message> {
        if let Some(state) = self.panes.get_mut(window, pane) {
            state.buffer.reset();
        }

        Task::none()
    }

    fn close_pane(
        &mut self,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
        window: window::Id,
        pane: pane_grid::Pane,
    ) -> Task<Message> {
        let mut tasks = vec![];

        if let Some(state) = self.panes.get(window, pane) {
            Dashboard::close_buffer(
                &state.buffer,
                clients,
                storage,
                config,
                false,
            );
        }

        self.last_changed = Some(Instant::now());

        if window == self.main_window() {
            self.panes.focus_history.retain(|p| *p != pane);

            if let Some((_, sibling)) = self.panes.main.close(pane) {
                if (Focus { window, pane } == self.panes.focus) {
                    tasks.push(self.focus_pane(self.main_window(), sibling));
                }
            } else if let Some(pane) = self.panes.main.get_mut(pane) {
                pane.buffer = Buffer::Empty;
            }
        } else if self.panes.popout.remove(&window).is_some() {
            if self.command_bar_window == Some(window) {
                self.close_command_bar();
            }

            tasks.push(
                window::close(window)
                    .chain(self.focus_window(self.main_window())),
            );
        }

        Task::batch(tasks)
    }

    fn close_buffer(
        buffer: &Buffer,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
        replaced: bool,
    ) {
        if let Some(kind) = buffer.data().and_then(history::Kind::from_buffer) {
            let is_scrolled_to_bottom = buffer
                .is_scrolled_to_bottom()
                .is_some_and(|is_scrolled_to_bottom| is_scrolled_to_bottom);

            let hide_in_sidebar = match &kind {
                history::Kind::Query(server, query)
                    if config.buffer.close.query.close(replaced) =>
                {
                    clients.remove_query(server, query);
                    true
                }
                _ => false,
            };

            storage.close_model(
                kind,
                is_scrolled_to_bottom,
                hide_in_sidebar,
                config,
            );
        }

        if let Some(buffer::Upstream::Channel(server, channel)) =
            buffer.upstream()
        {
            clients.deprioritize_who_poll(server, channel);
        }
    }

    fn popout_pane(
        &mut self,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> Task<Message> {
        let Focus { pane, .. } = self.panes.focus;

        self.panes.focus_history.retain(|p| *p != pane);

        if let Some((pane, _)) = self.panes.main.close(pane)
            && let Some(buffer) = pane.buffer.data()
        {
            return self.open_buffer(
                buffer,
                BufferAction::NewWindow,
                clients,
                storage,
                config,
            );
        }

        Task::none()
    }

    fn merge_pane(
        &mut self,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> Task<Message> {
        let Focus { window, pane } = self.panes.focus;

        if let Some(pane) = self
            .panes
            .popout
            .remove(&window)
            .and_then(|panes| panes.get(pane).cloned())
        {
            let task = match pane.buffer.data() {
                Some(buffer) => self.open_buffer(
                    buffer,
                    BufferAction::NewPane,
                    clients,
                    storage,
                    config,
                ),
                None => self.new_pane(pane_grid::Axis::Horizontal),
            };

            return Task::batch(vec![
                window::close(window),
                window::gain_focus(self.main_window()).chain(task),
            ]);
        }

        Task::none()
    }

    fn swap_pane_with_focus(
        &mut self,
        from_window: window::Id,
        from_pane: pane_grid::Pane,
    ) -> Task<Message> {
        self.last_changed = Some(Instant::now());

        let Focus {
            window: to_window,
            pane: to_pane,
        } = self.panes.focus;

        if from_window == self.main_window() && to_window == self.main_window()
        {
            self.panes.main.swap(from_pane, to_pane);

            self.focus_pane(from_window, from_pane)
        } else {
            if let Some((from_state, to_state)) = self
                .panes
                .get(from_window, from_pane)
                .cloned()
                .zip(self.panes.get(to_window, to_pane).cloned())
            {
                if let Some(state) = self.panes.get_mut(from_window, from_pane)
                {
                    *state = to_state;
                }
                if let Some(state) = self.panes.get_mut(to_window, to_pane) {
                    *state = from_state;
                }
            }

            Task::none()
        }
    }

    pub fn tick(
        &mut self,
        now: Instant,
        clients: &client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> Task<Message> {
        if !self.has_typing_activity(clients, config, None) {
            self.typing_animation = None;
        }

        if storage
            .update_saved_buffers(clients, config.sidebar.restore_on_launch)
        {
            self.last_changed = Some(now);
        }

        if let Some(last_changed) = self.last_changed
            && now.duration_since(last_changed) >= SAVE_AFTER
        {
            let dashboard = data::Dashboard {
                buffers: storage.saved_buffers(),
                ..data::Dashboard::from(&*self)
            };

            self.last_changed = None;

            return Task::perform(dashboard.save(), Message::DashboardSaved);
        }

        Task::none()
    }

    pub fn animation_tick(
        &mut self,
        now: Instant,
        clients: &client::Map,
        config: &Config,
    ) -> Task<Message> {
        if self.has_typing_activity(clients, config, None) {
            buffer::typing::advance(&mut self.typing_animation, now);
        } else {
            self.typing_animation = None;
        }

        Task::none()
    }

    pub fn toggle_command_bar(
        &mut self,
        servers: &server::Map,
        clients: &client::Map,
        buffers: &[buffer::Upstream],
        version: &Version,
        config: &Config,
        theme: &mut Theme,
    ) -> Task<Message> {
        match self.command_bar_window {
            Some(window) if window == self.panes.focus.window => {
                // Remove theme preview
                *theme = theme.selected();

                self.close_command_bar();
                // Refocus the pane so text input gets refocused
                let Focus { window, pane } = self.panes.focus;
                self.focus_pane(window, pane)
            }
            Some(_) => {
                *theme = theme.selected();

                self.close_command_bar();
                self.open_command_bar(
                    servers, clients, buffers, version, config,
                )
            }
            None => self
                .open_command_bar(servers, clients, buffers, version, config),
        }
    }

    fn toggle_sidebar(&mut self) {
        self.side_menu.toggle_visibility();
        self.last_changed = Some(Instant::now());
    }

    fn open_command_bar(
        &mut self,
        servers: &server::Map,
        clients: &client::Map,
        buffers: &[buffer::Upstream],
        version: &Version,
        config: &Config,
    ) -> Task<Message> {
        self.command_bar_window = Some(self.panes.focus.window);

        let command_bar = CommandBar::new(
            servers,
            clients,
            buffers,
            version,
            config,
            self.panes.focus,
            self.buffer_resize_action(),
            self.main_window(),
            self.buffer_settings.show_muted,
        );

        let focus_task = command_bar.focus();

        self.command_bar = Some(command_bar);

        focus_task.map(Message::Task)
    }

    fn close_command_bar(&mut self) {
        self.command_bar = None;
        self.command_bar_window = None;
    }

    fn buffer_resize_action(&self) -> data::buffer::Resize {
        let can_resize_buffer = self.panes.focus.window == self.main_window()
            && self.panes.len() > 1;
        data::buffer::Resize::action(
            can_resize_buffer,
            self.is_pane_maximized(),
        )
    }

    pub fn receive_file_transfer(
        &mut self,
        server: &Server,
        casemapping: isupport::CaseMap,
        request: file_transfer::ReceiveRequest,
        clients: &dyn ClientsContext,
        storage: &mut storage::Manager,
        config: &Config,
        notifications: &mut Notifications,
        focused_window: &Option<iced::window::Id>,
    ) -> Option<Task<Message>> {
        if !config.file_transfer.enabled {
            log::info!(
                "file transfer request from {} ignored",
                request.from.formatted(UsernameFormat::Full)
            );

            return None;
        }

        let event = self.file_transfers.receive(request.clone(), config)?;

        notifications.notify(
            config,
            &Notification::FileTransferRequest {
                nick: request.from.nickname().to_owned(),
                casemapping,
                filename: match event {
                    file_transfer::manager::Event::NewTransfer(
                        ref transfer,
                        _,
                    ) => transfer.filename.clone(),
                },
            },
            server,
        );

        let query = target::Query::from(request.from);

        let task = self.handle_file_transfer_event(
            server,
            &query,
            event,
            clients,
            storage,
            config,
            focused_window,
        );

        Some(task)
    }

    pub fn handle_file_transfer_event(
        &mut self,
        server: &Server,
        query: &target::Query,
        event: file_transfer::manager::Event,
        clients: &dyn ClientsContext,
        storage: &mut storage::Manager,
        config: &Config,
        focused_window: &Option<iced::window::Id>,
    ) -> Task<Message> {
        match event {
            file_transfer::manager::Event::NewTransfer(transfer, task) => {
                let message_with_context = match transfer.direction {
                    file_transfer::Direction::Received => {
                        data::Message::file_transfer_request_received(
                            &transfer.remote_user,
                            query,
                            &transfer.filename,
                        )
                    }
                    file_transfer::Direction::Sent => {
                        data::Message::file_transfer_request_sent(
                            &transfer.remote_user,
                            query,
                            &transfer.filename,
                        )
                    }
                };

                let history_update = storage::Update::Message(
                    Some(server.clone()),
                    message_with_context,
                );

                storage.write(
                    vec![history_update],
                    clients,
                    &self.panes,
                    focused_window,
                    config,
                );

                Task::run(task, Message::FileTransfer)
            }
        }
    }

    fn from_data(
        data: data::Dashboard,
        storage: &mut storage::Manager,
        config: &Config,
        main_window: &Window,
    ) -> (Self, Task<Message>) {
        let panes = Panes::new(
            Panes::configuration(
                data.pane,
                &client::Map::default(),
                storage,
                config,
            ),
            &data.focus_buffer,
            main_window,
        );

        for (_, _, pane) in panes.iter() {
            if let Some(buffer::Upstream::Query(server, query)) = pane
                .buffer
                .data()
                .as_ref()
                .and_then(|buffer| buffer.upstream())
            {
                storage.show_in_sidebar(
                    history::Kind::Query(server.clone(), query.clone()),
                    true,
                );
            }
        }

        let (sidebar, sidebar_task) = Sidebar::new(data.sidebar.is_hidden());

        let mut dashboard = Self {
            panes,
            side_menu: sidebar,
            models: model::Manager::default(),
            last_changed: None,
            command_bar: None,
            command_bar_window: None,
            file_transfers: file_transfer::Manager::default(),
            theme_editor: None,
            previews: preview::Collection::default(),
            previews_cache: Arc::new(preview_cache(&config.preview)),
            server_icons: server_icon::Manager::default(),
            typing_animation: None,
            http_client: http_client_from_config(config).map(Arc::new),
            buffer_settings: data.buffer_settings.clone(),
            filehost: filehost::Manager::new(),
            reloading_config: false,
            pending_navigation: None,
        };

        let mut tasks = vec![sidebar_task.map(Message::Sidebar)];

        storage.restore_saved_buffers(
            data.buffers,
            &config.servers,
            config.sidebar.restore_on_launch,
        );

        for pane in data.popout_panes {
            // Popouts are only a single pane
            let pane_grid::Configuration::Pane(pane) = Panes::configuration(
                pane,
                &client::Map::default(),
                storage,
                config,
            ) else {
                continue;
            };

            if let Some(buffer) = pane.buffer.data() {
                tasks.push(dashboard.open_buffer(
                    buffer,
                    BufferAction::NewWindow,
                    &mut client::Map::default(),
                    storage,
                    config,
                ));
            }
        }

        let tasks = Task::batch(tasks).chain(dashboard.refocus_pane());

        (dashboard, tasks)
    }

    pub fn handle_file_drop(&mut self, path: PathBuf) -> Task<Message> {
        let Focus { window, pane } = self.panes.focus;

        let Some(pane_state) = self.panes.get(window, pane) else {
            return Task::none();
        };

        let msg = match &pane_state.buffer {
            Buffer::Channel(_) => Some(buffer::Message::Channel(
                buffer::channel::Message::FilesDropped(vec![path]),
            )),
            Buffer::Query(_) => Some(buffer::Message::Query(
                buffer::query::Message::FilesDropped(vec![path]),
            )),
            Buffer::Server(_) => Some(buffer::Message::Server(
                buffer::server::Message::FilesDropped(vec![path]),
            )),
            _ => None,
        };

        if let Some(msg) = msg {
            Task::done(Message::Pane(window, pane::Message::Buffer(pane, msg)))
        } else {
            Task::none()
        }
    }

    pub fn handle_notification_event(
        &mut self,
        event: notification::Event,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> Task<Message> {
        match event {
            notification::Event::NotificationResponse { action, buffer } => {
                // When an notification action is performed in Wayland the
                // application is not automatically brought forward.  Since
                // there is currently no interface to ensure the application is
                // activated with non-dismissal notification interactions,
                // request attention in order to do so (should be a noop in
                // other environments).

                let window_id = if let Some(buffer) = &buffer
                    && let Some((window, _, _)) =
                        self.panes.get_by_buffer(buffer)
                {
                    window
                } else {
                    self.panes.focus.window
                };

                let activate_application = iced::window::request_user_attention(
                    window_id,
                    Some(iced::window::UserAttention::Informational),
                );

                match action {
                    toast::Action::Dismiss => Task::none(),
                    toast::Action::ActivateApplication => activate_application,
                    toast::Action::OpenBuffer => {
                        if let Some(buffer) = buffer {
                            activate_application.chain(self.open_buffer(
                                buffer,
                                config.actions.notification.open_buffer,
                                clients,
                                storage,
                                config,
                            ))
                        } else {
                            activate_application
                        }
                    }
                }
            }
            notification::Event::RequestAttention { buffer } => {
                let window_id = if let Some(buffer) = buffer
                    && let Some((window, _, _)) =
                        self.panes.get_by_buffer(&buffer)
                {
                    window
                } else {
                    self.panes.focus.window
                };

                iced::window::request_user_attention(
                    window_id,
                    Some(iced::window::UserAttention::Informational),
                )
            }
        }
    }

    pub fn handle_window_event(
        &mut self,
        id: window::Id,
        event: window::Event,
        theme: &mut Theme,
        config: &Config,
    ) -> Task<Message> {
        if self.panes.popout.contains_key(&id) {
            match event {
                window::Event::CloseRequested => {
                    if self.command_bar_window == Some(id) {
                        *theme = theme.selected();
                        self.close_command_bar();
                    }

                    self.panes.popout.remove(&id);
                    return window::close(id);
                }
                window::Event::Focused => {
                    return self.focus_window_pane(id);
                }
                window::Event::Moved(_)
                | window::Event::Resized(_)
                | window::Event::Unfocused
                | window::Event::Opened { .. } => {}
                window::Event::FileHovered => {
                    self.filehost.file_being_hovered = true;
                }
                window::Event::FilesHoveredLeft => {
                    self.filehost.file_being_hovered = false;
                }
                window::Event::FileDropped(path) => {
                    self.filehost.file_being_hovered = false;
                    if config.filehost.file_drop() {
                        return self.handle_file_drop(path);
                    }
                }
            }
        } else if self.theme_editor.as_ref().is_some_and(|e| e.window == id) {
            match event {
                window::Event::CloseRequested => {
                    // Remove preview to discard it
                    *theme = theme.selected();

                    return self.close_theme_editor();
                }
                window::Event::Moved(_)
                | window::Event::Resized(_)
                | window::Event::Focused
                | window::Event::Unfocused
                | window::Event::Opened { .. }
                | window::Event::FileHovered
                | window::Event::FilesHoveredLeft
                | window::Event::FileDropped(_) => {}
            }
        }

        Task::none()
    }

    pub fn preview_theme_in_editor(
        &mut self,
        styles: theme::Styles,
        main_window: &Window,
        theme: &mut Theme,
        config: &Config,
    ) -> Task<Message> {
        *theme = theme.preview(data::Theme::new("Custom Theme".into(), styles));

        if let Some(editor) = &self.theme_editor {
            window::gain_focus(editor.window)
        } else {
            let (editor, task) = ThemeEditor::open(main_window, config);

            self.theme_editor = Some(editor);

            task.then(|_| Task::none())
        }
    }

    pub fn exit(
        &mut self,
        clients: &client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> Option<Task<Message>> {
        if storage
            .update_saved_buffers(clients, config.sidebar.restore_on_launch)
        {
            self.last_changed = Some(Instant::now());
        }

        let last_changed = self.last_changed.take();
        let dashboard = data::Dashboard {
            buffers: storage.saved_buffers(),
            ..data::Dashboard::from(&*self)
        };

        last_changed
            .is_some()
            .then_some(Task::perform(dashboard.save(), Message::DashboardSaved))
    }

    pub fn open_target(
        &mut self,
        server: Server,
        target: Target,
        clients: &mut client::Map,
        storage: &mut storage::Manager,
        buffer_action: BufferAction,
        config: &Config,
        join_channel_if_not_joined: bool,
    ) -> Task<Message> {
        match target {
            Target::Channel(channel) => {
                if join_channel_if_not_joined
                    && !clients.contains_channel(&server, &channel)
                {
                    clients.join(&server, slice::from_ref(&channel));
                }

                let buffer = data::Buffer::Upstream(buffer::Upstream::Channel(
                    server, channel,
                ));

                self.open_buffer(
                    buffer,
                    buffer_action,
                    clients,
                    storage,
                    config,
                )
            }
            Target::Query(query) => {
                let buffer = data::Buffer::Upstream(buffer::Upstream::Query(
                    server, query,
                ));

                self.open_buffer(
                    buffer,
                    buffer_action,
                    clients,
                    storage,
                    config,
                )
            }
        }
    }

    pub fn find_window_with_file_transfers(&mut self) -> Option<window::Id> {
        self.panes.iter().find_map(|(window_id, _, state)| {
            matches!(state.buffer, Buffer::FileTransfers(_))
                .then_some(window_id)
        })
    }

    pub fn has_pane_typing(
        &self,
        clients: &client::Map,
        in_focused_window: Option<window::Id>,
    ) -> bool {
        self.panes.iter().any(|(window, _, pane)| {
            pane.buffer.has_typing_activity(clients)
                && in_focused_window
                    .is_none_or(|focused_window| focused_window == window)
        })
    }

    pub fn has_sidebar_channel_typing(
        &self,
        clients: &client::Map,
        config: &Config,
    ) -> bool {
        config
            .sidebar
            .can_show_typing(config::sidebar::TypingBuffer::Channel)
            && clients.has_any_channel_typing()
    }

    pub fn has_sidebar_query_typing(
        &self,
        clients: &client::Map,
        config: &Config,
    ) -> bool {
        config
            .sidebar
            .can_show_typing(config::sidebar::TypingBuffer::Query)
            && clients.has_any_query_typing()
    }

    pub fn has_typing_activity(
        &self,
        clients: &client::Map,
        config: &Config,
        in_focused_window: Option<window::Id>,
    ) -> bool {
        config.can_show_any_typing()
            && (self.has_pane_typing(clients, in_focused_window)
                || self.has_sidebar_channel_typing(clients, config)
                || self.has_sidebar_query_typing(clients, config))
    }

    pub fn find_window_with_history(
        &mut self,
        kind: &history::Kind,
    ) -> Option<window::Id> {
        self.panes.find_window_with(kind)
    }

    pub fn find_window_with_server(
        &mut self,
        server: &Server,
    ) -> Option<window::Id> {
        self.panes.iter().find_map(|(window_id, _, state)| {
            state
                .buffer
                .server()
                .is_some_and(|pane_server| pane_server == *server)
                .then_some(window_id)
        })
    }

    pub fn is_theme_editor_window(&self, window_id: window::Id) -> bool {
        self.theme_editor
            .as_ref()
            .is_some_and(|theme_editor| theme_editor.window == window_id)
    }

    pub fn process_server_inputs_completion_and_notice(
        &mut self,
        server: &Server,
        clients: &client::Map,
        storage: &storage::Manager,
        config: &Config,
    ) {
        for buffer in self.panes.iter_mut().filter_map(|(_, _, state)| {
            state
                .buffer
                .server()
                .is_some_and(|pane_server| pane_server == *server)
                .then_some(&mut state.buffer)
        }) {
            buffer
                .process_input_completion_and_notice(clients, storage, config);
        }
    }

    fn main_window(&self) -> window::Id {
        self.panes.main_window
    }

    // URLs are filtered if there is no available preview client (an error) or
    // previews are disabled for the buffer (configuration)
    fn visible_preview_urls_with_preview_clients(
        &self,
        clients: &client::Map,
        config: &config::preview::Preview,
    ) -> HashMap<url::Url, Arc<reqwest::Client>> {
        let pane_map = |pane: &Pane| -> Vec<(url::Url, Arc<reqwest::Client>)> {
            let server = pane.buffer.server();

            let preview_client = if let Some(server) = server.as_ref()
                && clients.get_server_proxy_config(server).is_some()
            {
                clients.get_server_http_client(server)
            } else {
                self.http_client.clone()
            };

            let Some(preview_client) = preview_client else {
                return vec![];
            };

            if let Some(server) = server.as_ref()
                && let Some(target_ref) = pane.buffer.target_ref()
            {
                let casemapping =
                    clients.get_server_casemapping_or_default(server);

                if matches!(
                    config.card.visible(target_ref, server, casemapping),
                    config::preview::Visibility::None
                ) && matches!(
                    config.image.visible(target_ref, server, casemapping),
                    config::preview::Visibility::None
                ) {
                    return vec![];
                }
            }

            pane.visible_urls()
                .into_iter()
                .map(move |url| (url.clone(), preview_client.clone()))
                .collect()
        };

        self.panes
            .main
            .panes
            .values()
            .flat_map(pane_map)
            .chain(
                self.panes
                    .popout
                    .values()
                    .flat_map(|state| state.panes.values().flat_map(pane_map)),
            )
            .collect()
    }

    pub fn focused_buffer_name(&self, w: window::Id) -> Option<String> {
        if w == self.main_window() {
            self.panes
                .focus_history
                .front()
                .and_then(|pane| self.panes.get(w, *pane))
                .filter(|pane| !matches!(pane.buffer, Buffer::Empty))
                .map(|pane| pane.buffer.to_string())
        } else {
            self.panes.iter().find_map(|(win, _, pane)| {
                (win == w && !matches!(pane.buffer, Buffer::Empty))
                    .then(|| pane.buffer.to_string())
            })
        }
    }

    fn has_focused_pane_channel(
        &self,
        server: &Server,
        channel: &target::Channel,
    ) -> bool {
        self.panes
            .iter()
            .find(|(window, pane, _)| {
                self.panes.focus
                    == Focus {
                        window: *window,
                        pane: *pane,
                    }
            })
            .and_then(|(_, _, pane)| match pane.buffer.upstream() {
                Some(buffer::Upstream::Channel(
                    focused_server,
                    focused_channel,
                )) => Some((focused_server, focused_channel)),
                _ => None,
            })
            .is_some_and(|(focused_server, focused_channel)| {
                focused_server == server && focused_channel == channel
            })
    }

    pub fn open_pane_channels(&self) -> Vec<(&Server, &target::Channel)> {
        self.panes
            .iter()
            .filter_map(|(_, _, pane)| match pane.buffer.upstream() {
                Some(buffer::Upstream::Channel(server, channel)) => {
                    Some((server, channel))
                }
                _ => None,
            })
            .collect()
    }

    pub fn has_open_pane_channel(
        &self,
        server: &Server,
        channel: &target::Channel,
    ) -> bool {
        self.open_pane_channels()
            .iter()
            .any(|(open_server, open_channel)| {
                *open_server == server && *open_channel == channel
            })
    }

    fn save_config_editor(
        &self,
        only_if_focused: bool,
    ) -> Option<Task<Message>> {
        let config_editor = if only_if_focused {
            let Focus { window, pane } = self.panes.focus;

            self.panes
                .get(window, pane)
                .map(|state| (window, pane, state))
        } else {
            self.panes.get_by_buffer(&data::Buffer::Internal(
                data::buffer::Internal::ConfigEditor,
            ))
        };

        if let Some((window, pane, state)) = config_editor
            && matches!(
                &state.buffer,
                Buffer::ConfigEditor(editor)
                    if editor.has_unsaved_changes())
        {
            return Some(Task::done(Message::Pane(
                window,
                pane::Message::Buffer(
                    pane,
                    buffer::Message::ConfigEditor(
                        buffer::config_editor::Message::Save,
                    ),
                ),
            )));
        }

        None
    }

    fn save_config_editor_or_reload_config(&mut self) -> Task<Message> {
        if let Some(task) = self.save_config_editor(false) {
            task
        } else {
            self.reload_config()
        }
    }

    pub fn reload_config(&mut self) -> Task<Message> {
        if !self.reloading_config {
            self.reloading_config = true;

            Task::perform(Config::load(), Message::ConfigReloaded)
        } else {
            Task::none()
        }
    }
}

impl ChannelsContext for Dashboard {
    fn is_focused(
        &self,
        server: &data::Server,
        channel: &target::Channel,
    ) -> bool {
        self.has_focused_pane_channel(server, channel)
    }

    fn is_open(
        &self,
        server: &data::Server,
        channel: &target::Channel,
    ) -> bool {
        self.has_open_pane_channel(server, channel)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Focus {
    pub window: window::Id,
    pub pane: pane_grid::Pane,
}

impl<'a> From<&'a Dashboard> for data::Dashboard {
    fn from(dashboard: &'a Dashboard) -> Self {
        use pane_grid::Node;

        fn from_layout(
            panes: &pane_grid::State<Pane>,
            node: pane_grid::Node,
        ) -> data::Pane {
            match node {
                Node::Split {
                    axis, ratio, a, b, ..
                } => data::Pane::Split {
                    axis: match axis {
                        pane_grid::Axis::Horizontal => {
                            data::pane::Axis::Horizontal
                        }
                        pane_grid::Axis::Vertical => data::pane::Axis::Vertical,
                    },
                    ratio,
                    a: Box::new(from_layout(panes, *a)),
                    b: Box::new(from_layout(panes, *b)),
                },
                Node::Pane(pane) => panes
                    .get(pane)
                    .cloned()
                    .map_or(data::Pane::Empty, data::Pane::from),
            }
        }

        let layout = dashboard.panes.main.layout().clone();
        let focus = dashboard.panes.focus;

        data::Dashboard {
            pane: from_layout(&dashboard.panes.main, layout),
            popout_panes: dashboard
                .panes
                .popout
                .values()
                .map(|state| from_layout(state, state.layout().clone()))
                .collect(),
            buffer_settings: dashboard.buffer_settings.clone(),
            focus_buffer: dashboard.panes.iter().find_map(|(w, p, state)| {
                (w == focus.window && p == focus.pane)
                    .then_some(state.buffer.data())
                    .flatten()
            }),
            sidebar: if dashboard.side_menu.hidden {
                data::dashboard::Sidebar::Hidden
            } else {
                data::dashboard::Sidebar::Visible
            },
            buffers: vec![],
        }
    }
}

#[derive(Clone)]
pub struct Panes {
    main_window: window::Id,
    main: pane_grid::State<Pane>,
    popout: HashMap<window::Id, pane_grid::State<Pane>>,
    focus: Focus,
    focus_history: VecDeque<pane_grid::Pane>,
}

impl Panes {
    fn new(
        configuration: pane_grid::Configuration<Pane>,
        focus_buffer: &Option<data::Buffer>,
        main_window: &Window,
    ) -> Self {
        let main = pane_grid::State::with_configuration(configuration);

        let focus = main
            .iter()
            // This should never fail
            .find_map(|(pane, state)| {
                (state.buffer.data() == *focus_buffer).then_some(Focus {
                    window: main_window.id,
                    pane: *pane,
                })
            })
            // But if somehow it does, we just focus the "first" pane from the main window
            .unwrap_or_else(|| {
                let (_, pane) = pane_grid::State::new(());

                Focus {
                    window: main_window.id,
                    pane,
                }
            });

        Self {
            main_window: main_window.id,
            main,
            // Pop-outs are handled after the Dashboard is created, in order to utilize
            popout: HashMap::new(),
            focus,
            focus_history: VecDeque::from([focus.pane]),
        }
    }

    fn configuration(
        pane: data::Pane,
        clients: &client::Map,
        storage: &mut storage::Manager,
        config: &Config,
    ) -> pane_grid::Configuration<Pane> {
        match pane {
            data::Pane::Split { axis, ratio, a, b } => {
                pane_grid::Configuration::Split {
                    axis: match axis {
                        data::pane::Axis::Horizontal => {
                            pane_grid::Axis::Horizontal
                        }
                        data::pane::Axis::Vertical => pane_grid::Axis::Vertical,
                    },
                    ratio,
                    a: Box::new(Panes::configuration(
                        *a, clients, storage, config,
                    )),
                    b: Box::new(Panes::configuration(
                        *b, clients, storage, config,
                    )),
                }
            }
            data::Pane::Buffer { buffer } => {
                pane_grid::Configuration::Pane(Pane::new(Buffer::from_data(
                    buffer,
                    clients,
                    storage,
                    Size::default(),
                    config,
                )))
            }
            data::Pane::Empty => {
                pane_grid::Configuration::Pane(Pane::new(Buffer::empty()))
            }
        }
    }

    fn len(&self) -> usize {
        self.main.panes.len() + self.popout.len()
    }

    fn get(&self, window: window::Id, pane: pane_grid::Pane) -> Option<&Pane> {
        if self.main_window == window {
            self.main.get(pane)
        } else {
            self.popout.get(&window).and_then(|panes| panes.get(pane))
        }
    }

    fn get_focused(&self) -> Option<(window::Id, pane_grid::Pane, &Pane)> {
        let Focus { window, pane } = self.focus;
        self.get(window, pane).map(|state| (window, pane, state))
    }

    fn get_focused_mut(
        &mut self,
    ) -> Option<(window::Id, pane_grid::Pane, &mut Pane)> {
        let Focus { window, pane } = self.focus;
        self.get_mut(window, pane)
            .map(|state| (window, pane, state))
    }

    fn get_mut(
        &mut self,
        window: window::Id,
        pane: pane_grid::Pane,
    ) -> Option<&mut Pane> {
        if self.main_window == window {
            self.main.get_mut(pane)
        } else {
            self.popout
                .get_mut(&window)
                .and_then(|panes| panes.get_mut(pane))
        }
    }

    fn get_by_buffer(
        &self,
        buffer: &data::Buffer,
    ) -> Option<(window::Id, pane_grid::Pane, &Pane)> {
        self.iter().find(|(_, _, state)| {
            state.buffer.data().is_some_and(|b| b == *buffer)
        })
    }

    fn get_mut_by_buffer(
        &mut self,
        buffer: &data::Buffer,
    ) -> Option<(window::Id, pane_grid::Pane, &mut Pane)> {
        self.iter_mut().find(|(_, _, state)| {
            state.buffer.data().is_some_and(|b| b == *buffer)
        })
    }

    fn get_mut_by_history_kind(
        &mut self,
        kind: &history::Kind,
    ) -> Option<(window::Id, pane_grid::Pane, &mut Pane)> {
        self.iter_mut().find(|(_, _, state)| {
            state
                .buffer
                .data()
                .and_then(history::Kind::from_buffer)
                .is_some_and(|pane_kind| pane_kind == *kind)
        })
    }

    fn iter(
        &self,
    ) -> impl Iterator<Item = (window::Id, pane_grid::Pane, &Pane)> {
        self.main
            .iter()
            .map(move |(pane, state)| (self.main_window, *pane, state))
            .chain(self.popout.iter().flat_map(|(window_id, panes)| {
                panes.iter().map(|(pane, state)| (*window_id, *pane, state))
            }))
    }

    fn iter_visible(
        &self,
    ) -> impl Iterator<Item = (window::Id, pane_grid::Pane, &Pane)> {
        let maximized = self.main.maximized();

        self.main
            .iter()
            .filter_map(move |(pane, state)| {
                maximized
                    .is_none_or(|maximized| *pane == maximized)
                    .then_some((self.main_window, *pane, state))
            })
            .chain(self.popout.iter().flat_map(|(window_id, panes)| {
                panes.iter().map(|(pane, state)| (*window_id, *pane, state))
            }))
    }

    fn iter_mut(
        &mut self,
    ) -> impl Iterator<Item = (window::Id, pane_grid::Pane, &mut Pane)> {
        let main_window = self.main_window;

        self.main
            .iter_mut()
            .map(move |(pane, state)| (main_window, *pane, state))
            .chain(self.popout.iter_mut().flat_map(|(window_id, panes)| {
                panes
                    .iter_mut()
                    .map(|(pane, state)| (*window_id, *pane, state))
            }))
    }

    fn buffers_context_snapshot(&self) -> BuffersContextSnapshot {
        let Focus {
            window: focus_window,
            pane: focus_pane,
        } = self.focus;

        BuffersContextSnapshot {
            buffers: self
                .iter_visible()
                .filter_map(|(window, pane, state)| {
                    if let Some(kind) =
                        state.buffer.data().and_then(history::Kind::from_buffer)
                    {
                        let is_scrolled_to_bottom =
                            state.buffer.is_scrolled_to_bottom().is_some_and(
                                |is_scrolled_to_bottom| is_scrolled_to_bottom,
                            );

                        let buffer_context_snapshot =
                            if window == focus_window && pane == focus_pane {
                                let upstream = state
                                    .buffer
                                    .data()
                                    .and_then(data::Buffer::into_upstream);

                                BufferContextSnapshot::Focused {
                                    is_scrolled_to_bottom,
                                    upstream,
                                    window,
                                }
                            } else {
                                let in_focused_window = window == focus_window;

                                BufferContextSnapshot::Open {
                                    in_focused_window,
                                    is_scrolled_to_bottom,
                                    window,
                                }
                            };

                        Some((kind, buffer_context_snapshot))
                    } else {
                        None
                    }
                })
                .collect(),
        }
    }
}

fn all_upstream_buffers(
    servers: &server::Map,
    clients: &client::Map,
    models: &model::Manager,
) -> Vec<buffer::Upstream> {
    clients
        .servers()
        .sorted_by(|a, b| a.display_cmp(b))
        .flat_map(|server| {
            let config = servers.get(server);
            let targets =
                models.sidebar_targets(server, clients, config.as_deref());

            std::iter::once(buffer::Upstream::Server(server.clone()))
                .chain(targets.channels.into_iter().map(|(channel, _)| {
                    buffer::Upstream::Channel(server.clone(), channel.clone())
                }))
                .chain(targets.queries.into_iter().map(|nick| {
                    buffer::Upstream::Query(server.clone(), nick.clone())
                }))
        })
        .collect()
}

fn open_buffers(dashboard: &Dashboard) -> Vec<data::Buffer> {
    dashboard
        .panes
        .iter()
        .filter_map(|(_, _, pane)| pane.buffer.data())
        .collect()
}

fn open_upstream_buffers(dashboard: &Dashboard) -> Vec<buffer::Upstream> {
    dashboard
        .panes
        .iter()
        .filter_map(|(_, _, pane)| pane.buffer.upstream())
        .cloned()
        .collect()
}

fn closed_upstream_buffers(
    dashboard: &Dashboard,
    servers: &server::Map,
    clients: &client::Map,
) -> Vec<buffer::Upstream> {
    let open_buffers = open_upstream_buffers(dashboard);

    all_upstream_buffers(servers, clients, &dashboard.models)
        .into_iter()
        .filter(|buffer| !open_buffers.contains(buffer))
        .collect()
}

fn cycle_next_buffer(
    current: Option<&data::Buffer>,
    mut all: Vec<data::Buffer>,
    opened: &[data::Buffer],
) -> Option<data::Buffer> {
    all.retain(|buffer| Some(buffer) == current || !opened.contains(buffer));

    let next = || {
        let buffer = current?;
        let index = all.iter().position(|b| b == buffer)?;
        all.get(index + 1)
    };

    next().or_else(|| all.first()).cloned()
}

fn cycle_previous_buffer(
    current: Option<&data::Buffer>,
    mut all: Vec<data::Buffer>,
    opened: &[data::Buffer],
) -> Option<data::Buffer> {
    all.retain(|buffer| Some(buffer) == current || !opened.contains(buffer));

    let previous = || {
        let buffer = current?;
        let index = all.iter().position(|b| b == buffer).filter(|i| *i > 0)?;

        all.get(index - 1)
    };

    previous().or_else(|| all.last()).cloned()
}

fn cycle_next_unread_buffer(
    current: Option<&data::Buffer>,
    mut all: Vec<(data::Buffer, bool)>,
    opened: &[data::Buffer],
) -> Option<data::Buffer> {
    all.retain(|(buffer, _)| {
        Some(buffer) == current || !opened.contains(buffer)
    });

    let index = current
        .and_then(|buffer| all.iter().position(|(b, _)| b == buffer))
        .unwrap_or(all.len());

    let next_after = || {
        all.iter()
            .skip(index + 1)
            .find_map(|(b, has_unread)| has_unread.then_some(b))
    };

    let next_before = || {
        all.iter()
            .take(index)
            .find_map(|(b, has_unread)| has_unread.then_some(b))
    };

    next_after().or_else(|| next_before().or(None)).cloned()
}

fn cycle_previous_unread_buffer(
    current: Option<&data::Buffer>,
    mut all: Vec<(data::Buffer, bool)>,
    opened: &[data::Buffer],
) -> Option<data::Buffer> {
    all.retain(|(buffer, _)| {
        Some(buffer) == current || !opened.contains(buffer)
    });

    let index = current
        .and_then(|buffer| all.iter().rev().position(|(b, _)| b == buffer))
        .unwrap_or(all.len());

    let previous_before = || {
        all.iter()
            .rev()
            .skip(index + 1)
            .find_map(|(b, has_unread)| has_unread.then_some(b))
    };

    let previous_after = || {
        all.iter()
            .rev()
            .take(index)
            .find_map(|(b, has_unread)| has_unread.then_some(b))
    };

    previous_before()
        .or_else(|| previous_after().or(None))
        .cloned()
}

fn connect_server(
    server: Server,
    controllers: &mut stream::Map,
    servers: &server::Map,
) {
    if let Some(parent) = server.parent() {
        controllers.connect(&parent);
    }

    controllers.connect(&server);

    for bouncer_network in servers.get_bouncer_networks(&server) {
        controllers.connect(bouncer_network);
    }
}

fn http_client_from_config(config: &Config) -> Option<reqwest::Client> {
    let http_client = config::proxy::build_client(config.proxy.as_ref(), None);

    match http_client {
        Ok(http_client) => Some(http_client),
        Err(error) => {
            log::warn!(
                "Unable to build HTTP client, preview fetching and file upload disabled by default: {error}"
            );

            None
        }
    }
}

fn preview_cache(config: &config::Preview) -> cache::FileCache {
    let root = environment::cache_dir().join("previews");

    cache::FileCache::new(
        root,
        config.request.image_cache.max_size_bytes(),
        config.request.image_cache.trim_interval,
    )
}

impl BuffersContext for Panes {
    fn is_focused(&self, kind: &history::Kind) -> bool {
        let Some((kind_window, _)) =
            self.iter().find_map(|(window, _, state)| {
                state
                    .buffer
                    .data()
                    .and_then(history::Kind::from_buffer)
                    .is_some_and(|pane_kind| pane_kind == *kind)
                    .then_some((window, state))
            })
        else {
            return false;
        };

        self.get_focused()
            .is_some_and(|(focused_window, _, focused_pane)| {
                let is_focused_window = kind_window == focused_window;

                let focused_kind = focused_pane
                    .buffer
                    .data()
                    .and_then(history::Kind::from_buffer);
                let is_focused_pane = focused_kind.as_ref() == Some(kind);

                is_focused_window && is_focused_pane
            })
    }

    fn is_focused_and_at_bottom(&self, kind: &history::Kind) -> bool {
        let Some((kind_window, kind_pane)) =
            self.iter().find_map(|(window, _, state)| {
                state
                    .buffer
                    .data()
                    .and_then(history::Kind::from_buffer)
                    .is_some_and(|pane_kind| pane_kind == *kind)
                    .then_some((window, state))
            })
        else {
            return false;
        };

        if kind_pane
            .buffer
            .is_scrolled_to_bottom()
            .is_none_or(|is_scrolled_to_bottom| !is_scrolled_to_bottom)
        {
            return false;
        }

        self.get_focused()
            .is_some_and(|(focused_window, _, focused_pane)| {
                let is_focused_window = kind_window == focused_window;

                let focused_kind = focused_pane
                    .buffer
                    .data()
                    .and_then(history::Kind::from_buffer);
                let is_focused_pane = focused_kind.as_ref() == Some(kind);

                is_focused_window && is_focused_pane
            })
    }

    fn is_open_in_focused_window(&self, kind: &history::Kind) -> bool {
        let Some(kind_window) =
            self.iter_visible().find_map(|(window, _, state)| {
                state
                    .buffer
                    .data()
                    .and_then(history::Kind::from_buffer)
                    .is_some_and(|pane_kind| pane_kind == *kind)
                    .then_some(window)
            })
        else {
            return false;
        };

        self.get_focused()
            .is_some_and(|(focused_window, _, _)| kind_window == focused_window)
    }

    fn is_open_and_at_bottom_in_focused_window(
        &self,
        kind: &history::Kind,
    ) -> bool {
        let Some((kind_window, kind_pane)) =
            self.iter_visible().find_map(|(window, _, state)| {
                state
                    .buffer
                    .data()
                    .and_then(history::Kind::from_buffer)
                    .is_some_and(|pane_kind| pane_kind == *kind)
                    .then_some((window, state))
            })
        else {
            return false;
        };

        if kind_pane
            .buffer
            .is_scrolled_to_bottom()
            .is_none_or(|is_scrolled_to_bottom| !is_scrolled_to_bottom)
        {
            return false;
        }

        self.get_focused()
            .is_some_and(|(focused_window, _, _)| kind_window == focused_window)
    }

    fn is_open(&self, kind: &history::Kind) -> bool {
        self.iter_visible().any(|(_, _, state)| {
            state
                .buffer
                .data()
                .and_then(history::Kind::from_buffer)
                .is_some_and(|pane_kind| pane_kind == *kind)
        })
    }

    fn is_open_and_at_bottom(&self, kind: &history::Kind) -> bool {
        let Some(kind_pane) = self.iter_visible().find_map(|(_, _, state)| {
            state
                .buffer
                .data()
                .and_then(history::Kind::from_buffer)
                .is_some_and(|pane_kind| pane_kind == *kind)
                .then_some(state)
        }) else {
            return false;
        };

        kind_pane
            .buffer
            .is_scrolled_to_bottom()
            .is_some_and(|is_scrolled_to_bottom| is_scrolled_to_bottom)
    }

    fn focused_upstream_buffer(&self) -> Option<&data::buffer::Upstream> {
        self.get_focused()
            .and_then(|(_, _, pane)| pane.buffer.upstream())
    }

    fn find_window_with(
        &self,
        kind: &history::Kind,
    ) -> Option<iced::window::Id> {
        self.iter().find_map(|(window_id, _, state)| {
            state
                .buffer
                .data()
                .and_then(history::Kind::from_buffer)
                .is_some_and(|pane_kind| pane_kind == *kind)
                .then_some(window_id)
        })
    }

    fn open_pane_server_queries(&self, server: &Server) -> Vec<&target::Query> {
        self.iter()
            .filter_map(|(_, _, pane)| match pane.buffer.upstream() {
                Some(buffer::Upstream::Query(buffer_server, query))
                    if buffer_server == server =>
                {
                    Some(query)
                }
                _ => None,
            })
            .collect()
    }
}
