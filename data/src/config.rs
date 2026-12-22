use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::{str, string};

use iced_core::font;
use indexmap::IndexMap;
use rand::prelude::*;
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Deserializer};
use thiserror::Error;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReadDirStream;

pub use self::actions::Actions;
pub use self::buffer::Buffer;
pub use self::channel_monitor::ChannelMonitor;
pub use self::config_editor::ConfigEditor;
pub use self::context_menu::ContextMenu;
pub use self::ctcp::Ctcp;
pub use self::display::Display;
pub use self::file_transfer::FileTransfer;
pub use self::filehost::Filehost;
pub use self::highlights::Highlights;
pub use self::keys::Keyboard;
pub use self::logs::Logs;
pub use self::notification::Notifications;
pub use self::pane::Pane;
pub use self::platform_specific::PlatformSpecific;
pub use self::preview::Preview;
pub use self::proxy::Proxy;
pub use self::runtime::Runtime;
pub use self::server::Server;
pub use self::sidebar::Sidebar;
pub use self::window::Window;
use crate::appearance::theme::Styles;
use crate::appearance::{self, Appearance};
use crate::audio::{self};
use crate::config::metadata::Metadata;
use crate::serde::{
    deserialize_f32_positive_float_maybe, deserialize_u8_positive_integer_maybe,
};
use crate::server::{ConfigMap as ServerMap, ServerName};
use crate::shortcut::{Commands, FocusCommands, KeyBind};
use crate::{Theme, environment};

pub mod actions;
pub mod animation;
pub mod buffer;
pub mod channel_monitor;
pub mod config_editor;
pub mod context_menu;
pub mod ctcp;
pub mod display;
pub mod file_transfer;
pub mod filehost;
pub mod highlights;
pub mod inclusivities;
pub mod keyring;
pub mod keys;
pub mod logs;
pub mod metadata;
pub mod notification;
pub mod pane;
pub mod platform_specific;
pub mod preview;
pub mod proxy;
pub mod runtime;
pub mod server;
pub mod sidebar;
pub mod window;

const CONFIG_TEMPLATE: &str = include_str!("../../config.toml");
const DEFAULT_THEME_NAME: &str = "ferra";

#[derive(Debug, Clone)]
pub struct Config {
    pub appearance: Appearance,
    pub context_menu: ContextMenu,
    pub servers: ServerMap,
    pub proxy: Option<Proxy>,
    pub font: Font,
    pub scale_factor: ScaleFactor,
    pub buffer: Buffer,
    pub channel_monitor: ChannelMonitor,
    pub pane: Pane,
    pub sidebar: Sidebar,
    pub keyboard: Keyboard,
    pub notifications: Notifications,
    pub file_transfer: FileTransfer,
    pub filehost: Filehost,
    pub tooltips: Tooltips,
    pub window: Window,
    pub preview: Preview,
    pub highlights: Highlights,
    pub actions: Actions,
    pub ctcp: Ctcp,
    pub display: Display,
    pub logs: Logs,
    pub platform_specific: PlatformSpecific,
    pub runtime: Runtime,
    pub check_for_update_on_launch: bool,
    pub metadata: Metadata,
    pub config_editor: ConfigEditor,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            appearance: Appearance::default(),
            context_menu: ContextMenu::default(),
            servers: ServerMap::default(),
            proxy: None,
            font: Font::default(),
            scale_factor: ScaleFactor::default(),
            buffer: Buffer::default(),
            channel_monitor: ChannelMonitor::default(),
            pane: Pane::default(),
            sidebar: Sidebar::default(),
            keyboard: Keyboard::default(),
            notifications: Notifications::default(),
            file_transfer: FileTransfer::default(),
            filehost: Filehost::default(),
            tooltips: Tooltips::default(),
            window: Window::default(),
            preview: Preview::default(),
            highlights: Highlights::default(),
            actions: Actions::default(),
            ctcp: Ctcp::default(),
            display: Display::default(),
            logs: Logs::default(),
            platform_specific: PlatformSpecific::default(),
            runtime: Runtime::default(),
            check_for_update_on_launch: true,
            metadata: Metadata::default(),
            config_editor: ConfigEditor::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub enum Tooltips {
    #[default]
    All,
    Autocomplete,
    None,
}

impl<'de> Deserialize<'de> for Tooltips {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum Data {
            All,
            Autocomplete,
            None,
        }

        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Inner {
            Boolean(bool),
            Enum(Data),
        }

        match Inner::deserialize(deserializer)? {
            Inner::Boolean(b) => {
                if b {
                    Ok(Tooltips::All)
                } else {
                    Ok(Tooltips::None)
                }
            }
            Inner::Enum(data) => match data {
                Data::All => Ok(Tooltips::All),
                Data::Autocomplete => Ok(Tooltips::Autocomplete),
                Data::None => Ok(Tooltips::None),
            },
        }
    }
}

impl Tooltips {
    pub fn show_for_buttons(&self) -> bool {
        match self {
            Self::All => true,
            Self::Autocomplete | Self::None => false,
        }
    }

    pub fn show_for_autocomplete(&self) -> bool {
        match self {
            Self::All | Self::Autocomplete => true,
            Self::None => false,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct ScaleFactor(f32);

impl Default for ScaleFactor {
    fn default() -> Self {
        Self(1.0)
    }
}

impl From<f32> for ScaleFactor {
    fn from(value: f32) -> Self {
        ScaleFactor(value.clamp(0.1, 3.0))
    }
}

impl From<ScaleFactor> for f32 {
    fn from(value: ScaleFactor) -> Self {
        value.0
    }
}

#[derive(Debug, Copy, Clone, Deserialize)]
#[serde(default)]
pub struct Scrollbar {
    /// Width of the scrollbar.
    pub width: u32,
    /// Width of the scrollbar scroller.
    pub scroller_width: u32,
    /// Whether the scrollbar is hidden.
    pub hidden: bool,
}

impl Default for Scrollbar {
    fn default() -> Self {
        Self {
            width: 5,
            scroller_width: 5,
            hidden: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Font {
    pub family: Option<String>,
    pub code: Option<String>,
    #[serde(deserialize_with = "deserialize_font_stretch_from_string")]
    pub stretch: font::Stretch,
    #[serde(deserialize_with = "deserialize_u8_positive_integer_maybe")]
    pub size: Option<u8>,
    #[serde(deserialize_with = "deserialize_f32_positive_float_maybe")]
    pub line_height: Option<f32>,
    #[serde(deserialize_with = "deserialize_font_weight_from_string")]
    pub weight: font::Weight,
    #[serde(deserialize_with = "deserialize_optional_font_weight_from_string")]
    #[serde(alias = "bold-weight")] // For backwards compatibility
    pub bold_weight: Option<font::Weight>,
    #[serde(deserialize_with = "deserialize_u8_positive_integer_maybe")]
    pub only_emojis_size: Option<u8>,
}

impl Default for Font {
    fn default() -> Self {
        Self {
            family: None,
            code: None,
            stretch: font::Stretch::Normal,
            size: None,
            line_height: None,
            weight: font::Weight::Normal,
            bold_weight: None,
            only_emojis_size: None,
        }
    }
}

fn deserialize_font_stretch_from_string<'de, D>(
    deserializer: D,
) -> Result<font::Stretch, D::Error>
where
    D: Deserializer<'de>,
{
    let string = String::deserialize(deserializer)?;

    match string.as_ref() {
        "ultra-condensed" => Ok(font::Stretch::UltraCondensed),
        "extra-condensed" => Ok(font::Stretch::ExtraCondensed),
        "condensed" => Ok(font::Stretch::Condensed),
        "semi-condensed" => Ok(font::Stretch::SemiCondensed),
        "normal" => Ok(font::Stretch::Normal),
        "semi-expanded" => Ok(font::Stretch::SemiExpanded),
        "expanded" => Ok(font::Stretch::Expanded),
        "extra-expanded" => Ok(font::Stretch::ExtraExpanded),
        "ultra-expanded" => Ok(font::Stretch::UltraExpanded),
        _ => Err(serde::de::Error::invalid_value(
            serde::de::Unexpected::Str(&string),
            &"one of \
              \"ultra-condensed\", \
              \"extra-condensed\", \
              \"condensed\", \
              \"semi-condensed\", \
              \"normal\", \
              \"semi-expanded\", \
              \"expanded\", \
              \"extra-expanded\", or \
              \"ultra-expanded\"",
        )),
    }
}

fn deserialize_font_weight_from_string<'de, D>(
    deserializer: D,
) -> Result<font::Weight, D::Error>
where
    D: Deserializer<'de>,
{
    let string = String::deserialize(deserializer)?;

    match string.as_ref() {
        "thin" => Ok(font::Weight::Thin),
        "extra-light" => Ok(font::Weight::ExtraLight),
        "light" => Ok(font::Weight::Light),
        "normal" => Ok(font::Weight::Normal),
        "medium" => Ok(font::Weight::Medium),
        "semibold" => Ok(font::Weight::Semibold),
        "bold" => Ok(font::Weight::Bold),
        "extra-bold" => Ok(font::Weight::ExtraBold),
        "black" => Ok(font::Weight::Black),
        _ => Err(serde::de::Error::invalid_value(
            serde::de::Unexpected::Str(&string),
            &"one of \
              \"thin\", \
              \"extra-light\", \
              \"light\", \
              \"normal\", \
              \"medium\", \
              \"semibold\", \
              \"bold\", \
              \"extra-bold\", or \
              \"black\"",
        )),
    }
}

fn deserialize_optional_font_weight_from_string<'de, D>(
    deserializer: D,
) -> Result<Option<font::Weight>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Some(deserialize_font_weight_from_string(deserializer)?))
}

impl Config {
    pub fn config_dir() -> PathBuf {
        let dir = environment::config_dir();

        if !dir.exists() {
            create_owned_dir(dir.as_path())
                .expect("expected permissions to create config folder");
        }

        dir
    }

    pub fn sounds_dir() -> PathBuf {
        let dir = Self::config_dir().join("sounds");

        if !dir.exists() {
            create_owned_dir(dir.as_path())
                .expect("expected permissions to create sounds folder");
        }

        dir
    }

    pub fn themes_dir() -> PathBuf {
        let dir = Self::config_dir().join("themes");

        if !dir.exists() {
            create_owned_dir(dir.as_path())
                .expect("expected permissions to create themes folder");
        }

        dir
    }

    pub fn path() -> PathBuf {
        Self::config_dir().join(environment::CONFIG_FILE_NAME)
    }

    pub async fn load() -> Result<Self, Error> {
        use tokio::fs;

        #[derive(Deserialize, Debug)]
        #[serde(untagged)]
        pub enum ThemeKeys {
            Static(ThemeValue),
            Dynamic { light: ThemeValue, dark: ThemeValue },
        }

        #[derive(Deserialize, Debug, Clone)]
        #[serde(untagged)]
        enum ThemeValue {
            Single(String),
            Multiple(Vec<String>),
        }

        impl ThemeValue {
            fn to_vec(&self) -> Vec<String> {
                match self {
                    ThemeValue::Single(s) => vec![s.clone()],
                    ThemeValue::Multiple(v) => v.clone(),
                }
            }
        }

        impl Default for ThemeKeys {
            fn default() -> Self {
                Self::Static(ThemeValue::Single(String::default()))
            }
        }

        impl ThemeKeys {
            pub fn keys(&self) -> (String, Option<String>) {
                use rand::prelude::*;
                use rand_chacha::ChaCha8Rng;

                let mut rng = ChaCha8Rng::from_rng(&mut rand::rng());

                match self {
                    ThemeKeys::Static(theme_value) => {
                        let themes = theme_value.to_vec();

                        if themes.is_empty() {
                            (String::default(), None)
                        } else {
                            let selected =
                                themes.choose(&mut rng).unwrap_or(&themes[0]);
                            (selected.clone(), None)
                        }
                    }
                    ThemeKeys::Dynamic { light, dark } => {
                        let light_themes = light.to_vec();
                        let dark_themes = dark.to_vec();

                        let light_selected = if light_themes.is_empty() {
                            String::default()
                        } else {
                            light_themes
                                .choose(&mut rng)
                                .unwrap_or(&light_themes[0])
                                .clone()
                        };

                        let dark_selected = if dark_themes.is_empty() {
                            None
                        } else {
                            Some(
                                dark_themes
                                    .choose(&mut rng)
                                    .unwrap_or(&dark_themes[0])
                                    .clone(),
                            )
                        };

                        (light_selected, dark_selected)
                    }
                }
            }
        }

        #[derive(Deserialize)]
        #[serde(default)]
        pub struct Configuration {
            pub theme: ThemeKeys,
            pub servers: IndexMap<ServerName, Server>,
            pub context_menu: ContextMenu,
            pub proxy: Option<Proxy>,
            pub font: Font,
            pub scale_factor: ScaleFactor,
            pub buffer: Buffer,
            pub channel_monitor: ChannelMonitor,
            pub pane: Pane,
            pub sidebar: Sidebar,
            pub keyboard: Keyboard,
            pub notifications: Notifications,
            pub file_transfer: FileTransfer,
            pub filehost: Filehost,
            pub tooltips: Tooltips,
            pub window: Window,
            pub preview: Preview,
            pub highlights: Highlights,
            pub actions: Actions,
            pub ctcp: Ctcp,
            pub display: Display,
            pub logs: Logs,
            pub platform_specific: PlatformSpecific,
            pub runtime: Runtime,
            pub check_for_update_on_launch: bool,
            pub metadata: Metadata,
            pub config_editor: ConfigEditor,
        }

        impl Default for Configuration {
            fn default() -> Self {
                Self {
                    theme: ThemeKeys::default(),
                    servers: IndexMap::<ServerName, Server>::default(),
                    context_menu: ContextMenu::default(),
                    proxy: None,
                    font: Font::default(),
                    scale_factor: ScaleFactor::default(),
                    buffer: Buffer::default(),
                    channel_monitor: ChannelMonitor::default(),
                    pane: Pane::default(),
                    sidebar: Sidebar::default(),
                    keyboard: Keyboard::default(),
                    notifications: Notifications::default(),
                    file_transfer: FileTransfer::default(),
                    filehost: Filehost::default(),
                    tooltips: Tooltips::default(),
                    window: Window::default(),
                    preview: Preview::default(),
                    highlights: Highlights::default(),
                    actions: Actions::default(),
                    ctcp: Ctcp::default(),
                    display: Display::default(),
                    logs: Logs::default(),
                    platform_specific: PlatformSpecific::default(),
                    runtime: Runtime::default(),
                    check_for_update_on_launch: true,
                    metadata: Metadata::default(),
                    config_editor: ConfigEditor::default(),
                }
            }
        }

        let path = Self::path();
        if !path
            .try_exists()
            .map_err(|io_error| Error::LoadConfigFile(io_error.to_string()))?
        {
            return Err(Error::ConfigMissing);
        }
        let content = fs::read_to_string(path)
            .await
            .map_err(|e| Error::LoadConfigFile(e.to_string()))?;

        let config = toml::Deserializer::parse(content.as_ref())
            .map_err(|e| Error::Parse(ParseError::new(&content, &e)))?;

        let Configuration {
            theme,
            servers,
            context_menu,
            font,
            proxy,
            scale_factor,
            buffer,
            channel_monitor,
            sidebar,
            keyboard,
            notifications,
            file_transfer,
            filehost,
            tooltips,
            window,
            preview,
            pane,
            highlights,
            actions,
            ctcp,
            display,
            logs,
            platform_specific,
            runtime,
            check_for_update_on_launch,
            metadata,
            config_editor,
        } = serde_ignored::deserialize(config, |ignored| {
            log::warn!("[config.toml] Ignoring unknown setting: {ignored}");
        })
        .map_err(|e| Error::Parse(ParseError::new(&content, &e)))?;

        keyboard.validate()?;

        let mut proxy = proxy;
        if let Some(proxy) = &mut proxy {
            proxy
                .set_password(
                    keyring::proxy_password_key,
                    "global proxy configuration",
                )
                .await?;
        }

        let servers = ServerMap::new(
            servers,
            sidebar.order_channels_by,
            buffer.typing.clone(),
        )
        .await?;

        let appearance = Self::load_appearance(theme.keys())
            .await
            .unwrap_or_default();

        Ok(Config {
            appearance,
            context_menu,
            servers,
            font,
            proxy,
            scale_factor,
            buffer,
            channel_monitor,
            sidebar,
            keyboard,
            notifications,
            file_transfer,
            filehost,
            tooltips,
            window,
            preview,
            pane,
            highlights,
            actions,
            ctcp,
            display,
            logs,
            platform_specific,
            runtime,
            check_for_update_on_launch,
            metadata,
            config_editor,
        })
    }

    async fn load_appearance(
        theme_keys: (String, Option<String>),
    ) -> Result<Appearance, Error> {
        use tokio::fs;

        #[derive(Deserialize)]
        #[serde(untagged)]
        pub enum Data {
            V1 {
                #[serde(rename = "name")]
                _name: String,
            },
            V2(Styles),
        }

        let read_entry = |entry: fs::DirEntry| async move {
            let content = fs::read_to_string(entry.path()).await.ok()?;

            let data: Data = toml::from_str(content.as_ref()).ok()?;
            let name = entry.path().file_stem()?.to_string_lossy().to_string();

            match data {
                Data::V1 { .. } => None,
                Data::V2(colors) => Some(Theme::new(name, colors)),
            }
        };

        let mut all = vec![];
        let mut first_theme = Theme::default();
        let mut second_theme = theme_keys.1.clone().map(|_| Theme::default());
        let mut has_halloy_theme = false;

        let mut stream = ReadDirStream::new(
            fs::read_dir(Self::themes_dir()).await.map_err(|io_error| {
                Error::Io {
                    path: Self::themes_dir().display().to_string(),
                    context: None,
                    error: io_error.to_string(),
                }
            })?,
        );
        while let Some(entry) = stream.next().await {
            let Ok(entry) = entry else {
                continue;
            };

            let Some(file_name) = entry.file_name().to_str().map(String::from)
            else {
                continue;
            };

            if let Some(file_name) = file_name.strip_suffix(".toml")
                && let Some(theme) = read_entry(entry).await
            {
                if file_name == theme_keys.0 {
                    first_theme = theme.clone();
                }

                if Some(file_name) == theme_keys.1.as_deref() {
                    second_theme = Some(theme.clone());
                }

                if file_name.to_lowercase() == DEFAULT_THEME_NAME {
                    has_halloy_theme = true;
                }

                all.push(theme);
            }
        }

        if !has_halloy_theme {
            all.push(Theme::default());
        }

        let selected = if let Some(second_theme) = second_theme {
            appearance::Selected::dynamic(first_theme, second_theme)
        } else {
            appearance::Selected::specific(first_theme)
        };

        Ok(Appearance { selected, all })
    }

    pub fn load_logs() -> Option<Logs> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        pub struct Configuration {
            pub logs: Logs,
        }

        let path = Self::path();
        let content = std::fs::read_to_string(path).ok()?;

        let Configuration { logs } = toml::from_str(content.as_ref()).ok()?;

        Some(logs)
    }

    pub fn load_font() -> Option<Font> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        pub struct Configuration {
            pub font: Font,
        }

        let path = Self::path();
        let content = std::fs::read_to_string(path).ok()?;

        // This will still fail if there is invalid TOML in the file
        // outside the font table.
        let Configuration { font } = toml::from_str(content.as_ref()).ok()?;

        Some(font)
    }

    pub fn create_initial_config() {
        // Checks if a config file is there
        let config_file = Self::path();
        if config_file.exists() {
            return;
        }

        // Generate a unique nick
        let (rand_nick, rand_alt_nicks) = random_nicknames();

        // Replace placeholder nick with unique nick
        let config_string = CONFIG_TEMPLATE
            .replace("__NICKNAME__", rand_nick.as_str())
            .replace("__ALT_NICKS__", &rand_alt_nicks.join("\", \""));
        let config_bytes = config_string.as_bytes();

        // Create configuration path.
        let config_path = Self::config_dir().join("config.toml");

        let _ = create_owned_file(config_path.as_path(), config_bytes);
    }

    pub fn can_show_any_typing(&self) -> bool {
        self.buffer.typing.show
            || self
                .servers
                .servers()
                .any(|server| server.typing.show.is_some_and(|show| show))
    }
}

#[cfg(unix)]
fn create_owned_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_owned_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

#[cfg(unix)]
fn create_owned_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;

    file.write_all(contents)
}

#[cfg(not(unix))]
fn create_owned_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;

    file.write_all(contents)
}

#[cfg(unix)]
pub fn check_sensitive_file_permissions(
    server: &str,
    path: &Path,
    label: &str,
) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let mode = meta.permissions().mode();
        if mode & 0o077 != 0 {
            log::warn!(
                "[{}] {} {} has permissions 0{:o}; consider restricting to 0600",
                server,
                label,
                path.display(),
                mode & 0o777,
            );
        }
    }
}

#[cfg(not(unix))]
pub fn check_sensitive_file_permissions(
    _server: &str,
    _path: &Path,
    _label: &str,
) {
}

pub fn random_nicknames() -> (String, Vec<String>) {
    let mut rng = ChaCha8Rng::from_rng(&mut rand::rng());
    (
        random_nickname_with_seed(&mut rng),
        vec![
            random_nickname_with_seed(&mut rng),
            random_nickname_with_seed(&mut rng),
        ],
    )
}

pub fn random_nickname_with_seed<R: Rng>(rng: &mut R) -> String {
    let rand_digit: u16 = rng.random_range(1000..=9999);
    let rand_nick = format!("halloy{rand_digit}");

    rand_nick
}

#[derive(Debug, Clone)]
pub struct ParseError {
    /// Short description of the problem, e.g. `invalid basic string`.
    pub message: String,
    /// Full rendered error, including a snippet of the offending TOML.
    pub details: String,
    /// Zero-indexed line of the parse error in the config file.
    pub line: Option<usize>,
}

impl ParseError {
    fn new(content: &str, error: &toml::de::Error) -> Self {
        let line = error.span().map(|span| {
            content[..span.start.min(content.len())]
                .matches('\n')
                .count()
        });

        Self {
            message: error.message().to_owned(),
            details: error.to_string(),
            line,
        }
    }
}

#[derive(Debug, Error, Clone)]
pub enum Error {
    #[error("Config file could not be read: {0}")]
    LoadConfigFile(String),
    #[error(
        "Command `{command}` could not be run for server `{server}`: {error}"
    )]
    ExecutePasswordCommand {
        server: String,
        command: String,
        error: String,
    },
    #[error("Unable to read `{path}`{}: {error}", context.as_ref().map_or("", |context| context))]
    Io {
        path: String,
        context: Option<String>,
        error: String,
    },
    #[error("{}", .0.details)]
    Parse(ParseError),
    #[error("UTF8 parsing error: {0}")]
    StrUtf8Error(#[from] str::Utf8Error),
    #[error("UTF8 parsing error: {0}")]
    StringUtf8Error(#[from] string::FromUtf8Error),
    #[error(transparent)]
    LoadSounds(#[from] audio::LoadError),
    #[error(
        "Only one of password, password_file, password_command and password_keyring can be set. Multiple set for server {server}."
    )]
    DuplicatePassword { server: String },
    #[error(
        "Only one of nick_password, nick_password_file, nick_password_command and nick_password_keyring can be set. Multiple set for server {server}."
    )]
    DuplicateNickPassword { server: String },
    #[error(
        "Only one of channel_keys and channel_keys_keyring can be set for channel `{channel}` on server `{server}`."
    )]
    DuplicateChannelKey { server: String, channel: String },
    #[error(
        "Only one of password and password_keyring can be set for {label} in {context}."
    )]
    DuplicateProxyPassword { label: String, context: String },
    #[error(
        "Only one of password, password_file, password_command and password_keyring can be set for {label} in {context}."
    )]
    DuplicateSaslPassword { label: String, context: String },
    #[error(
        "{label} must be set for {context}; configure one of password, password_file, password_command or password_keyring."
    )]
    MissingSaslPassword { label: String, context: String },
    #[error("Keybind \"{}\" is assigned to multiple actions: {}", keybind.as_config_string(), actions.as_config_string())]
    KeyBindConflict { keybind: KeyBind, actions: Commands },
    #[error("Keybind \"{}\" is assigned to multiple actions: {}", keybind.as_config_string(), actions.as_config_string())]
    FocusKeyBindConflict {
        keybind: KeyBind,
        actions: FocusCommands,
    },
    #[error("{label} keyring entry `{key}` is missing for {context}.")]
    MissingKeyringPasswordEntry {
        label: String,
        context: String,
        key: String,
    },
    #[error("could not access keyring entry `{key}`: {error}")]
    Keyring { key: String, error: String },
    #[error("Config does not exist")]
    ConfigMissing,
}
