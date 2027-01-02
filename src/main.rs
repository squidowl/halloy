#![allow(clippy::large_enum_variant, clippy::too_many_arguments)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appearance;
mod audio;
mod buffer;
mod emoji;
mod event;
mod filehost;
mod font;
mod icon;
mod image_animation;
mod logger;
mod modal;
mod notification;
mod open_url;
mod platform_specific;
mod screen;
mod stream;
mod system;
mod unix_signal;
mod url;
mod widget;
mod window;

use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, mem};

use appearance::{Theme, theme};
use data::buffer::{
    BuffersContext, BuffersContextSnapshot, EMPTY_BUFFERS_CONTEXT,
};
use data::client::{self, ClientsContext};
use data::config::{self, Config, Runtime, runtime};
use data::history::filter::FilterChain;
use data::history::{self, storage};
use data::message::source::Status;
use data::message::{self, Broadcast, broadcast};
use data::rate_limit::TokenPriority;
use data::target::Target;
use data::user::Nick;
use data::version::Version;
use data::{Notification, Server, Url, User, environment, server, version};
use hashbrown::HashSet;
use iced::widget::text::LineHeight;
use iced::widget::{Space, container};
use iced::{Length, Subscription, Task, Widget, padding};
use screen::{dashboard, help, welcome};
use tokio_stream::wrappers::ReceiverStream;

use self::event::{Event, events};
use self::modal::Modal;
use self::notification::Notifications;
use self::window::Window;
use crate::widget::Renderer;

pub fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args();
    args.next();

    let version = args.next().is_some_and(|s| s == "--version" || s == "-V");

    if version {
        println!("halloy {}", environment::formatted_version());

        return Ok(());
    }

    let destination = data::Url::find_in(std::env::args());
    if let Some(loc) = &destination
        && ipc::connect_and_send(loc.to_string())
    {
        return Ok(());
    }

    std::fs::create_dir_all(environment::data_dir())?;
    let instance_lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(environment::data_dir().join("history.lock"))?;
    instance_lock.try_lock().map_err(|error| {
        format!(
            "Cannot start Halloy; another instance may be using the same data directory: {error}"
        )
    })?;

    // Prepare crypto provider before any TLS config is built.
    irc::connection::prepare();

    // Prepare notifications.
    notification::prepare();

    let logs_config = Config::load_logs().unwrap_or_default();

    // spin up a single-threaded tokio runtime to run the
    // config loading tasks to completion we don't want to wrap our whole
    // program with a runtime since iced starts its own.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    let log_stream = logger::setup(logs_config).expect("setup logging");
    log::info!("halloy {} has started", environment::formatted_version());
    log::info!("config dir: {:?}", environment::config_dir());
    log::info!("data dir: {:?}", environment::data_dir());

    let (config_load, window_load) = {
        rt.block_on(async {
            let config = Config::load().await;
            let window = data::Window::load().await;

            (config, window)
        })
    };

    // Futures have only been run via block_on, so we should be able to
    // shutdown_background without leaks
    rt.shutdown_background();

    // If the config fails to load, then attempt to load the font alone
    // in order to provide UI as close to configured as possible.
    // Particularly of use while the font cannot be changed while
    // the application is running.
    let font_config = config_load
        .as_ref()
        .ok()
        .map(|config| config.font.clone())
        .or_else(Config::load_font)
        .unwrap_or_default();

    // DANGER ZONE - font must be set using config
    // before we do any iced related stuff w/ it
    font::set(&font_config);

    let settings = settings(&config_load, &font_config);
    let log_stream = Mutex::new(Some(log_stream));

    //tarkah: guess we need to move some stuff into the Halloy::new now.
    iced::daemon(
        move || {
            let log_stream = log_stream
                .lock()
                .unwrap()
                .take()
                .expect("will only panic if using iced_devtools");

            Halloy::new(
                config_load.clone(),
                window_load.clone(),
                destination.clone(),
                log_stream,
                // we start with an unspecified mode because we are guaranteed to
                // receive a message from mundy containing the correct mode on startup.
                appearance::Mode::Unspecified,
            )
        },
        Halloy::update,
        Halloy::view,
    )
    .title(Halloy::title)
    .theme(Halloy::theme)
    .scale_factor(Halloy::scale_factor)
    .subscription(Halloy::subscription)
    .settings(settings)
    .run()
    .inspect_err(|err| log::error!("{err}"))?;

    Ok(())
}

fn settings(
    config_load: &Result<Config, config::Error>,
    font_config: &config::Font,
) -> iced::Settings {
    let default_text_size =
        font_config.size.map_or(theme::TEXT_SIZE, f32::from);

    let line_height =
        font_config.line_height.map_or_default(LineHeight::Relative);

    let runtime = config_load
        .as_ref()
        .map_or_else(|_| Runtime::default(), |config| config.runtime);

    iced::Settings {
        font: font::PRIMARY.clone().into(),
        text_size: default_text_size.into(),
        line_height,
        backend: backend_from_config(runtime.backend),
        power_preference: power_preference_from_config(
            runtime.power_preference,
        ),
        id: None,
        antialiasing: runtime.antialiasing,
        fonts: font::load(),
        vsync: runtime.vsync,
        metrics_hinting: runtime.metrics_hinting,
    }
}

fn backend_from_config(backend: runtime::Backend) -> iced::Backend {
    match backend {
        runtime::Backend::Best => iced::Backend::Best,
        runtime::Backend::Hardware(api) => iced::Backend::Hardware(match api {
            runtime::HardwareApi::Best => iced::backend::Api::Best,
            runtime::HardwareApi::Vulkan => iced::backend::Api::Vulkan,
            runtime::HardwareApi::Metal => iced::backend::Api::Metal,
            runtime::HardwareApi::DirectX12 => iced::backend::Api::DirectX12,
            runtime::HardwareApi::OpenGL => iced::backend::Api::OpenGL,
            runtime::HardwareApi::WebGPU => iced::backend::Api::WebGPU,
        }),
        runtime::Backend::Software => iced::Backend::Software,
    }
}

fn power_preference_from_config(
    power_preference: runtime::PowerPreference,
) -> iced::PowerPreference {
    match power_preference {
        runtime::PowerPreference::None => iced::PowerPreference::None,
        runtime::PowerPreference::LowPower => iced::PowerPreference::LowPower,
        runtime::PowerPreference::HighPerformance => {
            iced::PowerPreference::HighPerformance
        }
    }
}

fn configure_runtime(runtime: Runtime) -> Task<Message> {
    iced::backend::configure(iced::backend::Settings {
        backend: backend_from_config(runtime.backend),
        power_preference: power_preference_from_config(
            runtime.power_preference,
        ),
        antialiasing: runtime.antialiasing,
        vsync: runtime.vsync,
    })
    .map(Message::RuntimeConfigured)
}

fn handle_irc_error(e: anyhow::Error) {
    log::error!("{e:#}");
}

struct Halloy {
    version: Version,
    screen: Screen,
    current_mode: appearance::Mode,
    theme: Theme,
    config: Config,
    storage: storage::Manager,
    clients: client::Map,
    servers: server::Map,
    controllers: stream::Map,
    modal: Option<Modal>,
    main_window: Window,
    focused_window: Option<window::Id>,
    pending_logs: Vec<data::log::Record>,
    notifications: Notifications,
    power: system::State,
}

impl Halloy {
    fn modal_for_missing_keyring_password(
        error: &config::Error,
    ) -> Option<Modal> {
        match error {
            config::Error::MissingKeyringPasswordEntry {
                label,
                context,
                key,
            } => Some(Modal::KeyringPassword(
                modal::keyring_password::KeyringPassword::new(
                    label.clone(),
                    context.clone(),
                    key.clone(),
                ),
            )),
            _ => None,
        }
    }

    pub fn load_from_state(
        main_window: window::Id,
        config_load: Result<Config, config::Error>,
        current_mode: appearance::Mode,
    ) -> (Halloy, Task<Message>) {
        let main_window = Window::new(main_window);

        let modal = config_load
            .as_ref()
            .err()
            .and_then(Self::modal_for_missing_keyring_password);

        let load_dashboard = |storage: &mut storage::Manager,
                              config: &Config| {
            match data::Dashboard::load() {
                Ok(dashboard) => screen::Dashboard::restore(
                    dashboard,
                    storage,
                    config,
                    &main_window,
                ),
                Err(error) => {
                    if data::Dashboard::exists().is_ok_and(|exists| exists) {
                        log::warn!("failed to load dashboard: {error}");
                    } else {
                        // Most likely this means it is the user's first launch,
                        // downgrade severity to info
                        log::info!("failed to load dashboard: {error}");
                    }

                    screen::Dashboard::empty(&main_window, config)
                }
            }
        };

        let (screen, servers, storage, history_stream, config, commands) =
            match config_load {
                Ok(config) => {
                    let mut servers: server::Map =
                        config.servers.clone().into();
                    servers.set_order(config.sidebar.order_by);

                    let (mut storage, storage_stream) =
                        storage::Manager::new(&config);

                    storage.set_filters(
                        &servers,
                        &client::Map::default(),
                        &config.buffer,
                    );

                    storage
                        .set_reroute_rules(&servers, &client::Map::default());

                    let (mut screen, mut commands) =
                        load_dashboard(&mut storage, &config);

                    commands = commands
                        .chain(screen.request_override_server_icons(&servers));

                    (
                        Screen::Dashboard(screen),
                        servers,
                        storage,
                        storage_stream,
                        config,
                        commands.map(Message::Dashboard),
                    )
                }
                // Show regular welcome screen for new users.
                Err(config::Error::ConfigMissing) => {
                    let config = Config::default();

                    let (storage, storage_stream) =
                        storage::Manager::new(&config);

                    (
                        Screen::Welcome(screen::Welcome::default()),
                        server::Map::default(),
                        storage,
                        storage_stream,
                        config,
                        Task::none(),
                    )
                }
                Err(error) => {
                    // If the config file is not missing but could not be loaded,
                    // then use the loaded font config (or default, if the font
                    // config also failed to load).
                    let config = Config {
                        font: Config::load_font().unwrap_or_default(),
                        ..Config::default()
                    };

                    let (storage, storage_stream) =
                        storage::Manager::new(&config);

                    (
                        Screen::Help(screen::Help::new(error)),
                        server::Map::default(),
                        storage,
                        storage_stream,
                        config,
                        Task::none(),
                    )
                }
            };

        let (notifications, notification_stream) = Notifications::new(&config);

        let commands = Task::batch(vec![
            history_stream.map(Message::History),
            notification_stream.map(Message::Notification),
            commands,
        ]);

        (
            Halloy {
                version: Version::new(),
                screen,
                current_mode,
                theme: current_mode.theme(&config.appearance.selected).into(),
                storage,
                clients: client::Map::default(),
                servers,
                controllers: stream::Map::default(),
                config,
                modal,
                main_window,
                focused_window: None,
                pending_logs: vec![],
                notifications,
                power: system::State::default(),
            },
            commands,
        )
    }
}

pub enum Screen {
    Dashboard(screen::Dashboard),
    Help(screen::Help),
    Welcome(screen::Welcome),
    Exit {
        pending_window_settings_save: bool,
        pending_dashboard_save: bool,
        pending_marked_read_on_exit: bool,
        pending_server_removals: HashSet<Server>,
        buffers_context: BuffersContextSnapshot,
        pending_history_exit: bool,
    },
}

impl Screen {
    fn buffers_context(&self) -> &dyn BuffersContext {
        match self {
            Screen::Dashboard(dashboard) => dashboard.buffers_context(),
            Screen::Exit {
                buffers_context, ..
            } => buffers_context,
            _ => &*EMPTY_BUFFERS_CONTEXT,
        }
    }

    fn buffers_context_snapshot(&self) -> BuffersContextSnapshot {
        match self {
            Screen::Dashboard(dashboard) => {
                dashboard.buffers_context_snapshot()
            }
            Screen::Exit {
                buffers_context, ..
            } => buffers_context.clone(),
            _ => BuffersContextSnapshot::empty(),
        }
    }
}

#[derive(Debug)]
pub enum Message {
    AppearanceReloaded(data::appearance::Appearance),
    ScreenConfigReloaded(Result<Config, config::Error>),
    Dashboard(dashboard::Message),
    Stream(stream::Update),
    Help(help::Message),
    Welcome(welcome::Message),
    Event(window::Id, Event),
    Tick(Instant),
    AnimationTick(Instant),
    Version(Option<String>),
    Modal(modal::Message),
    RouteReceived(String),
    AppearanceChange(appearance::Mode),
    Window(window::Id, window::Event),
    WindowSettingsSaved(Result<(), window::Error>),
    WindowMaximizeChecked(bool),
    Logging(Vec<logger::Record>),
    OnConnect(Server, client::on_connect::Event),
    UnixSignal(i32),
    ConfigReloaded(Result<Config, config::Error>),
    RuntimeConfigured(Result<(), iced::backend::Error>),
    SystemInformation(iced::system::Information),
    Notification(notification::Event),
    System(system::Event),
    History(Vec<storage::Event>),
    Client(client::Message),
}

impl Halloy {
    fn save_main_window_settings(&self) -> Task<Message> {
        let main_window = self.main_window;

        // In multi-monitor layouts with a display above or offset from the
        // primary, `Moved` events can be missed. Query the current position
        // before saving.
        iced::window::position(main_window.id).then(move |position| {
            let mut main_window = main_window;
            if let Some(position) = position {
                main_window.position = Some(position);
            }

            Task::perform(
                data::Window::from(main_window).save(),
                Message::WindowSettingsSaved,
            )
        })
    }

    fn new(
        config_load: Result<Config, config::Error>,
        window_load: Result<data::Window, window::Error>,
        url_received: Option<data::Url>,
        log_stream: ReceiverStream<Vec<logger::Record>>,
        current_mode: appearance::Mode,
    ) -> (Halloy, Task<Message>) {
        let data::Window {
            size,
            position,
            fullscreen,
            maximized,
        } = window_load.unwrap_or_default();

        let default_config = Config::default();
        let config = config_load.as_ref().unwrap_or(&default_config);
        let proxy_config = config.proxy.clone();
        let check_for_update_on_launch = config.check_for_update_on_launch;
        let window_size = iced::Size::new(
            config
                .window
                .initial_width
                .map_or(size.width, |width| width as f32),
            config
                .window
                .initial_height
                .map_or(size.height, |height| height as f32),
        );

        let (main_window, open_main_window) = window::open(window::Settings {
            size: fullscreen.unwrap_or(window_size),
            position: position.map_or_default(window::Position::Specific),
            min_size: Some(window::MIN_SIZE),
            exit_on_close_request: false,
            fullscreen: fullscreen.is_some(),
            ..window::settings(config)
        });

        let (mut halloy, command) =
            Halloy::load_from_state(main_window, config_load, current_mode);

        halloy.main_window.fullscreen = fullscreen;
        halloy.main_window.maximized = maximized;
        halloy.main_window.windowed_position = position;
        halloy.main_window.windowed_size = size;

        let open_task = if maximized {
            open_main_window.then(move |_| window::maximize(main_window, true))
        } else {
            open_main_window.then(|_| Task::none())
        };

        let mut commands = vec![
            open_task,
            command,
            Task::stream(log_stream).map(Message::Logging),
        ];

        if check_for_update_on_launch {
            commands.push(Task::perform(
                version::latest_remote_version(proxy_config),
                Message::Version,
            ));
        }

        if let Some(url) = url_received {
            commands.push(halloy.handle_url(url));
        }

        (halloy, Task::batch(commands))
    }

    fn handle_url(&mut self, url: Url) -> Task<Message> {
        match url {
            data::Url::ServerConnect {
                url,
                server,
                config,
            } => {
                self.modal = Some(Modal::ServerConnect {
                    url,
                    server: server.into(),
                    config,
                });
            }
            data::Url::Theme { styles, .. } => {
                if let Screen::Dashboard(dashboard) = &mut self.screen {
                    return dashboard
                        .preview_theme_in_editor(
                            styles,
                            &self.main_window,
                            &mut self.theme,
                            &self.config,
                        )
                        .map(Message::Dashboard);
                }
            }
            data::Url::Unknown(url) => {
                log::warn!("Received unknown url: {url}");
            }
        }

        Task::none()
    }

    fn title(&self, window_id: window::Id) -> String {
        let default = "Halloy".to_owned();
        let s = match &self.screen {
            Screen::Dashboard(dashboard) => {
                if let Some(buffer_name) =
                    dashboard.focused_buffer_name(window_id)
                {
                    buffer_name
                } else if dashboard.is_theme_editor_window(window_id) {
                    "Theme Editor".to_owned()
                } else {
                    return default;
                }
            }
            Screen::Help(_) => "Help".to_owned(),
            Screen::Welcome(_) => "Welcome".to_owned(),
            Screen::Exit { .. } => return default,
        };
        format!("{s} – Halloy")
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::ConfigReloaded(config) => {
                self.config_file_reloaded(config)
            }
            Message::RuntimeConfigured(result) => {
                if let Err(error) = result {
                    log::error!("failed to configure runtime: {error}");
                    Task::none()
                } else {
                    iced::system::information().map(Message::SystemInformation)
                }
            }
            Message::SystemInformation(information) => {
                let mut tasks = vec![];

                if matches!(self.screen, Screen::Dashboard(_)) {
                    tasks.push(Task::done(Message::Dashboard(
                        dashboard::Message::Sidebar(
                            dashboard::sidebar::Message::SystemInformation(
                                information.clone(),
                            ),
                        ),
                    )));
                }

                if matches!(self.modal, Some(Modal::About(_))) {
                    tasks.push(Task::done(Message::Modal(
                        modal::Message::About(
                            modal::about::Action::SystemInformation(
                                information,
                            ),
                        ),
                    )));
                }

                Task::batch(tasks)
            }
            Message::AppearanceReloaded(appearance) => {
                self.config.appearance = appearance;
                Task::none()
            }
            Message::ScreenConfigReloaded(updated) => {
                let saved_window = self.main_window;
                let current_runtime = self.config.runtime;
                let runtime =
                    updated.as_ref().ok().map(|config| config.runtime);

                let (mut halloy, command) = Halloy::load_from_state(
                    self.main_window.id,
                    updated,
                    self.current_mode,
                );
                halloy.main_window = saved_window;
                *self = halloy;

                let mut tasks = vec![command];

                // Only reload the runtime when needed.
                // TODO: Can crash with NVIDIA Vulkan
                // Maybe related: https://github.com/gfx-rs/wgpu/issues/9277
                if let Some(runtime) = runtime
                    && runtime != current_runtime
                {
                    tasks.push(configure_runtime(runtime));
                }

                Task::batch(tasks)
            }
            Message::Dashboard(message) => {
                let Screen::Dashboard(dashboard) = &mut self.screen else {
                    if let Screen::Exit {
                        pending_window_settings_save,
                        pending_dashboard_save,
                        pending_history_exit,
                        ..
                    } = &mut self.screen
                        && matches!(
                            message,
                            dashboard::Message::DashboardSaved(_)
                        )
                    {
                        *pending_dashboard_save = false;

                        if !*pending_window_settings_save
                            && !*pending_history_exit
                        {
                            return iced::exit();
                        }
                    }

                    return Task::none();
                };

                let (command, event) = dashboard.update(
                    message,
                    &mut self.clients,
                    &mut self.controllers,
                    &self.servers,
                    &mut self.storage,
                    &mut self.theme,
                    &self.version,
                    &self.config,
                    &self.main_window,
                    &self.focused_window,
                );

                let event_task = match event {
                    Some(dashboard::Event::ToggleFullscreen) => {
                        self.main_window.toggle_fullscreen();
                        self.save_main_window_settings()
                    }
                    Some(dashboard::Event::ConfigReloaded(config)) => {
                        self.config_file_reloaded(config)
                    }
                    Some(dashboard::Event::ReloadThemes) => {
                        Task::future(Config::load()).then(|config| match config
                        {
                            Ok(config) => Task::done(
                                Message::AppearanceReloaded(config.appearance),
                            ),
                            Err(_) => Task::none(),
                        })
                    }
                    Some(dashboard::Event::QuitServer(server, reason)) => {
                        for bouncer_network in
                            self.servers.get_bouncer_networks(&server)
                        {
                            self.clients.quit(bouncer_network, reason.clone());
                        }

                        self.clients.quit(&server, reason);

                        Task::none()
                    }
                    Some(dashboard::Event::IrcError(error)) => {
                        handle_irc_error(error);
                        Task::none()
                    }
                    Some(dashboard::Event::Exit) => self.exit(),
                    Some(dashboard::Event::OpenUrl(
                        raw_url,
                        prompt_before_open,
                    )) => {
                        let Some((id, _, _)) = dashboard.get_focused() else {
                            return Task::none();
                        };

                        if prompt_before_open {
                            self.modal = Some(Modal::PromptBeforeOpenUrl {
                                url: raw_url,
                                window: id,
                            });
                        } else {
                            let canonical = ::url::Url::parse(&raw_url)
                                .map_or(raw_url, |u| u.to_string());
                            let _ = open_url::open(canonical);
                        }

                        Task::none()
                    }
                    Some(dashboard::Event::OpenAbout {
                        version,
                        commit,
                        system_information,
                    }) => {
                        self.modal =
                            Some(Modal::About(modal::about::About::new(
                                version,
                                commit,
                                system_information,
                                self.config.runtime,
                            )));

                        Task::none()
                    }
                    Some(dashboard::Event::OpenServer(server)) => {
                        if let Ok(url) = Url::from_str(&server)
                            && matches!(url, Url::ServerConnect { .. })
                        {
                            self.handle_url(url)
                        } else {
                            Task::none()
                        }
                    }
                    Some(dashboard::Event::ImagePreview(image)) => {
                        let Some((id, _, _)) = dashboard.get_focused() else {
                            return Task::none();
                        };

                        let (modal, task) = Modal::image_preview(
                            image,
                            id,
                            &self.config.preview.image,
                        );
                        self.modal = Some(modal);
                        task.map(Message::Modal)
                    }
                    Some(dashboard::Event::Remove(server)) => {
                        for bouncer_network in
                            self.servers.get_bouncer_networks(&server)
                        {
                            self.controllers.end(
                                bouncer_network,
                                &self
                                    .config
                                    .buffer
                                    .commands
                                    .quit
                                    .default_reason,
                            );
                        }

                        self.controllers.end(
                            &server,
                            &self.config.buffer.commands.quit.default_reason,
                        );

                        Task::none()
                    }
                    Some(dashboard::Event::PromptBeforeFileUpload {
                        upload_url,
                        has_credentials,
                        window,
                    }) => {
                        self.modal = Some(Modal::ConfirmFileUpload {
                            url: upload_url,
                            has_credentials,
                            window,
                        });

                        Task::none()
                    }
                    None => Task::none(),
                };

                Task::batch(vec![event_task, command.map(Message::Dashboard)])
            }
            Message::Version(remote) => {
                // Set latest known remote version
                self.version.remote = remote;

                Task::none()
            }
            Message::Help(message) => {
                let Screen::Help(help) = &mut self.screen else {
                    return Task::none();
                };

                match help.update(message) {
                    Some(help::Event::RefreshConfiguration) => Task::perform(
                        Config::load(),
                        Message::ScreenConfigReloaded,
                    ),
                    None => Task::none(),
                }
            }
            Message::Welcome(message) => {
                let Screen::Welcome(welcome) = &mut self.screen else {
                    return Task::none();
                };

                match welcome.update(message) {
                    Some(welcome::Event::RefreshConfiguration) => {
                        Task::perform(
                            Config::load(),
                            Message::ScreenConfigReloaded,
                        )
                    }
                    None => Task::none(),
                }
            }
            Message::System(system::Event::Suspending) => {
                log::info!("system suspending");
                self.power = system::State::Suspended;
                Task::none()
            }
            Message::System(system::Event::Resumed) => {
                log::info!("system resumed");
                self.power = system::State::Awake;
                self.controllers.resumed();
                Task::none()
            }
            Message::System(system::Event::NetworkChanged {
                routable,
                addresses,
            }) => {
                self.controllers.network_changed(routable, &addresses);
                Task::none()
            }
            Message::Stream(update) => match self.resolve_stream_update(update)
            {
                stream::Update::Disconnected {
                    server,
                    is_initial,
                    error,
                    sent_time,
                    autoconnect,
                } => {
                    self.clients.disconnected(server.clone(), autoconnect);

                    let Screen::Dashboard(dashboard) = &mut self.screen else {
                        return Task::none();
                    };

                    dashboard.process_server_inputs_completion_and_notice(
                        &server,
                        &self.clients,
                        &self.storage,
                        &self.config,
                    );

                    if !is_initial && !self.power.suppresses_connection_events()
                    {
                        if self.focused_window.is_none() {
                            self.notifications.notify(
                                &self.config,
                                &Notification::Disconnected,
                                &server,
                            );
                        }

                        let storage_update = storage::Update::Broadcast(
                            server,
                            broadcast::BroadcastWithContext {
                                in_channels: broadcast::Channels::All,
                                in_server: true,
                                in_queries: broadcast::Queries::All,
                                inner: Broadcast::Disconnected { error },
                                time: message::Time::client(sent_time),
                            },
                        );

                        self.storage.write(
                            vec![storage_update],
                            &self.clients,
                            dashboard.buffers_context(),
                            &self.focused_window,
                            &self.config,
                        );
                    }

                    Task::none()
                }
                stream::Update::Connecting { server, sent_time } => {
                    self.clients.connecting(&server);

                    if self.power.suppresses_connection_events() {
                        return Task::none();
                    }

                    let Screen::Dashboard(dashboard) = &mut self.screen else {
                        return Task::none();
                    };

                    let storage_update = storage::Update::Message(
                        Some(server),
                        message::Message::status(
                            Status::Error,
                            message::Target::Server,
                            "Connecting to server...".to_string(),
                            sent_time,
                        ),
                    );

                    self.storage.write(
                        vec![storage_update],
                        &self.clients,
                        dashboard.buffers_context(),
                        &self.focused_window,
                        &self.config,
                    );

                    Task::none()
                }
                stream::Update::Connected {
                    server,
                    client: connection,
                    is_initial,
                    sent_time,
                } => {
                    self.clients.ready(server.clone(), connection);

                    let Screen::Dashboard(dashboard) = &mut self.screen else {
                        return Task::none();
                    };

                    dashboard.process_server_inputs_completion_and_notice(
                        &server,
                        &self.clients,
                        &self.storage,
                        &self.config,
                    );

                    if self.power.suppresses_connection_events() {
                        return Task::none();
                    }

                    let (notification, storage_update) = if is_initial {
                        (
                            Notification::Connected,
                            storage::Update::Message(
                                Some(server.clone()),
                                message::Message::status(
                                    Status::Success,
                                    message::Target::Server,
                                    "Connected".to_string(),
                                    sent_time,
                                ),
                            ),
                        )
                    } else {
                        (
                            Notification::Reconnected,
                            storage::Update::Broadcast(
                                server.clone(),
                                broadcast::BroadcastWithContext {
                                    in_channels: broadcast::Channels::All,
                                    in_server: true,
                                    in_queries: broadcast::Queries::All,
                                    inner: Broadcast::Reconnected,
                                    time: message::Time::client(sent_time),
                                },
                            ),
                        )
                    };

                    self.storage.write(
                        vec![storage_update],
                        &self.clients,
                        dashboard.buffers_context(),
                        &self.focused_window,
                        &self.config,
                    );

                    if self.focused_window.is_none() {
                        self.notifications.notify(
                            &self.config,
                            &notification,
                            &server,
                        );
                    };

                    dashboard.refocus_pane().map(Message::Dashboard)
                }
                stream::Update::ConnectionFailed {
                    server,
                    error,
                    sent_time,
                    autoconnect,
                } => {
                    self.clients.connection_failed(&server, autoconnect);

                    if self.power.suppresses_connection_events() {
                        return Task::none();
                    }

                    let Screen::Dashboard(dashboard) = &mut self.screen else {
                        return Task::none();
                    };

                    let storage_update = storage::Update::Message(
                        Some(server),
                        message::Message::status(
                            Status::Error,
                            message::Target::Server,
                            format!("Connection to server failed ({error})"),
                            sent_time,
                        ),
                    );

                    self.storage.write(
                        vec![storage_update],
                        &self.clients,
                        dashboard.buffers_context(),
                        &self.focused_window,
                        &self.config,
                    );

                    Task::none()
                }
                stream::Update::MessagesReceived(server, messages) => {
                    self.handle_messages_received(server, messages)
                }
                stream::Update::Remove(server) => {
                    self.controllers.remove(&server);
                    self.servers.remove(&server);
                    self.clients.remove(&server);

                    if let Screen::Dashboard(_) = &self.screen {
                        self.storage.forget_sidebar_buffers(&server);
                    }

                    if server.is_bouncer_network() {
                        self.storage.unload_bouncer_network(&server);
                    }

                    if let Screen::Exit {
                        pending_server_removals,
                        ..
                    } = &mut self.screen
                    {
                        pending_server_removals.remove(&server);

                        if pending_server_removals.is_empty() {
                            self.storage.exit(&self.config);
                        }
                    }

                    Task::none()
                }
                stream::Update::Controller { server, controller } => {
                    self.controllers.insert(server, controller);

                    Task::none()
                }
                stream::Update::UpdateConfiguration {
                    server,
                    updated_config,
                } => {
                    // Bouncer networks are updated separately.
                    let events = self.clients.update_config(
                        &server,
                        updated_config,
                        false,
                    );

                    handle_client_events(
                        &server,
                        events,
                        &mut self.screen,
                        &mut self.clients,
                        &mut self.storage,
                        &self.config,
                        &mut self.notifications,
                        &mut self.servers,
                        &mut self.controllers,
                        &self.focused_window,
                    )
                }
                stream::Update::AutoconnectDisabled { server } => {
                    self.clients.autoconnect_disabled(&server);

                    Task::none()
                }
            },
            Message::Event(window, event) => {
                if let Screen::Dashboard(dashboard) = &mut self.screen {
                    return dashboard
                        .handle_event(
                            window,
                            event,
                            &self.servers,
                            &mut self.clients,
                            &self.version,
                            &self.config,
                            &mut self.theme,
                        )
                        .map(Message::Dashboard);
                }

                Task::none()
            }
            Message::Tick(now) => {
                if let Err(error) = self.clients.tick(now) {
                    handle_irc_error(error);
                }

                self.storage.tick(now, &self.config);

                let dashboard_tasks =
                    if let Screen::Dashboard(dashboard) = &mut self.screen {
                        dashboard
                            .tick(
                                now,
                                &self.clients,
                                &mut self.storage,
                                &self.config,
                            )
                            .map(Message::Dashboard)
                    } else {
                        Task::none()
                    };

                Task::batch(vec![dashboard_tasks])
            }
            Message::AnimationTick(now) => {
                if let Screen::Dashboard(dashboard) = &mut self.screen {
                    dashboard
                        .animation_tick(now, &self.clients, &self.config)
                        .map(Message::Dashboard)
                } else {
                    Task::none()
                }
            }
            Message::Modal(message) => {
                let Some(modal) = &mut self.modal else {
                    return Task::none();
                };

                let (command, event) = modal.update(message);

                if let Some(event) = event {
                    match event {
                        modal::Event::CloseModal => {
                            let cancel_upload = matches!(
                                self.modal,
                                Some(Modal::ConfirmFileUpload { .. })
                            );
                            self.modal = None;
                            if cancel_upload
                                && let Screen::Dashboard(_) = &self.screen
                            {
                                return Task::batch(vec![
                                        command.map(Message::Modal),
                                        Task::done(Message::Dashboard(
                                            dashboard::Message::CancelFilehostUpload,
                                        )),
                                    ]);
                            }
                        }
                        modal::Event::ConfirmFileUpload => {
                            self.modal = None;
                            if let Screen::Dashboard(_) = &self.screen {
                                return Task::batch(vec![
                                    command.map(Message::Modal),
                                    Task::done(Message::Dashboard(
                                        dashboard::Message::ProceedWithFilehostUpload,
                                    )),
                                ]);
                            }
                        }
                        modal::Event::KeyringPasswordStored => {
                            self.modal = None;

                            let reload = if let Screen::Dashboard(dashboard) =
                                &mut self.screen
                            {
                                dashboard
                                    .reload_config()
                                    .map(Message::Dashboard)
                            } else {
                                Task::perform(
                                    Config::load(),
                                    Message::ScreenConfigReloaded,
                                )
                            };

                            return command.map(Message::Modal).chain(reload);
                        }
                        modal::Event::AcceptNewServer => {
                            if let Some(Modal::ServerConnect {
                                server,
                                config,
                                ..
                            }) = self.modal.take()
                            {
                                let existing_entry =
                                    self.servers.entries().find(|entry| {
                                        entry.server == server
                                            || entry.config.server
                                                == config.server
                                    });

                                // If server already exists, we only want to join the new channels
                                if let Some(entry) = existing_entry {
                                    let events = self.clients.update_config(
                                        &entry.server,
                                        Arc::new(config),
                                        true,
                                    );

                                    let commands = handle_client_events(
                                        &server,
                                        events,
                                        &mut self.screen,
                                        &mut self.clients,
                                        &mut self.storage,
                                        &self.config,
                                        &mut self.notifications,
                                        &mut self.servers,
                                        &mut self.controllers,
                                        &self.focused_window,
                                    );

                                    return command
                                        .map(Message::Modal)
                                        .chain(commands);
                                } else {
                                    self.servers
                                        .insert(server, Arc::new(config));
                                }
                            }
                        }
                    }
                }

                command.map(Message::Modal)
            }
            Message::RouteReceived(route) => {
                log::info!("RouteReceived: {route:?}");

                if let Ok(url) = route.parse() {
                    return self.handle_url(url);
                };

                Task::none()
            }
            Message::Window(id, event) => {
                if matches!(event, window::Event::CloseRequested)
                    && matches!(&self.modal, Some(Modal::ImagePreview { window, .. }) if *window == id)
                {
                    self.modal = None;
                }
                let mut tasks = vec![];

                if let Some(modal) = self.modal.as_mut()
                    && modal.window_id() == Some(id)
                {
                    match &event {
                        window::Event::Focused => tasks.push(
                            modal
                                .start_image_animation(
                                    &self.config.preview.image,
                                )
                                .map(Message::Modal),
                        ),
                        window::Event::Unfocused => {
                            modal.stop_image_animation();
                        }
                        _ => {}
                    }
                }

                match &event {
                    window::Event::Focused => {
                        if self.focused_window != Some(id) {
                            tasks.push(iced::window::request_user_attention(
                                id, None,
                            ));
                        }

                        self.focused_window = Some(id);
                    }
                    window::Event::Unfocused => {
                        if self.focused_window == Some(id) {
                            self.focused_window = None;
                        }
                    }
                    window::Event::Opened { .. }
                    | window::Event::Moved(_)
                    | window::Event::Resized(_)
                    | window::Event::CloseRequested
                    | window::Event::FileHovered
                    | window::Event::FilesHoveredLeft
                    | window::Event::FileDropped(_) => {}
                }

                if id == self.main_window.id {
                    match event {
                        window::Event::Moved(position) => {
                            self.main_window.position = Some(position);
                        }
                        window::Event::Resized(size) => {
                            self.main_window.size = size;
                        }
                        window::Event::Focused => {
                            self.main_window.focused = true;
                        }
                        window::Event::Unfocused => {
                            self.main_window.focused = false;
                        }
                        window::Event::Opened { position, size } => {
                            self.main_window.opened(position, size);

                            #[cfg(target_os = "macos")]
                            window::macos::setup();
                        }
                        window::Event::CloseRequested => {
                            return self.exit();
                        }
                        window::Event::FileHovered => {
                            if let Screen::Dashboard(dashboard) =
                                &mut self.screen
                            {
                                dashboard.filehost.file_being_hovered = true;
                            }
                        }
                        window::Event::FilesHoveredLeft => {
                            if let Screen::Dashboard(dashboard) =
                                &mut self.screen
                            {
                                dashboard.filehost.file_being_hovered = false;
                            }
                        }
                        window::Event::FileDropped(ref path) => {
                            if let Screen::Dashboard(dashboard) =
                                &mut self.screen
                            {
                                dashboard.filehost.file_being_hovered = false;

                                if self.config.filehost.file_drop() {
                                    return dashboard
                                        .handle_file_drop(path.clone())
                                        .map(Message::Dashboard);
                                }
                            }
                        }
                    }

                    tasks.push(
                        iced::window::is_maximized(self.main_window.id)
                            .map(Message::WindowMaximizeChecked),
                    );

                    if let Some(Screen::Dashboard(dashboard)) =
                        matches!(event, window::Event::Focused)
                            .then_some(&mut self.screen)
                    {
                        tasks.push(
                            dashboard
                                .focus_window_pane(self.main_window.id)
                                .map(Message::Dashboard),
                        );
                    }
                } else if let Screen::Dashboard(dashboard) = &mut self.screen {
                    tasks.push(
                        dashboard
                            .handle_window_event(
                                id,
                                event,
                                &mut self.theme,
                                &self.config,
                            )
                            .map(Message::Dashboard),
                    );
                }

                Task::batch(tasks)
            }
            Message::WindowMaximizeChecked(is_maximized) => {
                self.main_window.update_maximize(is_maximized);
                self.save_main_window_settings()
            }
            Message::WindowSettingsSaved(result) => {
                if let Err(err) = result {
                    log::error!("window settings failed to save: {err:?}");
                }

                if let Screen::Exit {
                    pending_window_settings_save,
                    pending_dashboard_save,
                    pending_history_exit,
                    ..
                } = &mut self.screen
                {
                    *pending_window_settings_save = false;

                    if !*pending_dashboard_save && !*pending_history_exit {
                        return iced::exit();
                    }
                }

                Task::none()
            }
            Message::AppearanceChange(mode) => {
                if let data::appearance::Selected::Dynamic { .. } =
                    &self.config.appearance.selected
                {
                    self.current_mode = mode;
                    self.theme = self
                        .current_mode
                        .theme(&self.config.appearance.selected)
                        .into();
                }

                Task::none()
            }
            Message::Logging(mut records) => {
                let Screen::Dashboard(dashboard) = &mut self.screen else {
                    self.pending_logs.extend(records);

                    return Task::none();
                };

                // We've moved from non-dashboard screen to dashboard, prepend records
                if !self.pending_logs.is_empty() {
                    records = mem::take(&mut self.pending_logs)
                        .into_iter()
                        .chain(records)
                        .collect();
                }

                let storage_updates = records
                    .into_iter()
                    .filter(|record| {
                        record.level <= self.config.logs.pane_level
                    })
                    .map(message::Message::log)
                    .map(|message| message::MessageWithContext {
                        inner: message,
                        highlight: None,
                        historical: false,
                        labeled_response_context: None,
                        notification_allowed: false,
                    })
                    .map(|message| storage::Update::Message(None, message))
                    .collect();

                self.storage.write(
                    storage_updates,
                    &self.clients,
                    dashboard.buffers_context(),
                    &self.focused_window,
                    &self.config,
                );

                Task::none()
            }
            Message::OnConnect(server, event) => match event {
                client::on_connect::Event::Command(message) => {
                    self.clients.send(&server, message, TokenPriority::High);

                    Task::none()
                }
                client::on_connect::Event::OpenBuffers(targets) => {
                    let Screen::Dashboard(dashboard) = &mut self.screen else {
                        return Task::none();
                    };

                    let mut commands = vec![];

                    for target in targets {
                        let buffer_action = match target {
                            Target::Channel(_) => {
                                self.config.actions.buffer.message_channel
                            }
                            Target::Query(_) => {
                                self.config.actions.buffer.message_user
                            }
                        };

                        commands.push(dashboard.open_target(
                            server.clone(),
                            target,
                            &mut self.clients,
                            &mut self.storage,
                            buffer_action,
                            &self.config,
                            true,
                        ));
                    }

                    Task::batch(commands).map(Message::Dashboard)
                }
                client::on_connect::Event::LeaveBuffers(targets, reason) => {
                    let Screen::Dashboard(dashboard) = &mut self.screen else {
                        return Task::none();
                    };

                    let mut commands = vec![];

                    for target in targets {
                        commands.push(dashboard.leave_server_target(
                            &mut self.clients,
                            &mut self.storage,
                            &self.config,
                            server.clone(),
                            target,
                            reason.clone(),
                        ));
                    }

                    Task::batch(commands).map(Message::Dashboard)
                }
            },
            Message::UnixSignal(signal) => match signal {
                #[cfg(target_family = "unix")]
                signal_hook::consts::SIGUSR1 => {
                    Task::perform(Config::load(), Message::ConfigReloaded)
                }
                #[cfg(target_family = "unix")]
                signal_hook::consts::SIGTERM | signal_hook::consts::SIGINT => {
                    self.exit()
                }
                _ => Task::none(),
            },
            Message::Notification(event) => {
                if let Screen::Dashboard(dashboard) = &mut self.screen {
                    dashboard
                        .handle_notification_event(
                            event,
                            &mut self.clients,
                            &mut self.storage,
                            &self.config,
                        )
                        .map(Message::Dashboard)
                } else {
                    Task::none()
                }
            }
            Message::History(events) => {
                let tasks = events
                    .into_iter()
                    .map(|event| match event {
                        storage::Event::History(message) => {
                            enum ExitMessage {
                                MarkedReadOnExit,
                                Exited,
                            }

                            let exit_message = match message {
                                storage::Message::MarkedReadOnExit(..) => {
                                    Some(ExitMessage::MarkedReadOnExit)
                                }
                                storage::Message::Exited(..) => {
                                    Some(ExitMessage::Exited)
                                }
                                _ => None,
                            };

                            self.storage.update(
                                message,
                                &self.clients,
                                self.screen.buffers_context(),
                                self.focused_window.is_some(),
                                &self.config,
                            );

                            if let Some(exit_message) = exit_message {
                                if let Screen::Exit {
                                    pending_window_settings_save,
                                    pending_dashboard_save,
                                    pending_marked_read_on_exit,
                                    pending_server_removals,
                                    pending_history_exit,
                                    ..
                                } = &mut self.screen
                                {
                                    match exit_message {
                                        ExitMessage::MarkedReadOnExit => {
                                            *pending_marked_read_on_exit =
                                                false;

                                            self.controllers.exit(
                                                &self
                                                    .config
                                                    .buffer
                                                    .commands
                                                    .quit
                                                    .default_reason,
                                            );

                                            if pending_server_removals
                                                .is_empty()
                                            {
                                                self.storage.exit(&self.config);
                                            }
                                        }
                                        ExitMessage::Exited => {
                                            *pending_history_exit = false;

                                            if !*pending_window_settings_save
                                                && !*pending_dashboard_save
                                            {
                                                return iced::exit();
                                            }
                                        }
                                    }
                                } else {
                                    log::error!(
                                        "history exited without exit state"
                                    );
                                }
                            }

                            Task::none()
                        }
                        storage::Event::Model(message) => {
                            if let Screen::Dashboard(_) = &mut self.screen {
                                self.update(Message::Dashboard(
                                    dashboard::Message::Model(message),
                                ))
                            } else {
                                Task::none()
                            }
                        }
                        storage::Event::Notification(server, notification) => {
                            if matches!(self.screen, Screen::Dashboard(_)) {
                                self.notifications.notify(
                                    &self.config,
                                    &notification,
                                    &server,
                                );
                            }

                            Task::none()
                        }
                        storage::Event::Client(message) => {
                            self.update(Message::Client(message))
                        }
                        storage::Event::Indexed => {
                            if let Screen::Dashboard(_) = &self.screen {
                                self.update(Message::Dashboard(
                                    dashboard::Message::Indexed,
                                ))
                            } else {
                                Task::none()
                            }
                        }
                    })
                    .collect::<Vec<Task<Message>>>();

                Task::batch(tasks)
            }
            Message::Client(message) => {
                match message {
                    client::Message::ResendMessage(lookup, message) => {
                        if matches!(self.screen, Screen::Dashboard(_)) {
                            let updates = self.clients.resend_message_ready(
                                lookup,
                                message.map(|message| *message),
                                self.storage.get_reroute_rules(),
                            );
                            if !updates.is_empty() {
                                self.storage.write(
                                    updates,
                                    &self.clients,
                                    self.screen.buffers_context(),
                                    &self.focused_window,
                                    &self.config,
                                );
                            }
                        }
                    }
                    client::Message::ChathistoryReference(
                        lookup,
                        reference,
                    ) => {
                        self.clients
                            .chathistory_reference_ready(lookup, reference);
                    }
                    client::Message::ChathistoryRequest(server, subcommand) => {
                        self.clients.send_chathistory_request(
                            &server,
                            subcommand,
                            TokenPriority::High,
                        );
                    }
                    client::Message::SendMarkread(
                        server,
                        target,
                        read_marker,
                    ) => {
                        self.clients.send_markread(
                            &server,
                            target,
                            read_marker,
                            TokenPriority::High,
                        );
                    }
                }

                Task::none()
            }
        }
    }

    fn view(
        &self,
        id: window::Id,
    ) -> impl Widget<Message, Theme, Renderer> + '_ {
        let platform_specific_padding =
            platform_specific::content_padding(&self.config);

        // Main window.
        if id == self.main_window.id {
            let screen = match &self.screen {
                Screen::Dashboard(dashboard) => dashboard
                    .view(
                        &self.servers,
                        &self.clients,
                        &self.version,
                        FilterChain::borrow(self.storage.get_filters()),
                        &self.config,
                        &self.theme,
                        self.focused_window.is_some(),
                    )
                    .map(Message::Dashboard)
                    .boxed(),
                Screen::Help(help) => help
                    .view(&self.config.font, &self.theme)
                    .map(Message::Help)
                    .boxed(),
                Screen::Welcome(welcome) => {
                    welcome.view(&self.theme).map(Message::Welcome).boxed()
                }
                Screen::Exit { .. } => Space::new().boxed(),
            };

            let content = container(
                container(screen)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(theme::container::root),
            )
            .padding(padding::top(platform_specific_padding));

            // Modals might have a id representing which window to be presented on.
            // If modal has no id, we show them on main_window.
            let modal = self
                .modal
                .as_ref()
                .filter(|modal| {
                    modal.window_id() == Some(self.main_window.id)
                        || modal.window_id().is_none()
                })
                .map(|modal| {
                    modal
                        .view(&self.config.font, &self.theme)
                        .map(Message::Modal)
                        .boxed()
                });

            widget::modal(
                content,
                modal,
                || Message::Modal(modal::Message::Cancel),
                0.8,
            )
            .boxed()
        // Popped out window.
        } else if let Screen::Dashboard(dashboard) = &self.screen {
            let content = container(
                dashboard
                    .view_window(
                        id,
                        &self.servers,
                        &self.clients,
                        &self.version,
                        FilterChain::borrow(self.storage.get_filters()),
                        &self.config,
                        &self.theme,
                        self.focused_window.is_some(),
                    )
                    .map(Message::Dashboard)
                    .boxed(),
            )
            .padding(padding::top(platform_specific_padding));

            // Modals might have a id representing which window to be presented on.
            // If modal id match the current id we show it.
            let modal = self
                .modal
                .as_ref()
                .filter(|modal| modal.window_id() == Some(id))
                .map(|modal| {
                    modal
                        .view(&self.config.font, &self.theme)
                        .map(Message::Modal)
                        .boxed()
                });

            widget::modal(
                content,
                modal,
                || Message::Modal(modal::Message::Cancel),
                0.8,
            )
            .boxed()
        } else {
            Space::new().boxed()
        }
    }

    fn theme(&self, _window: window::Id) -> Theme {
        self.theme.clone()
    }

    fn scale_factor(&self, _window: window::Id) -> f32 {
        f32::from(self.config.scale_factor)
    }

    fn subscription(&self) -> Subscription<Message> {
        let tick = iced::time::every(Duration::from_secs(1)).map(Message::Tick);

        let streams = Subscription::batch(
            self.servers
                .entries()
                .map(|entry| stream::run(entry, self.config.proxy.clone())),
        )
        .map(Message::Stream);

        let mut subscriptions = vec![
            url::listen().map(Message::RouteReceived),
            events().map(|(window, event)| Message::Event(window, event)),
            window::events()
                .map(|(window, event)| Message::Window(window, event)),
            system::events().map(Message::System),
            tick,
            streams,
        ];

        if match (
            &self.config.buffer.typing.animation.enabled,
            &self.config.sidebar.typing.animation.enabled,
        ) {
            (config::animation::AnimationEnabled::Always, _)
            | (_, config::animation::AnimationEnabled::Always) => {
                matches!(&self.screen, Screen::Dashboard(dashboard)
                    if dashboard.has_typing_activity(&self.clients, &self.config, None))
            }
            (config::animation::AnimationEnabled::Focused, _)
            | (_, config::animation::AnimationEnabled::Focused) => {
                matches!(&self.screen, Screen::Dashboard(dashboard)
                    if self.focused_window.is_some_and(|_| dashboard.has_typing_activity(
                        &self.clients,
                        &self.config,
                        self.focused_window)))
            }
            (
                config::animation::AnimationEnabled::Never,
                config::animation::AnimationEnabled::Never,
            ) => false,
        } {
            subscriptions.push(
                iced::time::every(Duration::from_millis(50))
                    .map(Message::AnimationTick),
            );
        }

        if cfg!(target_family = "unix") {
            subscriptions
                .push(unix_signal::subscription().map(Message::UnixSignal));
        }

        // We only want to listen for appearance changes if user has dynamic themes.
        if self.config.appearance.selected.is_dynamic() {
            subscriptions.push(
                appearance::subscription().map(Message::AppearanceChange),
            );
        }

        Subscription::batch(subscriptions)
    }

    fn config_file_reloaded(
        &mut self,
        config: Result<Config, config::Error>,
    ) -> Task<Message> {
        let reload_complete = Task::done(Message::Dashboard(
            dashboard::Message::ConfigReloadComplete,
        ));

        match config {
            Ok(updated) => {
                logger::update_max_level(
                    updated.logs.pane_level.clone().into(),
                );

                if !updated.preview.image.can_animate()
                    && let Some(modal) = self.modal.as_mut()
                {
                    modal.stop_image_animation();
                }
                let reload_channel_monitor =
                    self.config.channel_monitor != updated.channel_monitor;

                // Only reload the runtime when needed.
                // TODO: Can crash with NVIDIA Vulkan
                // Maybe related: https://github.com/gfx-rs/wgpu/issues/9277
                let runtime_task = (self.config.runtime != updated.runtime)
                    .then(|| configure_runtime(updated.runtime));

                for (server, config) in updated.servers.iter() {
                    let server = server.clone().into();

                    if let Some(existing) = self.servers.get_mut(&server) {
                        *existing = config.clone();

                        let bouncer_networks = self
                            .servers
                            .get_bouncer_networks(&server)
                            .cloned()
                            .collect::<Vec<_>>();

                        for bouncer_network in bouncer_networks {
                            let Some(network) =
                                bouncer_network.network.as_ref()
                            else {
                                continue;
                            };

                            let Some(network_config) =
                                config.bouncer_network_config(network)
                            else {
                                self.controllers.end(
                                    &bouncer_network,
                                    &updated
                                        .buffer
                                        .commands
                                        .quit
                                        .default_reason,
                                );

                                continue;
                            };

                            if let Some(existing) =
                                self.servers.get_mut(&bouncer_network)
                            {
                                existing.clone_from(&network_config);
                            }

                            self.controllers.update_config(
                                &bouncer_network,
                                network_config,
                                updated.proxy.clone(),
                            );
                        }

                        self.controllers.update_config(
                            &server,
                            config.clone(),
                            updated.proxy.clone(),
                        );
                    } else {
                        self.servers.insert(server, config.clone());
                    }
                }

                self.servers.set_order(updated.sidebar.order_by);

                self.theme = self
                    .current_mode
                    .theme(&updated.appearance.selected)
                    .into();

                // Load new notification sounds.
                self.notifications.update(&updated);

                for server in self
                    .servers
                    .keys()
                    .filter(|server| !updated.servers.contains(&server.name))
                {
                    self.controllers.end(
                        server,
                        &self
                            .config
                            .buffer
                            .commands
                            .quit
                            .default_reason
                            .clone(),
                    );
                }

                self.config = updated;

                self.storage.reload_configuration(
                    &self.servers,
                    &self.clients,
                    &self.config.buffer,
                );

                self.storage.set_reroute_rules(&self.servers, &self.clients);

                if let Screen::Dashboard(dashboard) = &mut self.screen {
                    dashboard.refresh_cache_limits(&self.config);

                    let mut tasks = Vec::new();

                    if let Some(runtime_task) = runtime_task {
                        tasks.push(runtime_task);
                    }

                    if reload_channel_monitor {
                        self.storage.reload_channel_monitor(
                            &self.clients,
                            &self.config.channel_monitor,
                        );
                    }

                    tasks.push(
                        dashboard
                            .reload_visible_previews(
                                &self.clients,
                                &self.config,
                            )
                            .map(Message::Dashboard),
                    );

                    return Task::batch(tasks).chain(reload_complete);
                }

                return runtime_task
                    .unwrap_or_else(Task::none)
                    .chain(reload_complete);
            }
            Err(error) => {
                let modal = Self::modal_for_missing_keyring_password(&error)
                    .unwrap_or_else(|| Modal::ReloadConfigurationError(error));
                self.modal = Some(modal);
            }
        }

        reload_complete
    }

    fn resolve_stream_update(
        &self,
        mut update: stream::Update,
    ) -> stream::Update {
        *update.server_mut() =
            self.clients.resolve_server(update.server_mut()).clone();
        if let stream::Update::Connected { server, client, .. } = &mut update {
            client.rename(server.clone());
        }
        update
    }

    fn handle_messages_received(
        &mut self,
        server: Server,
        messages: Vec<message::Encoded>,
    ) -> Task<Message> {
        let mut all_events = vec![];
        for message in messages {
            match self.clients.receive(
                &server,
                message,
                &mut self.storage,
                self.screen.buffers_context(),
                &self.config,
            ) {
                Ok(events) => all_events.extend(events),
                Err(e) => handle_irc_error(e),
            }
        }

        handle_client_events(
            &server,
            all_events,
            &mut self.screen,
            &mut self.clients,
            &mut self.storage,
            &self.config,
            &mut self.notifications,
            &mut self.servers,
            &mut self.controllers,
            &self.focused_window,
        )
    }

    fn exit(&mut self) -> Task<Message> {
        if let Screen::Exit { .. } = &self.screen {
            // Already exiting.
            return Task::none();
        }

        let mut exit_tasks = vec![self.save_main_window_settings()];

        let dashboard_save_task =
            if let Screen::Dashboard(dashboard) = &mut self.screen {
                dashboard
                    .exit(&self.clients, &mut self.storage, &self.config)
                    .map(|task| task.map(Message::Dashboard))
            } else {
                None
            };

        let pending_server_removals = self.controllers.connected();

        let buffers_context = self.screen.buffers_context_snapshot();

        self.screen = Screen::Exit {
            pending_window_settings_save: true,
            pending_dashboard_save: dashboard_save_task.is_some(),
            pending_marked_read_on_exit: true,
            pending_server_removals,
            buffers_context,
            pending_history_exit: true,
        };

        if let Some(dashboard_save_task) = dashboard_save_task {
            exit_tasks.push(dashboard_save_task);
        }

        // Exiting contains this chain, started here:
        // - Mark as read (storage.mark_as_read_on_exit); performed first, while
        //   clients are still connected, so MARKREADs are sent to servers
        //   before QUITs are sent to servers
        // - Quit all servers (controllers.exit); performed before history is
        //   exited so servers are given a chance to respond and responses may
        //   be saved to history (e.g. if the server ACKs the QUIT with a QUIT)
        // - Exit history (storage.exit)
        if let Screen::Exit {
            buffers_context, ..
        } = &self.screen
        {
            self.storage
                .mark_as_read_on_exit(buffers_context, &self.config);
        }

        Task::batch(exit_tasks)
    }
}

fn remove_bouncer_network(
    network: &Server,
    screen: &mut Screen,
    clients: &mut client::Map,
    storage: &mut storage::Manager,
    config: &Config,
    servers: &server::Map,
    controllers: &mut stream::Map,
) -> Task<Message> {
    let task = if let Screen::Dashboard(dashboard) = screen {
        dashboard
            .close_server_buffers(clients, storage, config, network)
            .map(Message::Dashboard)
    } else {
        Task::none()
    };

    if servers.contains(network) {
        controllers.end(network, &config.buffer.commands.quit.default_reason);
    } else {
        storage.unload_bouncer_network(network);
    }

    task
}

fn handle_client_events(
    server: &Server,
    events: Vec<data::client::Event>,
    screen: &mut Screen,
    clients: &mut client::Map,
    storage: &mut storage::Manager,
    config: &Config,
    notifications: &mut Notifications,
    servers: &mut server::Map,
    controllers: &mut stream::Map,
    focused_window: &Option<window::Id>,
) -> Task<Message> {
    use data::client::Event;

    let casemapping = clients.get_server_casemapping_or_default(server);

    let mut commands = vec![];
    let mut storage_updates = vec![];

    for event in events {
        match event {
            Event::Message(message) => {
                storage_updates.push(storage::Update::Message(
                    Some(server.clone()),
                    message,
                ));
            }
            Event::Broadcast(broadcast) => {
                storage_updates.push(storage::Update::Broadcast(
                    server.clone(),
                    broadcast,
                ));
            }
            Event::FileTransferRequest(request) => {
                if let Screen::Dashboard(dashboard) = screen
                    && let Some(command) = dashboard.receive_file_transfer(
                        server,
                        casemapping,
                        request,
                        clients,
                        storage,
                        config,
                        notifications,
                        focused_window,
                    )
                {
                    commands.push(command.map(Message::Dashboard));
                }
            }
            Event::UpdateReadMarker(target, read_marker) => {
                storage_updates.push(storage::Update::ReadMarker(
                    history::Kind::from_target(server.clone(), target),
                    read_marker,
                ));
            }
            Event::MonitoredOnline(users) => {
                let kind = history::Kind::Server(server.clone());
                let message_window =
                    screen.buffers_context().find_window_with(&kind);

                if message_window.is_none() || *focused_window != message_window
                {
                    notifications.notify(
                        config,
                        &Notification::MonitoredOnline(users),
                        server,
                    );
                }
            }
            Event::MonitoredOffline(users) => {
                let kind = history::Kind::Server(server.clone());
                let message_window =
                    screen.buffers_context().find_window_with(&kind);

                if message_window.is_none() || *focused_window != message_window
                {
                    notifications.notify(
                        config,
                        &Notification::MonitoredOffline(users),
                        server,
                    );
                }
            }
            Event::OnConnect(on_connect) => {
                let server = server.clone();
                for query in
                    screen.buffers_context().open_pane_server_queries(&server)
                {
                    if let Some(client) = clients.client_mut(&server) {
                        let user = User::from(Nick::from(query));
                        client.add_monitored_user_automated(&user);
                    }
                }
                commands.push(Task::stream(on_connect).map(move |event| {
                    Message::OnConnect(server.clone(), event)
                }));
            }
            Event::AddedIsupportParam(param) => {
                handle_isupport_param(
                    server,
                    param,
                    screen,
                    clients,
                    storage,
                    config,
                    &mut commands,
                );
            }
            Event::BouncerNetwork(server, server_config) => {
                if let Some(old) = servers.keys().find(|known| {
                    **known == server
                        && format!("{known:b}") != format!("{server:b}")
                }) {
                    storage.rename_bouncer_network(old, &server);

                    // overrides are keyed by name, so the running connection
                    // picks up the config for its new name
                    controllers.rename(&server, server_config.clone());
                }

                // an insert keeps the existing key, so remove it first to
                // pick up a new name
                servers.remove(&server);
                servers.insert(server.clone(), server_config);
                clients.rename(&server);

                if let Screen::Dashboard(dashboard) = screen {
                    dashboard.rename_server(&server);
                }

                storage.set_filters(servers, clients, &config.buffer);

                storage.set_reroute_rules(servers, clients);

                if let Screen::Dashboard(dashboard) = screen {
                    commands.push(
                        dashboard
                            .request_override_server_icons(servers)
                            .map(Message::Dashboard),
                    );
                }
            }
            Event::BouncerNetworkRemoved(network) => {
                commands.push(remove_bouncer_network(
                    &network,
                    screen,
                    clients,
                    storage,
                    config,
                    servers,
                    controllers,
                ));
            }
            Event::BouncerNetworksListed(listed) => {
                storage.forget_unlisted_bouncer_networks(server, &listed);

                let missing = servers
                    .get_bouncer_networks(server)
                    .filter(|network| !listed.contains(network))
                    .cloned()
                    .collect::<Vec<_>>();

                for network in missing {
                    commands.push(remove_bouncer_network(
                        &network,
                        screen,
                        clients,
                        storage,
                        config,
                        servers,
                        controllers,
                    ));
                }
            }
            Event::ShowInSidebar(target) => {
                let kind = history::Kind::from_target(server.clone(), target);

                storage_updates
                    .push(storage::Update::ShowInSidebar(kind, true));
            }
            Event::AuthenticationFailed(error) => {
                for bouncer_network in servers.get_bouncer_networks(server) {
                    controllers
                        .authentication_failed(bouncer_network, error.clone());
                }

                controllers.authentication_failed(server, error);
            }
            Event::Reaction(reaction) => {
                storage_updates
                    .push(storage::Update::Reaction(server.clone(), reaction));
            }
            Event::Redaction(redaction) => {
                storage_updates.push(storage::Update::Redaction(
                    server.clone(),
                    redaction,
                ));
            }
            Event::UpdateIcon => {
                if let Screen::Dashboard(dashboard) = screen {
                    commands.push(
                        dashboard
                            .request_server_icon(clients, server)
                            .map(Message::Dashboard),
                    );
                }
            }
        }
    }

    storage.write(
        storage_updates,
        clients,
        screen.buffers_context(),
        focused_window,
        config,
    );

    Task::batch(commands)
}

fn handle_isupport_param(
    server: &Server,
    param: data::isupport::Parameter,
    screen: &mut Screen,
    clients: &mut client::Map,
    storage: &mut storage::Manager,
    config: &Config,
    commands: &mut Vec<Task<Message>>,
) {
    match param {
        data::isupport::Parameter::STATUSMSG(_)
        | data::isupport::Parameter::CASEMAPPING(_)
        | data::isupport::Parameter::CHANTYPES(_) => {
            let statusmsg = clients.get_server_statusmsg_or_default(server);
            let chantypes = clients.get_server_chantypes_or_default(server);
            let casemapping = clients.get_server_casemapping_or_default(server);

            if let Some(server_config) = clients.get_server_config(server) {
                let reroute_rules = storage.get_reroute_rules_mut();

                reroute_rules.sync_isupport(
                    server,
                    server_config,
                    chantypes,
                    statusmsg,
                    casemapping,
                );
            }

            if matches!(param, data::isupport::Parameter::CASEMAPPING(_)) {
                storage.renormalize_server_history(server, clients);

                storage.renormalize_message_feed_history(clients);
            }

            if matches!(
                param,
                data::isupport::Parameter::CASEMAPPING(_)
                    | data::isupport::Parameter::CHANTYPES(_)
            ) {
                FilterChain::sync_isupport(
                    storage.get_filters_mut(),
                    server,
                    chantypes,
                    casemapping,
                );

                storage.reprocess_server_history(
                    server,
                    clients,
                    &config.buffer,
                );

                storage.reprocess_message_feed_history(clients, &config.buffer);
            }
        }
        data::isupport::Parameter::SAFELIST => {
            if let Screen::Dashboard(dashboard) = screen {
                dashboard.update_channel_discoveries(clients, server);
            };
        }
        data::isupport::Parameter::ICON(_) => {
            if let Screen::Dashboard(dashboard) = screen {
                commands.push(
                    dashboard
                        .request_server_icon(clients, server)
                        .map(Message::Dashboard),
                );
            }
        }
        _ => (),
    }
}
