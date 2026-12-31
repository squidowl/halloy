use std::hash::Hash;
use std::str::FromStr;
use std::{fmt, ops};

use iced_core::keyboard::{self, key};
use serde::Deserialize;

use crate::format;

pub fn shortcut(key_bind: KeyBind, command: Command) -> Shortcut {
    Shortcut { key_bind, command }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcut {
    key_bind: KeyBind,
    command: Command,
}

impl Shortcut {
    pub fn execute(&self, key_bind: &KeyBind) -> Option<Command> {
        (self.key_bind == *key_bind).then_some(self.command)
    }
}

impl KeyBind {
    /// Built-in (non-configurable) gestures while a message selection is active
    pub fn builtin_focus_command(&self) -> Option<FocusCommand> {
        let KeyBind::Bind {
            key_code,
            modifiers,
        } = self
        else {
            return None;
        };

        if !modifiers.0.is_empty() {
            return None;
        }

        match &key_code.0 {
            keyboard::Key::Named(key::Named::ArrowUp) => Some(FocusCommand::Up),
            keyboard::Key::Named(key::Named::ArrowDown) => {
                Some(FocusCommand::Down)
            }
            keyboard::Key::Named(key::Named::ArrowRight) => {
                Some(FocusCommand::Right)
            }
            keyboard::Key::Named(key::Named::ArrowLeft) => {
                Some(FocusCommand::Left)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyBinds(Vec<KeyBind>);

impl KeyBinds {
    pub fn iter(&self) -> impl Iterator<Item = &KeyBind> {
        self.0.iter()
    }

    pub fn primary(&self) -> Option<&KeyBind> {
        self.0.first()
    }
}

impl From<KeyBind> for KeyBinds {
    fn from(value: KeyBind) -> Self {
        match value {
            KeyBind::Bind { .. } => Self(vec![value]),
            KeyBind::Unbind => Self::default(),
        }
    }
}

impl From<Vec<KeyBind>> for KeyBinds {
    fn from(value: Vec<KeyBind>) -> Self {
        let mut unique = Vec::with_capacity(value.len());

        for key_bind in value {
            if matches!(key_bind, KeyBind::Unbind) || unique.contains(&key_bind)
            {
                continue;
            }

            unique.push(key_bind);
        }

        Self(unique)
    }
}

impl<'de> Deserialize<'de> for KeyBinds {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Input {
            Single(KeyBind),
            Multiple(Vec<KeyBind>),
        }

        let keybinds = match Input::deserialize(deserializer)? {
            Input::Single(key_bind) => return Ok(Self::from(key_bind)),
            Input::Multiple(key_binds) => key_binds,
        };

        let mut unique = Vec::with_capacity(keybinds.len());

        for key_bind in keybinds {
            if matches!(key_bind, KeyBind::Unbind) || unique.contains(&key_bind)
            {
                continue;
            }

            unique.push(key_bind);
        }

        Ok(Self(unique))
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::EnumIter,
)]
#[strum(serialize_all = "snake_case")]
pub enum Command {
    MoveUp,
    MoveDown,
    MoveLeft,
    MoveRight,
    NewHorizontalBuffer,
    NewVerticalBuffer,
    CloseBuffer,
    MaximizeBuffer,
    RestoreBuffer,
    CycleNextBuffer,
    CyclePreviousBuffer,
    LeaveBuffer,
    ToggleNicklist,
    ToggleTopic,
    ToggleSidebar,
    ToggleFullscreen,
    CommandBar,
    ReloadConfiguration,
    FileTransfers,
    Logs,
    ThemeEditor,
    Highlights,
    Search,
    ChannelMonitor,
    QuitApplication,
    ScrollUpPage,
    ScrollDownPage,
    ScrollToTop,
    ScrollToBottom,
    ScrollToBacklog,
    CycleNextUnreadBuffer,
    CyclePreviousUnreadBuffer,
    MarkAsRead,
    ConfigEditorSave,
    OpenConfigEditor,
    OpenConfigFile,
    ShowMutedBuffers,
    HideMutedBuffers,
    FocusUp,
    FocusDown,
    FocusLeft,
    FocusRight,
}

/// Message-focus actions. Unlike [`Command`], these are matched against live
/// config in the dashboard (gated on the event being ignored) rather than
/// dispatched through the shortcut widget, so they don't fire while typing.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::EnumIter,
)]
#[strum(prefix = "focus_", serialize_all = "snake_case")]
pub enum FocusCommand {
    Up,
    Down,
    Right,
    Left,
    Activate,
    ActivateAlt,
    Reply,
    React,
    Redact,
}

macro_rules! default {
    ($name:ident) => {
        pub fn $name() -> KeyBind {
            KeyBind::Unbind
        }
    };
    ($name:ident, $k:tt) => {
        pub fn $name() -> KeyBind {
            KeyBind::Bind {
                key_code: KeyCode(iced_core::keyboard::Key::Named(
                    iced_core::keyboard::key::Named::$k,
                )),
                modifiers: Modifiers::default(),
            }
        }
    };
    ($name:ident, $k:literal, $m:expr) => {
        pub fn $name() -> KeyBind {
            KeyBind::Bind {
                key_code: KeyCode(iced_core::keyboard::Key::Character(
                    $k.into(),
                )),
                modifiers: $m,
            }
        }
    };
    ($name:ident, $k:tt, $m:expr) => {
        pub fn $name() -> KeyBind {
            KeyBind::Bind {
                key_code: KeyCode(iced_core::keyboard::Key::Named(
                    iced_core::keyboard::key::Named::$k,
                )),
                modifiers: $m,
            }
        }
    };
}

#[derive(Debug, Clone, Default)]
pub struct Commands(Vec<Command>);

impl From<Vec<Command>> for Commands {
    fn from(commands: Vec<Command>) -> Self {
        Self(commands)
    }
}

impl Commands {
    pub fn as_config_string(&self) -> String {
        format::join(&self.0)
    }
}

#[derive(Debug, Clone, Default)]
pub struct FocusCommands(Vec<FocusCommand>);

impl From<Vec<FocusCommand>> for FocusCommands {
    fn from(commands: Vec<FocusCommand>) -> Self {
        Self(commands)
    }
}

impl FocusCommands {
    pub fn as_config_string(&self) -> String {
        format::join(&self.0)
    }
}

#[derive(Debug, Clone, Eq, Ord, PartialOrd)]
pub enum KeyBind {
    Bind {
        key_code: KeyCode,
        modifiers: Modifiers,
    },
    Unbind,
}

impl fmt::Display for KeyBind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyBind::Bind {
                key_code,
                modifiers,
            } => {
                if modifiers.is_empty() {
                    write!(f, "{key_code}")
                } else {
                    write!(f, "{modifiers} {key_code}")
                }
            }
            KeyBind::Unbind => write!(f, ""),
        }
    }
}

impl KeyBind {
    pub fn as_config_string(&self) -> String {
        match self {
            KeyBind::Bind {
                key_code,
                modifiers,
            } => {
                let key_code = key_code.to_string().to_lowercase();

                if modifiers.is_empty() {
                    key_code
                } else {
                    format!("{}+{}", modifiers.as_config_string(), key_code)
                }
            }
            KeyBind::Unbind => String::new(),
        }
    }

    pub fn eq_ignore_modifiers(&self, other: &KeyBind) -> bool {
        if let KeyBind::Bind {
            key_code: self_key_code,
            ..
        } = self
            && let KeyBind::Bind {
                key_code: other_key_code,
                ..
            } = other
        {
            self_key_code == other_key_code
        } else {
            false
        }
    }
}

impl PartialEq for KeyBind {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                KeyBind::Bind {
                    key_code: a,
                    modifiers: a_modifiers,
                },
                KeyBind::Bind {
                    key_code: b,
                    modifiers: b_modifiers,
                },
            ) => {
                if a_modifiers != b_modifiers {
                    return false;
                }

                match (&a.0, &b.0) {
                    // SHIFT modifier effects if this comes across as `a` or `A`, but
                    // we explicitly define / check modifiers so it doesn't matter if
                    // user defined it as `a` or `A` in their keymap
                    (
                        keyboard::Key::Character(a),
                        keyboard::Key::Character(b),
                    ) => a.to_lowercase() == b.to_lowercase(),
                    (a, b) => a == b,
                }
            }
            (KeyBind::Unbind, KeyBind::Unbind) => true,
            _ => false,
        }
    }
}

impl Hash for KeyBind {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match self {
            KeyBind::Bind {
                key_code,
                modifiers,
            } => {
                modifiers.hash(state);
                if let keyboard::Key::Character(c) = &key_code.0 {
                    keyboard::Key::Character(c.to_lowercase()).hash(state);
                } else {
                    key_code.hash(state);
                }
            }
            KeyBind::Unbind => {
                std::mem::discriminant(self).hash(state);
            }
        }
    }
}

pub fn select_all() -> KeyBind {
    KeyBind::Bind {
        key_code: KeyCode(iced_core::keyboard::Key::Character("a".into())),
        modifiers: COMMAND,
    }
}

pub fn cut() -> KeyBind {
    KeyBind::Bind {
        key_code: KeyCode(iced_core::keyboard::Key::Character("x".into())),
        modifiers: COMMAND,
    }
}

pub fn copy() -> KeyBind {
    KeyBind::Bind {
        key_code: KeyCode(iced_core::keyboard::Key::Character("c".into())),
        modifiers: COMMAND,
    }
}

pub fn paste() -> KeyBind {
    KeyBind::Bind {
        key_code: KeyCode(iced_core::keyboard::Key::Character("v".into())),
        modifiers: COMMAND,
    }
}

// For defaults check the platform specific defaults:
// macOS: https://support.apple.com/en-us/102650
// Windows: https://support.microsoft.com/en-us/windows/keyboard-shortcuts-in-windows-dcc61a57-8ff0-cffe-9796-cb9706c75eec
// Linux FreeDesktop (not ready yet): https://wiki.freedesktop.org/www/Specifications/default-keys-spec/
// Linux - KDE: https://docs.kde.org/stable5/en/khelpcenter/fundamentals/kbd.html
// Linux - Gnome: https://help.gnome.org/users/gnome-help/stable/keyboard-nav.html.en

impl KeyBind {
    default!(move_up, ArrowUp, COMMAND | ALT);
    default!(move_down, ArrowDown, COMMAND | ALT);
    default!(move_left, ArrowLeft, COMMAND | ALT);
    default!(move_right, ArrowRight, COMMAND | ALT);
    default!(new_horizontal_buffer);
    default!(new_vertical_buffer);
    default!(close_buffer, "w", COMMAND);
    default!(maximize_buffer, ArrowUp, COMMAND | SHIFT);
    default!(restore_buffer, ArrowDown, COMMAND | SHIFT);
    default!(cycle_next_buffer, Tab, CTRL);
    default!(cycle_previous_buffer, Tab, CTRL | SHIFT);
    default!(leave_buffer, "w", COMMAND | SHIFT);
    default!(toggle_nick_list, "m", COMMAND | ALT);
    default!(toggle_sidebar, "b", COMMAND | ALT);
    default!(toggle_topic, "t", COMMAND | ALT);
    #[cfg(target_os = "macos")]
    default!(toggle_fullscreen, "f", COMMAND | CTRL);
    #[cfg(not(target_os = "macos"))]
    default!(toggle_fullscreen, F11);
    default!(command_bar, "k", COMMAND);
    default!(reload_configuration, "r", COMMAND);
    default!(file_transfers, "j", COMMAND);
    default!(logs, "l", COMMAND);
    default!(theme_editor, "t", COMMAND);
    default!(highlights, "i", COMMAND);
    default!(search, "f", COMMAND | SHIFT);
    default!(channel_monitor);
    default!(scroll_up_page, PageUp);
    default!(scroll_down_page, PageDown);
    // Don't use HOME / END since text input is always focused
    default!(scroll_to_top, ArrowUp, COMMAND);
    default!(scroll_to_bottom, ArrowDown, COMMAND);
    default!(scroll_to_backlog, PageUp, COMMAND);
    default!(cycle_next_unread_buffer, "`", CTRL);
    default!(cycle_previous_unread_buffer, "`", CTRL | SHIFT);
    // Command + m is minimize in macOS
    default!(mark_as_read, "m", COMMAND | SHIFT);
    default!(config_editor_save, "s", COMMAND);
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    default!(quit_application, "q", CTRL);
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    default!(quit_application);
    #[cfg(target_os = "macos")]
    default!(open_config_editor, ",", COMMAND);
    #[cfg(not(target_os = "macos"))]
    default!(open_config_editor, ",", CTRL);
    default!(open_config_file);
    default!(show_muted_buffers);
    default!(hide_muted_buffers);
    #[cfg(target_os = "macos")]
    default!(focus_up, ArrowUp, CTRL);
    #[cfg(not(target_os = "macos"))]
    default!(focus_up, ArrowUp, ALT);
    #[cfg(target_os = "macos")]
    default!(focus_down, ArrowDown, CTRL);
    #[cfg(not(target_os = "macos"))]
    default!(focus_down, ArrowDown, ALT);
    #[cfg(target_os = "macos")]
    default!(focus_left, ArrowLeft, CTRL);
    #[cfg(not(target_os = "macos"))]
    default!(focus_left, ArrowLeft, ALT);
    #[cfg(target_os = "macos")]
    default!(focus_right, ArrowRight, CTRL);
    #[cfg(not(target_os = "macos"))]
    default!(focus_right, ArrowRight, ALT);
    pub fn focus_activate() -> Vec<KeyBind> {
        vec![
            KeyBind::Bind {
                key_code: KeyCode(iced_core::keyboard::Key::Named(
                    iced_core::keyboard::key::Named::Enter,
                )),
                modifiers: Modifiers::default(),
            },
            KeyBind::Bind {
                key_code: KeyCode(iced_core::keyboard::Key::Named(
                    iced_core::keyboard::key::Named::Space,
                )),
                modifiers: Modifiers::default(),
            },
        ]
    }
    pub fn focus_activate_alt() -> Vec<KeyBind> {
        vec![
            KeyBind::Bind {
                key_code: KeyCode(iced_core::keyboard::Key::Named(
                    iced_core::keyboard::key::Named::Enter,
                )),
                modifiers: SHIFT,
            },
            KeyBind::Bind {
                key_code: KeyCode(iced_core::keyboard::Key::Named(
                    iced_core::keyboard::key::Named::Space,
                )),
                modifiers: SHIFT,
            },
        ]
    }
    default!(focus_reply, "r", Modifiers::default());
    default!(focus_react, "=", Modifiers::default());
    pub fn focus_redact() -> Vec<KeyBind> {
        vec![
            KeyBind::Bind {
                key_code: KeyCode(iced_core::keyboard::Key::Named(
                    iced_core::keyboard::key::Named::Backspace,
                )),
                modifiers: Modifiers::default(),
            },
            KeyBind::Bind {
                key_code: KeyCode(iced_core::keyboard::Key::Named(
                    iced_core::keyboard::key::Named::Delete,
                )),
                modifiers: Modifiers::default(),
            },
        ]
    }
}

impl From<(keyboard::Key, keyboard::Modifiers)> for KeyBind {
    fn from(
        (key_code, modifiers): (keyboard::Key, keyboard::Modifiers),
    ) -> Self {
        KeyBind::Bind {
            key_code: KeyCode(key_code),
            modifiers: Modifiers(modifiers),
        }
    }
}

impl<'de> Deserialize<'de> for KeyBind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de;

        let string = String::deserialize(deserializer)?;

        // Check if the string is "none" or "noop"
        let trimmed = string.trim();
        if trimmed.eq_ignore_ascii_case("none")
            || trimmed.eq_ignore_ascii_case("noop")
        {
            return Ok(KeyBind::Unbind);
        }

        let parts = string.trim().split('+').collect::<Vec<_>>();

        let (key_code, modifiers) = match parts.len() {
            0 => return Err(de::Error::custom("empty keybind")),
            1 => (
                parts[0].parse::<KeyCode>().map_err(de::Error::custom)?,
                Modifiers::default(),
            ),
            _ => {
                let modifiers = parts[..parts.len() - 1]
                    .iter()
                    .map(|s| s.parse::<Modifiers>())
                    .collect::<Result<Vec<_>, ParseError>>()
                    .map_err(de::Error::custom)?
                    .into_iter()
                    .fold(Modifiers::default(), ops::BitOr::bitor);
                let key_code = parts[parts.len() - 1]
                    .parse::<KeyCode>()
                    .map_err(de::Error::custom)?;
                (key_code, modifiers)
            }
        };

        Ok(KeyBind::Bind {
            key_code,
            modifiers,
        })
    }
}

#[derive(Debug, Hash, Ord, PartialOrd, PartialEq, Eq, Clone)]
pub struct KeyCode(keyboard::Key);

#[derive(Debug, Hash, Ord, PartialOrd, PartialEq, Eq, Clone, Copy, Default)]
pub struct Modifiers(keyboard::Modifiers);

const CTRL: Modifiers = Modifiers(keyboard::Modifiers::CTRL);
const SHIFT: Modifiers = Modifiers(keyboard::Modifiers::SHIFT);
const ALT: Modifiers = Modifiers(keyboard::Modifiers::ALT);
const COMMAND: Modifiers = Modifiers(keyboard::Modifiers::COMMAND);

impl From<keyboard::Modifiers> for Modifiers {
    fn from(modifiers: keyboard::Modifiers) -> Self {
        Self(modifiers)
    }
}

impl ops::BitOr for Modifiers {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl fmt::Display for Modifiers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut mods = vec![];
        let inner = self.0;

        if inner.contains(keyboard::Modifiers::SHIFT) {
            mods.push("Shift");
        }
        if inner.contains(keyboard::Modifiers::CTRL) {
            if cfg!(target_os = "macos") {
                // macOS: ⌃
                mods.push("\u{2303}");
            } else {
                mods.push("Ctrl");
            }
        }
        if inner.contains(keyboard::Modifiers::ALT) {
            if cfg!(target_os = "macos") {
                // macOS: ⌥
                mods.push("\u{2325}");
            } else {
                mods.push("Alt");
            }
        }
        if inner.contains(keyboard::Modifiers::LOGO) {
            // macOS: ⌘
            mods.push("\u{2318}");
        }

        if mods.is_empty() {
            write!(f, "")
        } else {
            write!(f, "{}", mods.join(" "))
        }
    }
}

impl Modifiers {
    fn as_config_string(&self) -> String {
        let mut mods = vec![];
        let inner = self.0;

        if inner.contains(keyboard::Modifiers::SHIFT) {
            mods.push("shift");
        }
        if inner.contains(keyboard::Modifiers::CTRL) {
            mods.push("ctrl");
        }
        if inner.contains(keyboard::Modifiers::ALT) {
            if cfg!(target_os = "macos") {
                mods.push("opt");
            } else {
                mods.push("alt");
            }
        }
        if inner.contains(keyboard::Modifiers::LOGO) {
            if cfg!(target_os = "macos") {
                mods.push("cmd");
            } else if cfg!(target_os = "windows") {
                mods.push("win");
            } else {
                mods.push("super");
            }
        }

        mods.join("+")
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Display for KeyCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = match self.0.clone() {
            key::Key::Named(name) => {
                let named = match name {
                    key::Named::Escape => "Esc",
                    key::Named::F1 => "F1",
                    key::Named::F2 => "F2",
                    key::Named::F3 => "F3",
                    key::Named::F4 => "F4",
                    key::Named::F5 => "F5",
                    key::Named::F6 => "F6",
                    key::Named::F7 => "F7",
                    key::Named::F8 => "F8",
                    key::Named::F9 => "F9",
                    key::Named::F10 => "F10",
                    key::Named::F11 => "F11",
                    key::Named::F12 => "F12",
                    key::Named::F13 => "F13",
                    key::Named::F14 => "F14",
                    key::Named::F15 => "F15",
                    key::Named::F16 => "F16",
                    key::Named::F17 => "F17",
                    key::Named::F18 => "F18",
                    key::Named::F19 => "F19",
                    key::Named::F20 => "F20",
                    key::Named::F21 => "F21",
                    key::Named::F22 => "F22",
                    key::Named::F23 => "F23",
                    key::Named::F24 => "F24",
                    key::Named::Home => "Home",
                    key::Named::Delete => "Delete",
                    key::Named::End => "End",
                    key::Named::PageDown => "PageDown",
                    key::Named::PageUp => "PageUp",
                    key::Named::ArrowLeft => "←",
                    key::Named::ArrowUp => "↑",
                    key::Named::ArrowRight => "→",
                    key::Named::ArrowDown => "↓",
                    key::Named::Backspace => "Backspace",
                    key::Named::Enter => "Enter",
                    key::Named::Space => "Space",
                    key::Named::NumLock => "NumLock",
                    key::Named::Alt => "Alt",
                    key::Named::Tab => "Tab",
                    key::Named::Pause => "Pause",
                    key::Named::Insert => "Insert",
                    key::Named::Cut => "Cut",
                    key::Named::Paste => "Paste",
                    key::Named::Copy => "Copy",
                    key::Named::AudioVolumeDown => "VolumeDown",
                    key::Named::AudioVolumeUp => "VolumeUp",
                    key::Named::Shift => "Shift",
                    key::Named::Control => "Control",
                    key::Named::AudioVolumeMute => "Mute",
                    key::Named::MediaStop => "MediaStop",
                    key::Named::MediaPause => "MediaPause",
                    key::Named::MediaTrackNext => "MediaTrackNext",
                    key::Named::MediaTrackPrevious => "MediaTrackPrev",
                    _ => "",
                };

                named.to_string()
            }
            key::Key::Character(c) => c.to_uppercase(),
            key::Key::Unidentified => String::new(),
        };

        write!(f, "{key}")
    }
}

impl FromStr for KeyCode {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(match s.to_ascii_lowercase().as_str() {
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "0" | "a"
            | "b" | "c" | "d" | "e" | "f" | "g" | "h" | "i" | "j" | "k"
            | "l" | "m" | "n" | "o" | "p" | "q" | "r" | "s" | "t" | "u"
            | "v" | "w" | "x" | "y" | "z" | "`" | "-" | "=" | "[" | "]"
            | "\\" | ";" | "'" | "," | "." | "/" => {
                keyboard::Key::Character(s.into())
            }
            "escape" | "esc" => keyboard::Key::Named(key::Named::Escape),
            "f1" => keyboard::Key::Named(key::Named::F1),
            "f2" => keyboard::Key::Named(key::Named::F2),
            "f3" => keyboard::Key::Named(key::Named::F3),
            "f4" => keyboard::Key::Named(key::Named::F4),
            "f5" => keyboard::Key::Named(key::Named::F5),
            "f6" => keyboard::Key::Named(key::Named::F6),
            "f7" => keyboard::Key::Named(key::Named::F7),
            "f8" => keyboard::Key::Named(key::Named::F8),
            "f9" => keyboard::Key::Named(key::Named::F9),
            "f10" => keyboard::Key::Named(key::Named::F10),
            "f11" => keyboard::Key::Named(key::Named::F11),
            "f12" => keyboard::Key::Named(key::Named::F12),
            "f13" => keyboard::Key::Named(key::Named::F13),
            "f14" => keyboard::Key::Named(key::Named::F14),
            "f15" => keyboard::Key::Named(key::Named::F15),
            "f16" => keyboard::Key::Named(key::Named::F16),
            "f17" => keyboard::Key::Named(key::Named::F17),
            "f18" => keyboard::Key::Named(key::Named::F18),
            "f19" => keyboard::Key::Named(key::Named::F19),
            "f20" => keyboard::Key::Named(key::Named::F20),
            "f21" => keyboard::Key::Named(key::Named::F21),
            "f22" => keyboard::Key::Named(key::Named::F22),
            "f23" => keyboard::Key::Named(key::Named::F23),
            "f24" => keyboard::Key::Named(key::Named::F24),
            "home" => keyboard::Key::Named(key::Named::Home),
            "delete" => keyboard::Key::Named(key::Named::Delete),
            "end" => keyboard::Key::Named(key::Named::End),
            "pagedown" => keyboard::Key::Named(key::Named::PageDown),
            "pageup" => keyboard::Key::Named(key::Named::PageUp),
            "left" => keyboard::Key::Named(key::Named::ArrowLeft),
            "up" => keyboard::Key::Named(key::Named::ArrowUp),
            "right" => keyboard::Key::Named(key::Named::ArrowRight),
            "down" => keyboard::Key::Named(key::Named::ArrowDown),
            "backspace" => keyboard::Key::Named(key::Named::Backspace),
            "enter" => keyboard::Key::Named(key::Named::Enter),
            "space" => keyboard::Key::Named(key::Named::Space),
            "numlock" => keyboard::Key::Named(key::Named::NumLock),
            "alt" => keyboard::Key::Named(key::Named::Alt),
            "tab" => keyboard::Key::Named(key::Named::Tab),
            "pause" => keyboard::Key::Named(key::Named::Pause),
            "insert" => keyboard::Key::Named(key::Named::Insert),
            "cut" => keyboard::Key::Named(key::Named::Cut),
            "paste" => keyboard::Key::Named(key::Named::Paste),
            "copy" => keyboard::Key::Named(key::Named::Copy),
            "volumedown" => keyboard::Key::Named(key::Named::AudioVolumeDown),
            "volumeup" => keyboard::Key::Named(key::Named::AudioVolumeUp),
            "shift" => keyboard::Key::Named(key::Named::Shift),
            "control" => keyboard::Key::Named(key::Named::Control),
            "mute" => keyboard::Key::Named(key::Named::AudioVolumeMute),
            "mediastop" => keyboard::Key::Named(key::Named::MediaStop),
            "mediapause" => keyboard::Key::Named(key::Named::MediaPause),
            "mediatracknext" => {
                keyboard::Key::Named(key::Named::MediaTrackNext)
            }
            "mediatrackprev" => {
                keyboard::Key::Named(key::Named::MediaTrackPrevious)
            }
            _ => return Err(ParseError::InvalidKeyCode(s.to_string())),
        }))
    }
}

impl FromStr for Modifiers {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(match s.to_lowercase().as_str() {
            "shift" => keyboard::Modifiers::SHIFT,
            "ctrl" => keyboard::Modifiers::CTRL,
            "alt" | "option" | "opt" => keyboard::Modifiers::ALT,
            "cmd" | "command" => keyboard::Modifiers::COMMAND,
            "logo" | "super" | "windows" => keyboard::Modifiers::LOGO,
            _ => return Err(ParseError::InvalidModifier(s.to_string())),
        }))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("invalid keycode: {0}")]
    InvalidKeyCode(String),
    #[error("invalid modifier: {0}")]
    InvalidModifier(String),
}
