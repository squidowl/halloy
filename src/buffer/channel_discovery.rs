use data::client::{self, ClientsContext};
use data::dashboard::BufferAction;
use data::{
    Config, Server, User, channel_discovery, message, metadata, target,
};
use iced::widget::{
    self, button, center, column, container, operation, pick_list, row, rule,
    scrollable, span, text, text_input,
};
use iced::{Color, ContentFit, Length, Task, Widget, alignment, padding};

use crate::appearance::theme;
use crate::buffer::context_menu::{self, Context, UrlContext, UserContext};
use crate::widget::{
    Element, Renderer, message_content, selectable_rich_text, selectable_text,
};
use crate::{Theme, font, icon};

#[derive(Debug, Clone)]
pub enum Message {
    SelectServer(Server),
    SearchQuery(String),
    Link(message::Link),
    ContextMenu(context_menu::Message),
    SendUnsafeList(Server),
}

pub enum Event {
    SelectedServer(Server),
    OpenUrl(String),
    OpenChannelForServer(data::Server, target::Channel, BufferAction, bool),
    ContextMenu(context_menu::Event),
    SendUnsafeList(Server),
}

#[derive(Debug, Clone)]
pub struct ChannelDiscovery {
    pub server: Option<Server>,
    pub search_query: String,
    search_query_id: widget::Id,
    scrollable_id: widget::Id,
}

impl Default for ChannelDiscovery {
    fn default() -> Self {
        Self::new(None)
    }
}

impl ChannelDiscovery {
    pub fn new(server: Option<Server>) -> Self {
        Self {
            server,
            search_query: String::new(),
            search_query_id: widget::Id::unique(),
            scrollable_id: widget::Id::unique(),
        }
    }

    pub fn update(
        &mut self,
        message: Message,
        _config: &Config,
    ) -> (Task<Message>, Option<Event>) {
        match message {
            Message::ContextMenu(message) => (
                Task::none(),
                context_menu::update(message).map(Event::ContextMenu),
            ),
            Message::Link(link) => match link {
                message::Link::Url(url) => {
                    (Task::none(), Some(Event::OpenUrl(url)))
                }
                message::Link::Channel(
                    server,
                    channel,
                    buffer_action,
                    join,
                ) => (
                    Task::none(),
                    buffer_action.map(|buffer_action| {
                        Event::OpenChannelForServer(
                            server,
                            channel,
                            buffer_action,
                            join,
                        )
                    }),
                ),
                _ => (Task::none(), None),
            },
            Message::SearchQuery(query) => {
                let task = if query != self.search_query {
                    self.scroll_to_start()
                } else {
                    Task::none()
                };

                self.search_query = query;
                (task, None)
            }
            Message::SelectServer(server) => {
                self.server = Some(server.clone());

                (Task::none(), Some(Event::SelectedServer(server)))
            }
            Message::SendUnsafeList(server) => {
                (Task::none(), Some(Event::SendUnsafeList(server)))
            }
        }
    }

    pub fn focus(&self) -> Task<Message> {
        let search_query_id = self.search_query_id.clone();

        operation::is_focused(search_query_id.clone()).then(move |is_focused| {
            if is_focused {
                Task::none()
            } else {
                operation::focus(search_query_id.clone())
            }
        })
    }

    pub fn scroll_to_start(&self) -> Task<Message> {
        operation::scrollable::snap_to(
            self.scrollable_id.clone(),
            scrollable::RelativeOffset::START,
            operation::Animation::Instant,
        )
    }

    pub fn scroll_to_end(&self) -> Task<Message> {
        operation::scrollable::snap_to(
            self.scrollable_id.clone(),
            scrollable::RelativeOffset::END,
            operation::Animation::Instant,
        )
    }
}

pub fn view<'a>(
    state: &'a ChannelDiscovery,
    clients: &'a client::Map,
    config: &'a Config,
    theme: &'a Theme,
    channels_context: &'a dyn context_menu::ChannelsContext,
) -> impl Widget<Message, Theme, Renderer> + 'a {
    let manager = state
        .server
        .as_ref()
        .and_then(|server| clients.get_channel_discovery_manager(server));

    let chantypes =
        clients.get_maybe_server_chantypes_or_default(state.server.as_ref());

    let selected_server = state.server.as_ref();

    let header = container(
        column![
            row![
                pick_list(
                    selected_server,
                    clients.servers().cloned().collect::<Vec<_>>(),
                    Server::to_string
                )
                .on_select(Message::SelectServer)
                .placeholder("Select server"),
                text_input("Search...", &state.search_query)
                    .id(state.search_query_id.clone())
                    .style(move |theme, status| {
                        // Show the disabled text_input as active, since we only
                        // expect it to be disabled when moving panes (and that
                        // disabling does not need to be indicated to the user)
                        if matches!(status, text_input::Status::Disabled)
                            && selected_server.is_some()
                        {
                            theme::text_input::primary(
                                theme,
                                text_input::Status::Active,
                            )
                        } else {
                            theme::text_input::primary(theme, status)
                        }
                    })
                    .on_input_maybe(
                        selected_server
                            .map(|_| |query| Message::SearchQuery(query))
                    ),
            ]
            .spacing(8)
            .padding(padding::top(8)),
            container(rule::horizontal(1)).width(Length::Fill)
        ]
        .spacing(8),
    )
    .padding(padding::horizontal(4))
    .width(Length::Fill);

    let data = match (manager, selected_server) {
        (Some(manager), Some(server)) => {
            let items = manager.items(&state.search_query, chantypes);
            if items.is_empty() {
                if clients.get_server_is_connected(server)
                    && !clients.get_server_supports_list(server)
                {
                    container(center(unsafe_list_view(server, theme)).boxed())
                } else {
                    let reason = if !clients.get_server_is_connected(server) {
                        "Disconnected from server"
                    } else {
                        match manager.status {
                            Some(channel_discovery::Status::Updated(_)) => {
                                "No channels found"
                            }
                            _ => "...",
                        }
                    };

                    container(
                        center(
                            text(reason)
                                .style(theme::text::secondary)
                                .font_maybe(
                                    theme::font_style::secondary(theme)
                                        .map(font::get),
                                ),
                        )
                        .boxed(),
                    )
                }
            } else {
                container(
                    channel_list_view(
                        state.scrollable_id.clone(),
                        items,
                        server,
                        clients,
                        config,
                        theme,
                        channels_context,
                    )
                    .boxed(),
                )
            }
        }
        _ => container(
            center(
                column![
                    icon::channel_discovery()
                        .width(Length::Shrink)
                        .content_fit(ContentFit::Contain)
                        .height(theme::TEXT_SIZE + 3.0)
                        .style(theme::text::secondary),
                    text("Select a server")
                        .style(theme::text::secondary)
                        .font_maybe(
                            theme::font_style::secondary(theme).map(font::get)
                        ),
                ]
                .spacing(8)
                .align_x(iced::Alignment::Center),
            )
            .boxed(),
        ),
    }
    .width(Length::Fill)
    .height(Length::Fill);

    let content = column![header, data].spacing(1).padding([2, 2]);

    container(content).width(Length::Fill).height(Length::Fill)
}

fn channel_list_view<'a>(
    scrollable_id: widget::Id,
    items: Vec<(&'a String, &'a message::Content, &'a usize)>,
    server: &'a Server,
    clients: &'a client::Map,
    config: &'a Config,
    theme: &'a Theme,
    channels_context: &'a dyn context_menu::ChannelsContext,
) -> Element<'a, Message> {
    let channel_list = items
        .into_iter()
        .enumerate()
        .map(|(idx, (channel, topic_content, user_count))| {
            let channel_text = selectable_rich_text::<
                _,
                message::Link,
                context_menu::Entry,
                _,
                _,
            >(vec![
                span(channel.as_str())
                    .font_maybe(
                        theme.styles().buffer.url.font_style.map(font::get),
                    )
                    .color(theme.styles().buffer.url.color)
                    .link(message::Link::Channel(
                        server.clone(),
                        target::Channel::from_str(
                            channel.as_str(),
                            clients.get_server_chantypes_or_default(server),
                            clients.get_server_casemapping_or_default(server),
                        ),
                        config
                            .actions
                            .buffer
                            .click_channel_discovery
                            .buffer_action(),
                        config
                            .actions
                            .buffer
                            .click_channel_discovery
                            .join(),
                    )),
            ])
            .on_link(|link, click| {
                click.is_primary().then(|| Message::Link(link))
            })
            .context_menu(
                move |link| {
                    context_menu::Entry::link_list(
                        link,
                        Option::<fn(&User) -> Vec<context_menu::Entry>>::None,
                        Option::<fn(&str) -> Vec<context_menu::Entry>>::None,
                        Some(|server, channel| {
                            context_menu::Entry::channel_list(
                                channels_context.is_open(server, channel),
                                channels_context.is_focused(server, channel),
                            )
                        }),
                    )
                },
                move |link, entry, length| {
                    entry
                        .view(
                            Context::link(
                                link,
                                None,
                                Option::<fn(&User) -> UserContext>::None,
                                Option::<fn(&str) -> UrlContext>::None,
                                Some(|server, channel|  {
                                        channels_context
                                            .channel_context(server, channel, None)
                                }),
                            ),
                            length,
                            config,
                            theme,
                            false,
                        )
                        .map(Message::ContextMenu).boxed()
                },
            );
            let user_count_text =
                selectable_text(format!("{user_count} users"))
                    .style(theme::selectable_text::timestamp);

            let has_topic = topic_content.text().is_empty();
            let topic_text = if has_topic {
                None
            } else {
                Some(message_content::with_context(
                    topic_content,
                    &[],
                    server,
                    metadata::EMPTY,
                    clients.get_server_chantypes_or_default(server),
                    clients.get_server_casemapping_or_default(server),
                    theme,
                    Message::Link,
                    |url| Message::Link(message::Link::Url(url)),
                    None,
                    theme::selectable_text::topic,
                    theme::font_style::topic,
                    Option::<fn(Color) -> Color>::None,
                    move |link| {
                        context_menu::Entry::link_list(
                            link,
                            Option::<fn(&User) -> Vec<context_menu::Entry>>::None,
                            Some(|_| context_menu::Entry::url_list(None)),
                            Some(|server, channel| {
                                context_menu::Entry::channel_list(
                                    channels_context.is_open(server, channel),
                                    channels_context.is_focused(server, channel),
                                )
                            }),
                        )
                    },
                    move |link, entry, length| {
                        entry
                            .view(
                                Context::link(
                                    link,
                                    None,
                                    Option::<fn(&User) -> UserContext>::None,
                                    Some(|url| UrlContext {
                                        url,
                                        message: None,
                                    }),
                                    Some(|server, channel| {
                                        channels_context
                                            .channel_context(server, channel, None)
                                    }),
                                ),
                                length,
                                config,
                                theme,
                                false,
                            )
                            .map(Message::ContextMenu).boxed()
                    },
                    None,
                    config,
                    None,
                    None,
                ))
            };

            container(column![
                row![channel_text, selectable_text(" "), user_count_text,],
                topic_text,
            ])
            .padding(padding::top(6).bottom(6).right(4).left(8))
            .width(Length::Fill)
            .align_y(alignment::Vertical::Center)
            .style(move |theme| theme::container::table(theme, idx))
            .boxed()
        })
        .collect::<Vec<_>>();

    scrollable(column(channel_list).spacing(0))
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::default()
                .width(config.pane.scrollbar.width)
                .scroller_width(config.pane.scrollbar.scroller_width),
        ))
        .style(if config.pane.scrollbar.hidden {
            theme::scrollable::hidden
        } else {
            theme::scrollable::primary
        })
        .id(scrollable_id)
        .boxed()
}

fn unsafe_list_view<'a>(
    server: &'a Server,
    theme: &'a Theme,
) -> Element<'a, Message> {
    column![
        text(
            "Server does not register SAFELIST support\n\
             Requesting channels may disconnect you"
        )
        .align_x(alignment::Horizontal::Center)
        .style(theme::text::secondary)
        .font_maybe(theme::font_style::secondary(theme).map(font::get)),
        button(text("Fetch Channels"))
            .style(|theme, status| theme::button::secondary(
                theme, status, false
            ))
            .on_press(Message::SendUnsafeList(server.clone()))
    ]
    .spacing(8)
    .align_x(iced::Alignment::Center)
    .boxed()
}
