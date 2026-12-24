use data::client::{self, ChannelState, ClientsContext};
use data::history::filter::FilterChain;
use data::history::{self, model};
use data::user::{ChannelUsers, User};
use data::{Config, file_transfer, preview};
use iced::widget::text::Wrapping;
use iced::widget::{button, center, container, pane_grid, row, sensor, text};
use iced::{Length, Padding, Size, Task, Widget, padding};

use super::sidebar;
use crate::buffer::context_menu::ChannelsContext;
use crate::buffer::{self, Buffer};
use crate::widget::{Element, Renderer, tooltip};
use crate::{Theme, font, icon, theme, widget};

#[derive(Debug, Clone)]
pub enum Message {
    PaneClicked(pane_grid::Pane),
    PaneResized(pane_grid::ResizeEvent),
    PaneDragged(pane_grid::DragEvent),
    Buffer(pane_grid::Pane, buffer::Message),
    ClosePane,
    SplitPane(pane_grid::Axis),
    MaximizePane,
    ToggleShowUserList,
    ToggleShowTopic,
    Popout,
    Merge,
    ScrollToBottom,
    ScrollToBacklog,
    MarkAsRead,
    ClearBuffer,
    ContentResized(pane_grid::Pane, Size),
    Modal(pane_grid::Pane, super::modal::Message),
    CloseBufferModal(pane_grid::Pane),
}

#[derive(Clone, Debug)]
pub struct Pane {
    pub buffer: Buffer,
    pub size: Size,
    title_bar: TitleBar,
    pub modal: Option<super::modal::Modal>,
}

#[derive(Debug, Clone, Default)]
pub struct TitleBar {}

impl Pane {
    pub fn new(buffer: Buffer) -> Self {
        Self {
            buffer,
            size: Size::default(), // Will get set initially via `Message::Resized`
            title_bar: TitleBar::default(),
            modal: None,
        }
    }

    pub fn view<'a>(
        &'a self,
        id: pane_grid::Pane,
        panes: usize,
        maximized: bool,
        typing_animation: Option<&'a buffer::typing::Animation>,
        clients: &'a client::Map,
        file_transfers: &'a file_transfer::Manager,
        models: &'a model::Manager,
        previews: &'a preview::Collection,
        sidebar: &'a sidebar::Sidebar,
        filter_chain: FilterChain,
        config: &'a Config,
        theme: &'a Theme,
        settings: Option<&'a buffer::Settings>,
        is_focused_pane: bool,
        is_focused_window: bool,
        is_popout: bool,
        channels_context: &'a dyn ChannelsContext,
    ) -> widget::Content<
        'a,
        Message,
        impl Widget<Message, Theme, Renderer> + 'a,
        impl Widget<Message, Theme, Renderer> + 'a,
    > {
        let title: Element<'a, Message> = match &self.buffer {
            Buffer::Empty => text("").boxed(),
            Buffer::Channel(state) => {
                let raw_channel = state.target.as_str();
                let display_channel = if let Some(casing) =
                    config.buffer.channel.channel_name_casing
                {
                    let casemapping = clients
                        .get_server_casemapping_or_default(&state.server);
                    casing.apply(raw_channel, casemapping)
                } else {
                    raw_channel.to_owned()
                };

                let server = &state.server;

                let state_label =
                    match clients.channel_state(server, &state.target) {
                        ChannelState::Offline | ChannelState::Joining => {
                            Some("(Offline)")
                        }
                        ChannelState::Parted => Some("(History)"),
                        ChannelState::Joined => None,
                    };

                let state_text = state_label.map(|label| {
                    container(text(label).wrapping(Wrapping::None))
                        .padding(Padding::default().left(5))
                });

                row![
                    text(display_channel)
                        .style(theme::text::url)
                        .font_maybe(
                            theme::font_style::url(theme).map(font::get),
                        )
                        .wrapping(Wrapping::None)
                        .ellipsis(text::Ellipsis::End),
                    state_text,
                    if let Some(mode) =
                        clients.get_channel_mode(&state.server, &state.target)
                    {
                        let users = clients
                            .get_channel_users(&state.server, &state.target)
                            .map(ChannelUsers::len)
                            .unwrap_or_default();

                        text(format!(" ({mode}) @ {server} - {users} users"))
                            .wrapping(Wrapping::None)
                            .ellipsis(text::Ellipsis::End)
                    } else {
                        text(format!(" @ {server}"))
                            .wrapping(Wrapping::None)
                            .ellipsis(text::Ellipsis::End)
                    },
                ]
                .boxed()
            }
            Buffer::Server(state) => text(state.server.to_string())
                .style(|theme| theme::text::server(theme, None))
                .font_maybe(
                    theme::font_style::server(theme, None).map(font::get),
                )
                .wrapping(Wrapping::None)
                .ellipsis(text::Ellipsis::End)
                .boxed(),
            Buffer::Query(state) => query_title(
                &state.server,
                &state.target,
                clients,
                config,
                theme,
            ),
            Buffer::FileTransfers(_) => text("File Transfers")
                .wrapping(Wrapping::None)
                .ellipsis(text::Ellipsis::End)
                .boxed(),
            Buffer::ChannelDiscovery(state) => {
                let base = "Channel Discovery";
                if let Some(server) = state.server.as_ref() {
                    let base = format!("{base} @ {server}");
                    let channel_count = clients
                        .get_channel_discovery_manager(server)
                        .map(data::channel_discovery::Manager::amount_of_channels)
                        .unwrap_or_default();
                    if channel_count > 0 {
                        text(format!("{base} - {channel_count} channels"))
                            .wrapping(Wrapping::None)
                            .ellipsis(text::Ellipsis::End)
                            .boxed()
                    } else {
                        text(base)
                            .wrapping(Wrapping::None)
                            .ellipsis(text::Ellipsis::End)
                            .boxed()
                    }
                } else {
                    text(base)
                        .wrapping(Wrapping::None)
                        .ellipsis(text::Ellipsis::End)
                        .boxed()
                }
            }
            Buffer::Logs(_) => text("Logs")
                .wrapping(Wrapping::None)
                .ellipsis(text::Ellipsis::End)
                .boxed(),
            Buffer::Highlights(_) => text("Highlights")
                .wrapping(Wrapping::None)
                .ellipsis(text::Ellipsis::End)
                .boxed(),
            Buffer::ConfigEditor(_) => text("Config Editor")
                .wrapping(Wrapping::None)
                .ellipsis(text::Ellipsis::End)
                .boxed(),
            Buffer::ChannelMonitor(_) => text("Channel Monitor")
                .wrapping(Wrapping::None)
                .ellipsis(text::Ellipsis::End)
                .boxed(),
            Buffer::Search(state) => {
                let title = match state.result_count() {
                    Some(count) if state.has_more() => {
                        format!("Search - {count}+ results")
                    }
                    Some(1) => "Search - 1 result".to_string(),
                    Some(count) => format!("Search - {count} results"),
                    None => "Search".to_string(),
                };

                text(title)
                    .wrapping(Wrapping::None)
                    .ellipsis(text::Ellipsis::End)
                    .boxed()
            }
        };

        let title_bar = self.title_bar.view(
            &self.buffer,
            models,
            title,
            id,
            panes,
            maximized,
            clients,
            settings,
            !config.pane.always_show_title_bar_buttons,
            self.modal.is_some(),
            config.tooltips.show_for_buttons() && self.modal.is_none(),
            is_popout,
            config,
            theme,
        );

        let content = self
            .buffer
            .view(
                typing_animation,
                clients,
                file_transfers,
                models,
                previews,
                filter_chain,
                settings,
                config,
                theme,
                sidebar,
                is_focused_pane,
                is_focused_window,
                channels_context,
            )
            .map(move |msg| Message::Buffer(id, msg));

        let content = sensor(content)
            .on_resize(move |size| Message::ContentResized(id, size));

        let modal = self.modal.as_ref().map(|modal| {
            modal
                .view(config)
                .map(move |message| Message::Modal(id, message))
                .boxed()
        });

        let content = widget::modal(
            content,
            modal,
            move || Message::CloseBufferModal(id),
            0.2,
        );

        widget::Content::new(content)
            .style(move |theme| {
                theme::container::buffer(theme, is_focused_pane)
            })
            .title_bar(title_bar.style(theme::container::buffer_title_bar))
    }

    pub fn open_modal(
        &mut self,
        id: pane_grid::Pane,
        modal: super::modal::Modal,
    ) -> Task<Message> {
        let focus_task = modal
            .focus()
            .map(move |message| Message::Modal(id, message));

        self.modal = Some(modal);

        focus_task
    }

    pub fn close_buffer_modal(&mut self) {
        self.modal = None;
    }

    pub fn visible_urls(&self) -> Vec<&url::Url> {
        match &self.buffer {
            Buffer::Channel(channel) => {
                channel.scroll_view.visible_urls().collect()
            }
            Buffer::Query(query) => query.scroll_view.visible_urls().collect(),
            Buffer::Empty
            | Buffer::Server(_)
            | Buffer::FileTransfers(_)
            | Buffer::Logs(_)
            | Buffer::Highlights(_)
            | Buffer::ChannelDiscovery(_)
            | Buffer::ChannelMonitor(_)
            | Buffer::ConfigEditor(_)
            | Buffer::Search(_) => vec![],
        }
    }
}

impl TitleBar {
    fn view<'a>(
        &'a self,
        buffer: &Buffer,
        models: &'a model::Manager,
        title: Element<'a, Message>,
        id: pane_grid::Pane,
        panes: usize,
        maximized: bool,
        clients: &'a client::Map,
        settings: Option<&'a buffer::Settings>,
        only_show_controls_on_hover: bool,
        hide_controls: bool,
        show_tooltips: bool,
        is_popout: bool,
        config: &'a Config,
        theme: &'a Theme,
    ) -> widget::TitleBar<'a, Message, impl Widget<Message, Theme, Renderer> + 'a>
    {
        let maybe_buffer_kind =
            buffer.data().and_then(history::Kind::from_buffer);
        let can_mark_as_read = if let Some(kind) = &maybe_buffer_kind {
            models.can_mark_as_read(kind)
        } else {
            false
        };
        let has_unread = if let Some(kind) = &maybe_buffer_kind {
            models.has_unread(kind)
        } else {
            false
        };

        // Pane controls.
        let controls = row![
            if let Buffer::ConfigEditor(state) = &buffer {
                let is_dirty = state.has_unsaved_changes();

                let save_button = button(center(icon::checkmark()))
                    .padding(5)
                    .width(22)
                    .height(22)
                    .on_press_maybe(is_dirty.then_some(Message::Buffer(
                        id,
                        buffer::Message::ConfigEditor(
                            buffer::config_editor::Message::Save,
                        ),
                    )))
                    .style(move |theme, status| {
                        theme::button::secondary(theme, status, is_dirty)
                    });

                let save_button_with_tooltip = tooltip(
                    save_button,
                    show_tooltips.then(|| {
                        save_config_tooltip(
                            is_dirty,
                            &config.keyboard.config_editor_save,
                        )
                    }),
                    tooltip::Position::Bottom,
                    theme,
                );
                Some(save_button_with_tooltip)
            } else {
                None
            },
            if matches!(buffer, Buffer::ConfigEditor(_)) {
                let reload_button = button(center(icon::refresh()))
                    .padding(5)
                    .width(22)
                    .height(22)
                    .on_press(Message::Buffer(
                        id,
                        buffer::Message::ConfigEditor(
                            buffer::config_editor::Message::Refresh,
                        ),
                    ))
                    .style(|theme, status| {
                        theme::button::secondary(theme, status, false)
                    });

                let reload_button_with_tooltip = tooltip(
                    reload_button,
                    show_tooltips.then_some("Reload file from disk"),
                    tooltip::Position::Bottom,
                    theme,
                );
                Some(reload_button_with_tooltip)
            } else {
                None
            },
            if matches!(buffer, Buffer::ConfigEditor(_)) {
                let open_directory_button = button(center(icon::open()))
                    .padding(5)
                    .width(22)
                    .height(22)
                    .on_press(Message::Buffer(
                        id,
                        buffer::Message::ConfigEditor(
                            buffer::config_editor::Message::OpenDirectory,
                        ),
                    ))
                    .style(|theme, status| {
                        theme::button::secondary(theme, status, false)
                    });

                let open_directory_button_with_tooltip = tooltip(
                    open_directory_button,
                    show_tooltips.then_some("Open config directory"),
                    tooltip::Position::Bottom,
                    theme,
                );
                Some(open_directory_button_with_tooltip)
            } else {
                None
            },
            if matches!(buffer, Buffer::ConfigEditor(_)) {
                let open_config_file_button = button(center(icon::config()))
                    .padding(5)
                    .width(22)
                    .height(22)
                    .on_press(Message::Buffer(
                        id,
                        buffer::Message::ConfigEditor(
                            buffer::config_editor::Message::OpenConfigFile,
                        ),
                    ))
                    .style(|theme, status| {
                        theme::button::secondary(theme, status, false)
                    });

                let open_config_file_button_with_tooltip = tooltip(
                    open_config_file_button,
                    show_tooltips.then_some(
                        match config.keyboard.open_config_file.primary() {
                            Some(
                                keybind @ data::shortcut::KeyBind::Bind {
                                    ..
                                },
                            ) => {
                                format!("Open config file ({keybind})")
                            }
                            _ => "Open config file".to_string(),
                        },
                    ),
                    tooltip::Position::Bottom,
                    theme,
                );
                Some(open_config_file_button_with_tooltip)
            } else {
                None
            },
            if maybe_buffer_kind.is_some() {
                let mark_as_read_button = button(center(icon::mark_as_read()))
                    .padding(5)
                    .width(22)
                    .height(22)
                    .on_press_maybe(
                        can_mark_as_read.then_some(Message::MarkAsRead),
                    )
                    .style(move |theme, status| {
                        theme::button::secondary(theme, status, has_unread)
                    });

                let mark_as_read_button_with_tooltip = tooltip(
                    mark_as_read_button,
                    show_tooltips.then_some(if can_mark_as_read {
                        match config.keyboard.mark_as_read.primary() {
                            Some(
                                keybind @ data::shortcut::KeyBind::Bind {
                                    ..
                                },
                            ) => {
                                format!("Mark messages as read ({keybind})")
                            }
                            _ => "Mark messages as read".to_string(),
                        }
                    } else {
                        "No unread messages".to_string()
                    }),
                    tooltip::Position::Bottom,
                    theme,
                );
                Some(mark_as_read_button_with_tooltip)
            } else {
                None
            },
            {
                if maybe_buffer_kind.is_some() {
                    let can_scroll_to_bottom =
                        !buffer.is_scrolled_to_bottom().unwrap_or_default();
                    let scroll_to_bottom_button =
                        button(center(icon::scroll_to_bottom()))
                            .padding(5)
                            .width(22)
                            .height(22)
                            .on_press_maybe(
                                can_scroll_to_bottom
                                    .then_some(Message::ScrollToBottom),
                            )
                            .style(|theme, status| {
                                theme::button::secondary(theme, status, false)
                            });

                    let scroll_to_bottom_button_with_tooltip = tooltip(
                        scroll_to_bottom_button,
                        show_tooltips.then_some(if can_scroll_to_bottom {
                            match config.keyboard.scroll_to_bottom.primary() {
                                Some(
                                    keybind @ data::shortcut::KeyBind::Bind {
                                        ..
                                    },
                                ) => {
                                    format!("Scroll to bottom ({keybind})")
                                }
                                _ => "Scroll to bottom".to_string(),
                            }
                        } else {
                            "Already at bottom".to_string()
                        }),
                        tooltip::Position::Bottom,
                        theme,
                    );
                    Some(scroll_to_bottom_button_with_tooltip)
                } else {
                    None
                }
            },
            {
                if maybe_buffer_kind.is_some() {
                    let can_scroll_to_backlog = has_unread
                        || !config.buffer.backlog_separator.hide_when_all_read;
                    let scroll_to_backlog_button =
                        button(center(icon::scroll_to_backlog()))
                            .padding(5)
                            .width(22)
                            .height(22)
                            .on_press_maybe(
                                can_scroll_to_backlog
                                    .then_some(Message::ScrollToBacklog),
                            )
                            .style(|theme, status| {
                                theme::button::secondary(theme, status, false)
                            });

                    let scroll_to_backlog_button_with_tooltip = tooltip(
                        scroll_to_backlog_button,
                        show_tooltips.then_some(if can_scroll_to_backlog {
                            match config.keyboard.scroll_to_backlog.primary() {
                                Some(
                                    keybind @ data::shortcut::KeyBind::Bind {
                                        ..
                                    },
                                ) => {
                                    format!("Scroll to backlog ({keybind})")
                                }
                                _ => "Scroll to backlog".to_string(),
                            }
                        } else {
                            "No messages backlog".to_string()
                        }),
                        tooltip::Position::Bottom,
                        theme,
                    );
                    Some(scroll_to_backlog_button_with_tooltip)
                } else {
                    None
                }
            },
            {
                if maybe_buffer_kind.is_some() {
                    let clear_history_button = button(center(icon::eraser()))
                        .padding(5)
                        .width(22)
                        .height(22)
                        .on_press(Message::ClearBuffer)
                        .style(|theme, status| {
                            theme::button::secondary(theme, status, false)
                        });

                    let clear_history_button_with_tooltip = tooltip(
                        clear_history_button,
                        show_tooltips.then_some("Clear buffer"),
                        tooltip::Position::Bottom,
                        theme,
                    );
                    Some(clear_history_button_with_tooltip)
                } else {
                    None
                }
            },
            if let Buffer::Channel(state) = &buffer {
                if let Some(topic) =
                    clients.get_channel_topic(&state.server, &state.target)
                    && topic.content.is_some()
                {
                    let topic_enabled = settings.map_or(
                        config.buffer.channel.topic_banner.enabled,
                        |settings| settings.channel.topic_banner.enabled,
                    );

                    let topic_button = button(center(icon::topic()))
                        .padding(5)
                        .width(22)
                        .height(22)
                        .on_press(Message::ToggleShowTopic)
                        .style(move |theme, status| {
                            theme::button::secondary(
                                theme,
                                status,
                                topic_enabled,
                            )
                        });

                    let topic_button_with_tooltip = tooltip(
                        topic_button,
                        show_tooltips.then_some(if topic_enabled {
                            match config.keyboard.toggle_topic.primary() {
                                Some(
                                    keybind @ data::shortcut::KeyBind::Bind {
                                        ..
                                    },
                                ) => {
                                    format!("Hide topic banner ({keybind})")
                                }
                                _ => "Hide topic banner".to_string(),
                            }
                        } else {
                            match config.keyboard.toggle_topic.primary() {
                                Some(
                                    keybind @ data::shortcut::KeyBind::Bind {
                                        ..
                                    },
                                ) => {
                                    format!("Show topic banner ({keybind})")
                                }
                                _ => "Show topic banner".to_string(),
                            }
                        }),
                        tooltip::Position::Bottom,
                        theme,
                    );
                    Some(topic_button_with_tooltip)
                } else {
                    None
                }
            } else {
                None
            },
            if matches!(buffer, Buffer::Channel(_)) {
                let nicklist_enabled = settings.map_or(
                    config.buffer.channel.nicklist.enabled,
                    |settings| settings.channel.nicklist.enabled,
                );

                let nicklist_button = button(center(icon::people()))
                    .padding(5)
                    .width(22)
                    .height(22)
                    .on_press(Message::ToggleShowUserList)
                    .style(move |theme, status| {
                        theme::button::secondary(
                            theme,
                            status,
                            nicklist_enabled,
                        )
                    });

                let nicklist_button_with_tooltip = tooltip(
                    nicklist_button,
                    show_tooltips.then_some(if nicklist_enabled {
                        match config.keyboard.toggle_nick_list.primary() {
                            Some(
                                keybind @ data::shortcut::KeyBind::Bind {
                                    ..
                                },
                            ) => {
                                format!("Hide nicklist ({keybind})")
                            }
                            _ => "Hide nicklist".to_string(),
                        }
                    } else {
                        match config.keyboard.toggle_nick_list.primary() {
                            Some(
                                keybind @ data::shortcut::KeyBind::Bind {
                                    ..
                                },
                            ) => {
                                format!("Show nicklist ({keybind})")
                            }
                            _ => "Show nicklist".to_string(),
                        }
                    }),
                    tooltip::Position::Bottom,
                    theme,
                );
                Some(nicklist_button_with_tooltip)
            } else {
                None
            },
            if panes > 1 {
                let maximize_button = button(center(if maximized {
                    icon::restore()
                } else {
                    icon::maximize()
                }))
                .padding(5)
                .width(22)
                .height(22)
                .on_press(Message::MaximizePane)
                .style(move |theme, status| {
                    theme::button::secondary(theme, status, maximized)
                });

                let maximize_button_with_tooltip = tooltip(
                    maximize_button,
                    show_tooltips.then_some(if maximized {
                        match config.keyboard.restore_buffer.primary() {
                            Some(
                                keybind @ data::shortcut::KeyBind::Bind {
                                    ..
                                },
                            ) => {
                                format!("Restore ({keybind})")
                            }
                            _ => "Restore".to_string(),
                        }
                    } else {
                        match config.keyboard.maximize_buffer.primary() {
                            Some(
                                keybind @ data::shortcut::KeyBind::Bind {
                                    ..
                                },
                            ) => {
                                format!("Maximize ({keybind})")
                            }
                            _ => "Maximize".to_string(),
                        }
                    }),
                    tooltip::Position::Bottom,
                    theme,
                );
                Some(maximize_button_with_tooltip)
            } else {
                None
            },
            if is_popout {
                let merge_button = button(center(icon::popout()))
                    .padding(5)
                    .width(22)
                    .height(22)
                    .on_press(Message::Merge)
                    .style(|theme, status| {
                        theme::button::secondary(theme, status, true)
                    });

                let merge_button_with_tooltip = tooltip(
                    merge_button,
                    show_tooltips.then_some("Merge"),
                    tooltip::Position::Bottom,
                    theme,
                );
                Some(merge_button_with_tooltip)
            } else if panes > 1 {
                let popout_button = button(center(icon::popout()))
                    .padding(5)
                    .width(22)
                    .height(22)
                    .on_press(Message::Popout)
                    .style(|theme, status| {
                        theme::button::secondary(theme, status, false)
                    });

                let popout_button_with_tooltip = tooltip(
                    popout_button,
                    show_tooltips.then_some("Pop out"),
                    tooltip::Position::Bottom,
                    theme,
                );
                Some(popout_button_with_tooltip)
            } else {
                None
            },
            if !(is_popout || panes == 1 && matches!(buffer, Buffer::Empty)) {
                let close_button = button(center(icon::cancel()))
                    .padding(5)
                    .width(22)
                    .height(22)
                    .on_press(Message::ClosePane)
                    .style(|theme, status| {
                        theme::button::secondary(theme, status, false)
                    });

                let close_button_with_tooltip = tooltip(
                    close_button,
                    show_tooltips.then_some(
                        match config.keyboard.close_buffer.primary() {
                            Some(
                                keybind @ data::shortcut::KeyBind::Bind {
                                    ..
                                },
                            ) => {
                                format!("Close ({keybind})")
                            }
                            _ => "Close".to_string(),
                        },
                    ),
                    tooltip::Position::Bottom,
                    theme,
                );
                Some(close_button_with_tooltip)
            } else {
                None
            },
        ]
        .spacing(2);

        let title = container(title)
            .height(theme::resolve_line_height(&config.font).ceil().max(22.0))
            .padding([0, 4])
            .align_y(iced::alignment::Vertical::Center);

        let mut title_bar = widget::TitleBar::new(title).padding(6);

        if !only_show_controls_on_hover {
            title_bar = title_bar.always_show_controls();
        }

        if hide_controls {
            title_bar
        } else {
            title_bar.controls(pane_grid::Controls::new(controls))
        }
    }
}

fn save_config_tooltip(
    is_dirty: bool,
    keybinds: &data::shortcut::KeyBinds,
) -> String {
    if !is_dirty {
        return "No unsaved changes".to_string();
    }

    match keybinds.primary() {
        Some(keybind @ data::shortcut::KeyBind::Bind { .. }) => {
            format!("Save and reload config ({keybind})")
        }
        _ => "Save and reload config".to_string(),
    }
}

fn query_title<'a>(
    server: &'a data::Server,
    query: &'a data::target::Query,
    clients: &'a client::Map,
    config: &'a Config,
    theme: &'a Theme,
) -> Element<'a, Message> {
    let resolved_query = clients.resolve_query(server, query).unwrap_or(query);
    let user = User::from(data::user::Nick::from(resolved_query));
    let shared_channels = clients.get_user_channels(server, user.nickname());
    let current_user = shared_channels.iter().find_map(|channel| {
        clients.resolve_user_attributes(server, channel, &user)
    });

    let user_away_alpha = config
        .buffer
        .nickname
        .away
        .alpha(current_user.is_some_and(User::is_away));
    let user_is_offline = shared_channels.is_empty()
        && !clients
            .client(server)
            .is_some_and(|client| client.is_monitored_user_online(&user));
    let user_offline_style =
        config.buffer.nickname.offline.style(user_is_offline);
    let nickname_color_override = config
        .buffer
        .nickname
        .color_override(resolved_query.as_str());

    let state = if user_is_offline {
        Some(
            container(
                text("(Offline)").style(theme::text::secondary).font_maybe(
                    theme::font_style::secondary(theme).map(font::get),
                ),
            )
            .padding(Padding::default().left(5)),
        )
    } else {
        None
    };

    let nickname = text(resolved_query.as_str())
        .style(move |_| {
            theme::text::nickname(
                theme,
                &config.buffer.nickname.color,
                Some(user.seed()),
                nickname_color_override,
                user_away_alpha,
                user_offline_style,
            )
        })
        .font_maybe(
            theme::font_style::nickname(theme, user_is_offline).map(font::get),
        )
        .wrapping(Wrapping::None)
        .ellipsis(text::Ellipsis::End);

    row![
        nickname,
        current_user.and_then(User::accountname).map(
            |accountname| -> Element<'a, Message> {
                iced::widget::tooltip(
                    row![
                        icon::lock()
                            .size(theme::TEXT_SIZE - 2.0)
                            .style(move |_| {
                                theme::text::nickname(
                                    theme,
                                    &config.buffer.nickname.color,
                                    Some(resolved_query.as_str()),
                                    nickname_color_override,
                                    user_away_alpha,
                                    user_offline_style,
                                )
                            })
                            .line_height(1.0)
                            .wrapping(Wrapping::None)
                            .ellipsis(text::Ellipsis::End)
                    ]
                    .padding(padding::horizontal(4))
                    .align_y(iced::Alignment::Center),
                    container(
                        text(format!("Authenticated as {accountname}"))
                            .style(theme::text::secondary)
                            .line_height(
                                iced::widget::text::LineHeight::Relative(1.0),
                            )
                            .font_maybe(
                                theme::font_style::secondary(theme)
                                    .map(font::get),
                            )
                            .wrapping(Wrapping::None)
                            .ellipsis(text::Ellipsis::End),
                    )
                    .style(theme::container::tooltip)
                    .padding(8),
                )
                .position(crate::widget::tooltip::Position::Bottom)
                .delay(iced::time::Duration::ZERO)
                .boxed()
            }
        ),
        state,
        text(format!(" @ {server}"))
            .style(theme::text::buffer_title_bar)
            .font_maybe(
                theme::font_style::buffer_title_bar(theme).map(font::get)
            )
            .wrapping(Wrapping::None)
            .ellipsis(text::Ellipsis::End),
    ]
    .width(Length::Shrink)
    .align_y(iced::Alignment::Center)
    .boxed()
}

impl From<Pane> for data::Pane {
    fn from(pane: Pane) -> Self {
        let buffer = match pane.buffer {
            Buffer::Empty => return data::Pane::Empty,
            Buffer::Channel(state) => data::Buffer::Upstream(
                buffer::Upstream::Channel(state.server, state.target),
            ),
            Buffer::Server(state) => {
                data::Buffer::Upstream(buffer::Upstream::Server(state.server))
            }
            Buffer::Query(state) => data::Buffer::Upstream(
                buffer::Upstream::Query(state.server, state.target),
            ),
            Buffer::FileTransfers(_) => {
                data::Buffer::Internal(buffer::Internal::FileTransfers)
            }
            Buffer::Logs(_) => data::Buffer::Internal(buffer::Internal::Logs),
            Buffer::Highlights(_) => {
                data::Buffer::Internal(buffer::Internal::Highlights)
            }
            Buffer::ChannelMonitor(_) => {
                data::Buffer::Internal(buffer::Internal::ChannelMonitor)
            }
            Buffer::ChannelDiscovery(state) => data::Buffer::Internal(
                buffer::Internal::ChannelDiscovery(state.server.clone()),
            ),
            Buffer::ConfigEditor(_) => {
                data::Buffer::Internal(buffer::Internal::ConfigEditor)
            }
            Buffer::Search(state) => {
                data::Buffer::Internal(buffer::Internal::Search(
                    (!state.query.is_empty()).then_some(state.query),
                ))
            }
        };

        data::Pane::Buffer { buffer }
    }
}
