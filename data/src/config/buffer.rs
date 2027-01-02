use hashbrown::{HashMap, HashSet};
use iced::Color;
use icu_calendar::cal::Iso;
use icu_datetime::DateTimeFormatter;
use icu_datetime::fieldsets::{MDE, YMD, YMDE};
use icu_time::zone::models::AtTime;
use icu_time::{TimeZoneInfo, ZonedDateTime};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff_icu::ConvertFrom as _;
use serde::{Deserialize, Deserializer};

pub use self::channel::{Channel, ChannelNameCasing};
pub use self::hide_consecutive::{HideConsecutive, HideConsecutiveEnabled};
pub use self::nickname::Offline;
pub use self::redaction::Redaction;
pub use self::typing::{Style, Typing};
pub use crate::appearance::theme::{alpha_color, muted_color};
use crate::buffer::{
    self, BacklogSeparator, DateSeparators, SkinTone, StatusMessagePrefix,
};
use crate::config::buffer::nickname::Nickname;
use crate::config::buffer::text_input::TextInput;
use crate::config::inclusivities::{
    Inclusivities, is_target_channel_included, is_target_query_included,
};
use crate::message::source;
use crate::target::TargetRef;
use crate::time::RFC3339_WITH_MILLIS;
use crate::{Server, isupport};

pub mod channel;
pub mod hide_consecutive;
pub mod nickname;
pub mod redaction;
pub mod text_input;
pub mod typing;

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct Buffer {
    pub timestamp: buffer::Timestamp,
    pub nickname: Nickname,
    pub text_input: TextInput,
    pub channel: Channel,
    pub server_messages: ServerMessages,
    pub internal_messages: InternalMessages,
    pub status_message_prefix: StatusMessagePrefix,
    pub chathistory: Chathistory,
    pub backlog_separator: BacklogSeparator,
    pub date_separators: DateSeparators,
    pub commands: Commands,
    pub emojis: Emojis,
    pub mark_as_read: MarkAsRead,
    pub url: Url,
    pub line_spacing: u32,
    pub message_layout: MessageLayout,
    pub scroll_position_on_open: ScrollPosition,
    #[serde(alias = "typing_indicator")]
    pub typing: Typing,
    pub redaction: Redaction,
    pub close: Close,
    pub reply: Reply,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct Close {
    pub query: CloseQuery,
}

#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MessageLayout {
    #[default]
    Traditional,
    Bubbles,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CloseQuery {
    #[default]
    Keep,
    #[serde(alias = "close")]
    ClosePane,
    CloseBuffer,
}

impl CloseQuery {
    pub fn close(&self, replaced: bool) -> bool {
        if replaced {
            matches!(self, Self::CloseBuffer)
        } else {
            matches!(self, Self::CloseBuffer | Self::ClosePane)
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Reply {
    pub enabled: bool,
    pub show_icon: bool,
    pub icon_size: f32,
    pub insert_nick: bool,
    pub hide_redundant_nicks: bool,
    pub highlight_hovered_message: bool,
    pub tooltip: ReplyTooltip,
}

impl Default for Reply {
    fn default() -> Self {
        Self {
            enabled: true,
            show_icon: false,
            icon_size: 10.0,
            insert_nick: true,
            hide_redundant_nicks: true,
            highlight_hovered_message: true,
            tooltip: ReplyTooltip::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ReplyTooltip {
    pub enabled: bool,
    pub delay: u64,
    pub max_width: f32,
    pub max_chars: usize,
}

impl Default for ReplyTooltip {
    fn default() -> Self {
        Self {
            enabled: true,
            delay: 500,
            max_width: 600.0,
            max_chars: 1024,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Emojis {
    pub show_picker: bool,
    pub skin_tone: SkinTone,
    pub auto_replace: bool,
    pub characters_to_trigger_picker: usize,
}

impl Default for Emojis {
    fn default() -> Self {
        Self {
            show_picker: true,
            skin_tone: SkinTone::default(),
            auto_replace: true,
            characters_to_trigger_picker: 2,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct Url {
    pub prompt_before_open: bool,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScrollPosition {
    #[default]
    OldestUnread,
    Newest,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct MarkAsRead {
    pub on_application_exit: bool,
    pub on_buffer_close: OnBufferClose,
    pub on_scroll_to_bottom: bool,
    pub on_message_sent: bool,
    pub on_message: OnMessage,
}

impl Default for MarkAsRead {
    fn default() -> Self {
        Self {
            on_application_exit: false,
            on_buffer_close: OnBufferClose::default(),
            on_scroll_to_bottom: true,
            on_message_sent: true,
            on_message: OnMessage::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum OnBufferClose {
    Bool(bool),
    Condition(OnBufferCloseCondition),
}

impl Default for OnBufferClose {
    fn default() -> Self {
        Self::Condition(OnBufferCloseCondition::ScrolledToBottom)
    }
}

impl OnBufferClose {
    pub fn mark_as_read(&self, is_scrolled_to_bottom: bool) -> bool {
        match self {
            OnBufferClose::Bool(mark) => *mark,
            OnBufferClose::Condition(_) => is_scrolled_to_bottom,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnBufferCloseCondition {
    ScrolledToBottom,
}

#[derive(Debug, Default, Clone)]
pub enum OnMessage {
    #[default]
    Focused,
    Open,
    None,
}

impl<'de> Deserialize<'de> for OnMessage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum Enum {
            #[serde(alias = "focused-buffer")]
            Focused,
            #[serde(alias = "open-buffers")]
            Open,
            None,
        }

        #[derive(Deserialize)]
        #[serde(untagged)]
        enum OnMessageCondition {
            Enum(Enum),
            Bool(bool),
        }

        match OnMessageCondition::deserialize(deserializer)? {
            OnMessageCondition::Enum(on_message) => Ok(match on_message {
                Enum::Focused => Self::Focused,
                Enum::Open => Self::Open,
                Enum::None => Self::None,
            }),
            OnMessageCondition::Bool(boolean) => {
                if boolean {
                    Ok(Self::Open)
                } else {
                    Ok(Self::None)
                }
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct Quit {
    #[serde(
        deserialize_with = "crate::serde::deserialize_empty_string_as_none"
    )]
    pub default_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct Part {
    #[serde(
        deserialize_with = "crate::serde::deserialize_empty_string_as_none"
    )]
    pub default_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Exec {
    pub enabled: bool,
    pub timeout: u64,
    pub max_output_bytes: usize,
}

impl Default for Exec {
    fn default() -> Self {
        Self {
            enabled: false,
            timeout: 5,
            max_output_bytes: 4096,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct SysInfo {
    pub cpu: bool,
    pub memory: bool,
    pub gpu: bool,
    pub os: bool,
    pub uptime: bool,
}

impl Default for SysInfo {
    fn default() -> Self {
        Self {
            cpu: true,
            memory: true,
            gpu: true,
            os: true,
            uptime: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Commands {
    pub show_description: bool,
    pub exec: Exec,
    pub sysinfo: SysInfo,
    pub quit: Quit,
    pub part: Part,
    #[serde(default, deserialize_with = "deserialize_aliases")]
    pub aliases: HashMap<String, String>,
}

impl Default for Commands {
    fn default() -> Self {
        Self {
            show_description: true,
            exec: Exec::default(),
            sysinfo: SysInfo::default(),
            quit: Quit::default(),
            part: Part::default(),
            aliases: HashMap::default(),
        }
    }
}

fn deserialize_aliases<'de, D>(
    deserializer: D,
) -> Result<HashMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    let aliases = HashMap::<String, String>::deserialize(deserializer)?;

    aliases.into_iter().try_fold(
        HashMap::new(),
        |mut normalized, (alias, command)| {
            let alias =
                alias.trim().trim_start_matches('/').to_ascii_lowercase();

            if alias.is_empty() {
                return Err(serde::de::Error::custom(
                    "alias names cannot be empty",
                ));
            }

            let command = command.trim().to_string();

            if command.is_empty() {
                return Err(serde::de::Error::custom(format!(
                    "alias '{alias}' cannot map to an empty command"
                )));
            }

            if !command.starts_with('/') {
                log::warn!(
                    "ignoring alias '{alias}' as it doesnt start with '/'"
                );

                return Ok(normalized);
            }

            if !crate::command::alias::has_trailing_optional_args(&command) {
                return Err(serde::de::Error::custom(format!(
                    "alias '{alias}' has a required argument after an optional one"
                )));
            }

            if normalized.contains_key(&alias) {
                return Err(serde::de::Error::custom(format!(
                    "duplicate alias name after normalization: '{alias}'"
                )));
            }

            normalized.insert(alias, command);

            Ok(normalized)
        },
    )
}

#[derive(Debug, Clone, Copy)]
pub enum Alpha {
    Dimmed(Dimmed),
    None,
}

impl Alpha {
    pub fn alpha(&self, active: bool) -> Option<Alpha> {
        active.then_some(*self)
    }
}

impl Default for Alpha {
    fn default() -> Self {
        Alpha::Dimmed(Dimmed::default())
    }
}

impl<'de> Deserialize<'de> for Alpha {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum AppearanceRepr {
            String(String),
            Struct(DimmedStruct),
        }

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct DimmedStruct {
            dimmed: Option<f32>,
        }

        let repr = AppearanceRepr::deserialize(deserializer)?;
        match repr {
            AppearanceRepr::String(s) => match s.as_str() {
                "dimmed" => Ok(Alpha::Dimmed(Dimmed {
                    enabled: true,
                    alpha: None,
                })),
                "solid" | "none" => Ok(Alpha::None),
                _ => Err(serde::de::Error::custom(format!(
                    "unknown appearance: {s}",
                ))),
            },
            AppearanceRepr::Struct(s) => Ok(Alpha::Dimmed(Dimmed {
                enabled: true,
                alpha: s.dimmed,
            })),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ServerMessages {
    pub condense: Condensation,
    pub join_topic: ServerMessage,
    pub join: ServerMessage,
    pub part: ServerMessage,
    pub quit: ServerMessage,
    pub change_host: ServerMessage,
    pub change_mode: ServerMessage,
    pub change_nick: ServerMessage,
    pub monitored_online: ServerMessage,
    pub monitored_offline: ServerMessage,
    pub standard_reply_fail: ServerMessage,
    pub standard_reply_warn: ServerMessage,
    pub standard_reply_note: ServerMessage,
    pub wallops: ServerMessage,
    pub kick: ServerMessage,
    pub change_topic: ServerMessage,
    pub request_topic: ServerMessage,
    pub away: ServerMessage,
    pub invite: ServerMessage,
    pub default: ServerMessageDefault,
}

impl Default for ServerMessages {
    fn default() -> Self {
        Self {
            condense: Condensation::default(),
            join_topic: ServerMessage {
                enabled: Some(ServerMessageEnabled::Drop),
                ..ServerMessage::default()
            },
            join: ServerMessage::default(),
            part: ServerMessage::default(),
            quit: ServerMessage::default(),
            change_host: ServerMessage {
                enabled: Some(ServerMessageEnabled::Disabled),
                ..ServerMessage::default()
            },
            change_mode: ServerMessage::default(),
            change_nick: ServerMessage::default(),
            monitored_online: ServerMessage::default(),
            monitored_offline: ServerMessage::default(),
            standard_reply_fail: ServerMessage::default(),
            standard_reply_warn: ServerMessage::default(),
            standard_reply_note: ServerMessage::default(),
            wallops: ServerMessage::default(),
            kick: ServerMessage::default(),
            change_topic: ServerMessage::default(),
            request_topic: ServerMessage::default(),
            away: ServerMessage::default(),
            invite: ServerMessage::default(),
            default: ServerMessageDefault::default(),
        }
    }
}

impl ServerMessages {
    pub fn get(&self, kind: source::server::Kind) -> &ServerMessage {
        match kind {
            source::server::Kind::JoinTopic => &self.join_topic,
            source::server::Kind::Join => &self.join,
            source::server::Kind::Part => &self.part,
            source::server::Kind::Quit => &self.quit,
            source::server::Kind::ChangeHost => &self.change_host,
            source::server::Kind::ChangeMode => &self.change_mode,
            source::server::Kind::ChangeNick => &self.change_nick,
            source::server::Kind::MonitoredOnline => &self.monitored_online,
            source::server::Kind::MonitoredOffline => &self.monitored_offline,
            source::server::Kind::StandardReply(
                source::server::StandardReply::Fail,
            ) => &self.standard_reply_fail,
            source::server::Kind::StandardReply(
                source::server::StandardReply::Warn,
            ) => &self.standard_reply_warn,
            source::server::Kind::StandardReply(
                source::server::StandardReply::Note,
            ) => &self.standard_reply_note,
            source::server::Kind::WAllOps => &self.wallops,
            source::server::Kind::Kick => &self.kick,
            source::server::Kind::ChangeTopic => &self.change_topic,
            source::server::Kind::RequestTopic => &self.request_topic,
            source::server::Kind::Away => &self.away,
            source::server::Kind::Invite => &self.invite,
        }
    }

    pub fn condense_dimmed(&self) -> Option<&Dimmed> {
        self.condense
            .dimmed
            .as_ref()
            .or(self.default.dimmed.as_ref())
            .or(Some(&DIMMED_DEFAULT))
    }

    pub fn dimmed(
        &self,
        kind: Option<source::server::Kind>,
        is_ours: bool,
    ) -> Option<&Dimmed> {
        kind.and_then(|kind| {
            let settings = self.get(kind);
            if is_ours {
                settings
                    .self_message
                    .as_ref()
                    .and_then(|self_message| self_message.dimmed.as_ref())
                    .or(settings.dimmed.as_ref())
            } else {
                settings.dimmed.as_ref()
            }
        })
        .or_else(|| {
            if is_ours {
                self.default
                    .self_message
                    .as_ref()
                    .and_then(|self_message| self_message.dimmed.as_ref())
                    .or(self.default.dimmed.as_ref())
            } else {
                self.default.dimmed.as_ref()
            }
        })
        .or_else(|| {
            if kind.is_none_or(|kind| self.dimmed_by_default(kind)) {
                Some(&DIMMED_DEFAULT)
            } else {
                None
            }
        })
    }

    pub fn dimmed_by_default(&self, kind: source::server::Kind) -> bool {
        match kind {
            source::server::Kind::Away => true,
            source::server::Kind::ChangeHost => true,
            source::server::Kind::ChangeMode => false,
            source::server::Kind::ChangeNick => true,
            source::server::Kind::ChangeTopic => false,
            source::server::Kind::Invite => false,
            source::server::Kind::Join => true,
            source::server::Kind::JoinTopic => true,
            source::server::Kind::Kick => false,
            source::server::Kind::MonitoredOnline => false,
            source::server::Kind::MonitoredOffline => false,
            source::server::Kind::Part => true,
            source::server::Kind::Quit => true,
            source::server::Kind::RequestTopic => false,
            source::server::Kind::StandardReply(
                source::server::StandardReply::Fail,
            ) => false,
            source::server::Kind::StandardReply(
                source::server::StandardReply::Note,
            ) => false,
            source::server::Kind::StandardReply(
                source::server::StandardReply::Warn,
            ) => false,
            source::server::Kind::WAllOps => false,
        }
    }

    pub fn triggers_unread(&self, kind: Option<source::server::Kind>) -> bool {
        if let Some(kind) = kind {
            if let Some(triggers_unread) = self
                .get(kind)
                .triggers_unread
                .or(self.default.triggers_unread)
            {
                triggers_unread
            } else {
                self.triggers_unread_by_default(kind)
            }
        } else {
            self.default.triggers_unread.unwrap_or_default()
        }
    }

    pub fn triggers_unread_by_default(
        &self,
        kind: source::server::Kind,
    ) -> bool {
        match kind {
            source::server::Kind::Away => false,
            source::server::Kind::ChangeHost => false,
            source::server::Kind::ChangeMode => false,
            source::server::Kind::ChangeNick => false,
            source::server::Kind::ChangeTopic => true,
            source::server::Kind::Invite => true,
            source::server::Kind::Join => false,
            source::server::Kind::JoinTopic => false,
            source::server::Kind::Kick => true,
            source::server::Kind::MonitoredOnline => true,
            source::server::Kind::MonitoredOffline => true,
            source::server::Kind::Part => false,
            source::server::Kind::Quit => false,
            source::server::Kind::RequestTopic => true,
            source::server::Kind::StandardReply(
                source::server::StandardReply::Fail,
            ) => true,
            source::server::Kind::StandardReply(
                source::server::StandardReply::Note,
            ) => true,
            source::server::Kind::StandardReply(
                source::server::StandardReply::Warn,
            ) => true,
            source::server::Kind::WAllOps => true,
        }
    }

    pub fn enabled(
        &self,
        kind: Option<source::server::Kind>,
        is_ours: bool,
    ) -> bool {
        if let Some(kind) = kind
            && let Some(enabled) = self.get(kind).is_enabled(is_ours)
        {
            enabled
        } else {
            self.default.is_enabled(is_ours)
        }
    }

    pub fn should_drop(
        &self,
        kind: Option<source::server::Kind>,
        is_ours: bool,
    ) -> bool {
        if let Some(kind) = kind
            && let Some(should_drop) = self.get(kind).should_drop(is_ours)
        {
            should_drop
        } else {
            false
        }
    }

    pub fn exclude(
        &self,
        kind: Option<source::server::Kind>,
        is_ours: bool,
    ) -> Option<&Inclusivities> {
        kind.and_then(|kind| self.get(kind).exclude(is_ours))
            .or_else(|| self.default.exclude(is_ours))
    }

    pub fn include(
        &self,
        kind: Option<source::server::Kind>,
        is_ours: bool,
    ) -> Option<&Inclusivities> {
        kind.and_then(|kind| self.get(kind).include(is_ours))
            .or_else(|| self.default.include(is_ours))
    }

    pub fn should_show_message(
        &self,
        source: Option<&source::Server>,
        target_ref: TargetRef,
        server: &Server,
        casemapping: isupport::CaseMap,
    ) -> bool {
        let kind = source.map(|source| source.kind);
        let is_ours = source.is_some_and(|source| source.is_ours);

        // Server Message is not enabled.
        if !self.enabled(kind, is_ours) {
            return false;
        }

        match target_ref {
            TargetRef::Channel(channel) => is_target_channel_included(
                self.include(kind, is_ours),
                self.exclude(kind, is_ours),
                source.and_then(|source| source.nick.as_ref()),
                channel,
                server,
                casemapping,
            ),
            TargetRef::Query(query) => is_target_query_included(
                self.include(kind, is_ours),
                self.exclude(kind, is_ours),
                query,
                server,
                casemapping,
            ),
        }
    }

    pub fn smart(
        &self,
        kind: Option<source::server::Kind>,
        is_ours: bool,
    ) -> Option<i64> {
        kind.and_then(|kind| self.get(kind).smart(is_ours))
            .or_else(|| self.default.smart(is_ours))
    }

    pub fn username_format(
        &self,
        kind: Option<source::server::Kind>,
        is_ours: bool,
    ) -> UsernameFormat {
        kind.and_then(|kind| self.get(kind).username_format(is_ours))
            .unwrap_or_else(|| self.default.username_format(is_ours))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Condensation {
    pub messages: HashSet<CondensationMessage>,
    pub format: CondensationFormat,
    pub format_self: Option<CondensationFormatSelf>,
    pub icon: CondensationIcon,
    pub timestamp: CondensationTimestamp,
    #[serde(deserialize_with = "deserialize_dimmed_maybe")]
    pub dimmed: Option<Dimmed>,
    pub max: Option<u16>,
}

impl Default for Condensation {
    fn default() -> Self {
        Self {
            messages: HashSet::from([
                CondensationMessage::ChangeHost,
                CondensationMessage::ChangeNick,
                CondensationMessage::Join,
                CondensationMessage::Part,
                CondensationMessage::Quit,
            ]),
            format: CondensationFormat::default(),
            format_self: None,
            icon: CondensationIcon::default(),
            timestamp: CondensationTimestamp::default(),
            dimmed: None,
            max: None,
        }
    }
}

impl Condensation {
    pub fn kind(&self, server: &source::Server) -> bool {
        match server.kind {
            source::server::Kind::Join => {
                self.messages.contains(&CondensationMessage::Join)
            }
            source::server::Kind::Part => {
                self.messages.contains(&CondensationMessage::Part)
            }
            source::server::Kind::Quit => {
                self.messages.contains(&CondensationMessage::Quit)
            }
            source::server::Kind::ChangeNick => {
                self.messages.contains(&CondensationMessage::ChangeNick)
            }
            source::server::Kind::ChangeHost => {
                self.messages.contains(&CondensationMessage::ChangeHost)
            }
            source::server::Kind::Kick => {
                self.messages.contains(&CondensationMessage::Kick)
            }
            source::server::Kind::JoinTopic
            | source::server::Kind::ChangeMode
            | source::server::Kind::MonitoredOnline
            | source::server::Kind::MonitoredOffline
            | source::server::Kind::StandardReply(_)
            | source::server::Kind::WAllOps
            | source::server::Kind::ChangeTopic
            | source::server::Kind::RequestTopic
            | source::server::Kind::Away
            | source::server::Kind::Invite => false,
        }
    }

    pub fn any(&self) -> bool {
        !self.messages.is_empty()
    }

    pub fn format(&self, is_ours: bool) -> CondensationFormat {
        if matches!(self.format, CondensationFormat::Summary) || !is_ours {
            self.format
        } else {
            match self.format_self {
                Some(CondensationFormatSelf::Brief) => {
                    CondensationFormat::Brief
                }
                Some(CondensationFormatSelf::Detailed) => {
                    CondensationFormat::Detailed
                }
                Some(CondensationFormatSelf::Full) => CondensationFormat::Full,
                None => self.format,
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum CondensationMessage {
    Join,
    Part,
    Quit,
    #[serde(alias = "change_nick")]
    ChangeNick,
    #[serde(alias = "change_host")]
    ChangeHost,
    Kick,
}

#[derive(Debug, Default, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CondensationFormat {
    #[default]
    Brief,
    Detailed,
    Full,
    Summary,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CondensationFormatSelf {
    Brief,
    Detailed,
    Full,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CondensationIcon {
    #[default]
    None,
    Chevron,
    Dot,
}

#[derive(Debug, Default, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CondensationTimestamp {
    #[default]
    Range,
    Start,
    End,
    None,
}

impl CondensationTimestamp {
    pub fn primary<'a>(
        self,
        start: &'a Timestamp,
        end: &'a Timestamp,
    ) -> Option<&'a Timestamp> {
        match self {
            CondensationTimestamp::Range | CondensationTimestamp::Start => {
                Some(start)
            }
            CondensationTimestamp::End => Some(end),
            CondensationTimestamp::None => None,
        }
    }

    pub fn show_range(self) -> bool {
        matches!(self, CondensationTimestamp::Range)
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct ServerMessage {
    pub enabled: Option<ServerMessageEnabled>,
    pub smart: Option<i64>,
    pub username_format: Option<UsernameFormat>,
    pub exclude: Option<Inclusivities>,
    pub include: Option<Inclusivities>,
    #[serde(deserialize_with = "deserialize_dimmed_maybe")]
    pub dimmed: Option<Dimmed>,
    pub triggers_unread: Option<bool>,
    #[serde(alias = "self")]
    pub self_message: Option<ServerSelfMessage>,
}

impl ServerMessage {
    pub fn is_enabled(&self, is_ours: bool) -> Option<bool> {
        if is_ours {
            self.self_message
                .as_ref()
                .and_then(|self_message| {
                    self_message.enabled.map(|enabled| {
                        matches!(enabled, ServerMessageEnabled::Enabled)
                    })
                })
                .or_else(|| {
                    self.enabled.map(|enabled| {
                        matches!(enabled, ServerMessageEnabled::Enabled)
                    })
                })
        } else {
            self.enabled
                .map(|enabled| matches!(enabled, ServerMessageEnabled::Enabled))
        }
    }

    pub fn should_drop(&self, is_ours: bool) -> Option<bool> {
        if is_ours {
            self.self_message
                .as_ref()
                .and_then(|self_message| {
                    self_message.enabled.map(|enabled| {
                        matches!(enabled, ServerMessageEnabled::Drop)
                    })
                })
                .or_else(|| {
                    self.enabled.map(|enabled| {
                        matches!(enabled, ServerMessageEnabled::Drop)
                    })
                })
        } else {
            self.enabled
                .map(|enabled| matches!(enabled, ServerMessageEnabled::Drop))
        }
    }

    pub fn exclude(&self, is_ours: bool) -> Option<&Inclusivities> {
        if is_ours {
            self.self_message
                .as_ref()
                .and_then(|self_message| self_message.exclude.as_ref())
                .or(self.exclude.as_ref())
        } else {
            self.exclude.as_ref()
        }
    }

    pub fn include(&self, is_ours: bool) -> Option<&Inclusivities> {
        if is_ours {
            self.self_message
                .as_ref()
                .and_then(|self_message| self_message.include.as_ref())
                .or(self.include.as_ref())
        } else {
            self.include.as_ref()
        }
    }

    pub fn smart(&self, is_ours: bool) -> Option<i64> {
        if is_ours {
            self.self_message
                .as_ref()
                .and_then(|self_message| self_message.smart)
                .or(self.smart)
        } else {
            self.smart
        }
    }

    pub fn username_format(&self, is_ours: bool) -> Option<UsernameFormat> {
        if is_ours {
            self.self_message
                .as_ref()
                .and_then(|self_message| self_message.username_format)
                .or(self.username_format)
        } else {
            self.username_format
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ServerMessageEnabled {
    Enabled,
    Disabled,
    Drop,
}

impl<'de> Deserialize<'de> for ServerMessageEnabled {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum Enabled {
            Drop,
        }

        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Inner {
            Boolean(bool),
            Enum(Enabled),
        }

        match Inner::deserialize(deserializer)? {
            Inner::Boolean(b) => {
                if b {
                    Ok(ServerMessageEnabled::Enabled)
                } else {
                    Ok(ServerMessageEnabled::Disabled)
                }
            }
            Inner::Enum(_enabled) => Ok(ServerMessageEnabled::Drop),
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct ServerSelfMessage {
    pub enabled: Option<ServerMessageEnabled>,
    pub smart: Option<i64>,
    pub username_format: Option<UsernameFormat>,
    pub exclude: Option<Inclusivities>,
    pub include: Option<Inclusivities>,
    #[serde(deserialize_with = "deserialize_dimmed_maybe")]
    pub dimmed: Option<Dimmed>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ServerMessageDefault {
    pub enabled: bool,
    pub smart: Option<i64>,
    pub username_format: UsernameFormat,
    pub exclude: Option<Inclusivities>,
    pub include: Option<Inclusivities>,
    #[serde(deserialize_with = "deserialize_dimmed_maybe")]
    pub dimmed: Option<Dimmed>,
    pub triggers_unread: Option<bool>,
    #[serde(alias = "self")]
    pub self_message: Option<ServerSelfMessage>,
}

impl Default for ServerMessageDefault {
    fn default() -> Self {
        Self {
            enabled: true,
            smart: None,
            username_format: UsernameFormat::default(),
            exclude: None,
            include: None,
            dimmed: None,
            triggers_unread: None,
            self_message: None,
        }
    }
}

impl ServerMessageDefault {
    pub fn is_enabled(&self, is_ours: bool) -> bool {
        if is_ours {
            self.self_message
                .as_ref()
                .and_then(|self_message| {
                    self_message.enabled.map(|enabled| {
                        matches!(enabled, ServerMessageEnabled::Enabled)
                    })
                })
                .unwrap_or(self.enabled)
        } else {
            self.enabled
        }
    }

    pub fn exclude(&self, is_ours: bool) -> Option<&Inclusivities> {
        if is_ours {
            self.self_message
                .as_ref()
                .and_then(|self_message| self_message.exclude.as_ref())
                .or(self.exclude.as_ref())
        } else {
            self.exclude.as_ref()
        }
    }

    pub fn include(&self, is_ours: bool) -> Option<&Inclusivities> {
        if is_ours {
            self.self_message
                .as_ref()
                .and_then(|self_message| self_message.include.as_ref())
                .or(self.include.as_ref())
        } else {
            self.include.as_ref()
        }
    }

    pub fn smart(&self, is_ours: bool) -> Option<i64> {
        if is_ours {
            self.self_message
                .as_ref()
                .and_then(|self_message| self_message.smart)
                .or(self.smart)
        } else {
            self.smart
        }
    }

    pub fn username_format(&self, is_ours: bool) -> UsernameFormat {
        if is_ours {
            self.self_message
                .as_ref()
                .and_then(|self_message| self_message.username_format)
                .unwrap_or(self.username_format)
        } else {
            self.username_format
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct InternalMessages {
    pub success: InternalMessage,
    pub error: InternalMessage,
    pub default: InternalMessageDefault,
}

impl InternalMessages {
    pub fn get(&self, status: &source::Status) -> &InternalMessage {
        match status {
            source::Status::Success => &self.success,
            source::Status::Error => &self.error,
        }
    }

    pub fn enabled(&self, status: &source::Status) -> bool {
        if let Some(enabled) = self.get(status).enabled {
            enabled
        } else {
            self.default.enabled
        }
    }

    pub fn smart(&self, status: &source::Status) -> Option<i64> {
        self.get(status).smart.or(self.default.smart)
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct InternalMessage {
    pub enabled: Option<bool>,
    pub smart: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct InternalMessageDefault {
    pub enabled: bool,
    pub smart: Option<i64>,
}

impl Default for InternalMessageDefault {
    fn default() -> Self {
        Self {
            enabled: true,
            smart: None,
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LevelFilter {
    Off,
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Chathistory {
    pub infinite_scroll: bool,
}

impl Default for Chathistory {
    fn default() -> Self {
        Self {
            infinite_scroll: true,
        }
    }
}

#[derive(Debug, Copy, Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UsernameFormat {
    Short,
    #[default]
    Full,
    #[serde(skip)]
    Mask,
}

#[derive(Debug, Copy, Clone, Default)]
pub enum AccessLevelFormat {
    All,
    #[default]
    Highest,
    None,
}

impl<'de> Deserialize<'de> for AccessLevelFormat {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum Format {
            All,
            Highest,
            None,
        }

        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Inner {
            Boolean(bool),
            Enum(Format),
        }

        match Inner::deserialize(deserializer)? {
            Inner::Boolean(b) => {
                if b {
                    Ok(AccessLevelFormat::Highest)
                } else {
                    Ok(AccessLevelFormat::None)
                }
            }
            Inner::Enum(format) => match format {
                Format::All => Ok(AccessLevelFormat::All),
                Format::Highest => Ok(AccessLevelFormat::Highest),
                Format::None => Ok(AccessLevelFormat::None),
            },
        }
    }
}

impl Buffer {
    pub fn format_timestamp(&self, timestamp: &Timestamp) -> Option<String> {
        if self.timestamp.format.is_empty() {
            return None;
        }

        Some(
            self.timestamp.brackets.format(
                timestamp
                    .to_zoned_datetime(TimeZone::system())
                    .strftime(&self.timestamp.format),
            ),
        )
    }

    pub fn format_range_end_timestamp(
        &self,
        end_timestamp: &Timestamp,
    ) -> Option<(String, String)> {
        if self.timestamp.format.is_empty() {
            return None;
        }

        Some((
            "\u{2013} ".to_string(),
            self.timestamp
                .brackets
                .format(format!(
                    "{}",
                    end_timestamp
                        .to_zoned_datetime(TimeZone::system())
                        .strftime(&self.timestamp.format)
                ))
                .to_string(),
        ))
    }

    pub fn format_context_menu_timestamp(
        &self,
        timestamp: &Timestamp,
    ) -> String {
        if let Some(context_menu_format) =
            self.timestamp.context_menu_format.as_ref()
        {
            timestamp
                .to_zoned_datetime(TimeZone::system())
                .strftime(context_menu_format)
                .to_string()
        } else if let Ok(formatter) = DateTimeFormatter::try_new(
            self.timestamp.locale.clone().into(),
            YMD::short(),
        ) {
            formatter
                .format(
                    &ZonedDateTime::<Iso, TimeZoneInfo<AtTime>>::convert_from(
                        &timestamp.to_zoned_datetime(TimeZone::system()),
                    ),
                )
                .to_string()
        } else {
            timestamp
                .to_zoned_datetime(TimeZone::system())
                .strftime("%D")
                .to_string()
        }
    }

    pub fn format_copy_timestamp(&self, timestamp: &Timestamp) -> String {
        if let Some(copy_format) = &self.timestamp.copy_format {
            timestamp
                .to_zoned_datetime(TimeZone::system())
                .strftime(copy_format)
                .to_string()
        } else {
            Timestamp::strftime(timestamp, RFC3339_WITH_MILLIS).to_string()
        }
    }

    pub fn format_date_separator(
        &self,
        date: &Date,
        show_year: bool,
    ) -> String {
        if let Some(format) = self.date_separators.format.as_ref() {
            Date::strftime(date, format).to_string()
        } else {
            if show_year {
                if let Ok(formatter) = DateTimeFormatter::try_new(
                    self.timestamp.locale.clone().into(),
                    YMDE::long(),
                ) {
                    formatter
                        .format(&icu_calendar::Date::<Iso>::convert_from(*date))
                        .to_string()
                } else {
                    Date::strftime(date, "%A, %B %-d, %-Y").to_string()
                }
            } else {
                if let Ok(formatter) = DateTimeFormatter::try_new(
                    self.timestamp.locale.clone().into(),
                    MDE::long(),
                ) {
                    formatter
                        .format(&icu_calendar::Date::<Iso>::convert_from(*date))
                        .to_string()
                } else {
                    Date::strftime(date, "%A, %B %-d").to_string()
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Dimmed {
    enabled: bool,
    alpha: Option<f32>,
}

impl Default for Dimmed {
    fn default() -> Self {
        Self {
            enabled: true,
            alpha: None,
        }
    }
}

const DIMMED_DEFAULT: Dimmed = Dimmed {
    enabled: true,
    alpha: None,
};

impl Dimmed {
    pub fn new(alpha: Option<f32>) -> Self {
        Dimmed {
            enabled: true,
            alpha,
        }
    }

    pub fn disabled() -> Self {
        Dimmed {
            enabled: false,
            alpha: None,
        }
    }

    pub fn transform_color(&self, color: Color, background: Color) -> Color {
        if self.enabled {
            match self.alpha {
                None => muted_color(background, color),
                // Calculate alpha based on user defined alpha value.
                Some(a) => alpha_color(color, a),
            }
        } else {
            color
        }
    }
}

pub fn deserialize_dimmed_maybe<'de, D>(
    deserializer: D,
) -> Result<Option<Dimmed>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Data {
        Boolean(bool),
        Float(f32),
    }

    let dimmed_maybe: Option<Data> = Deserialize::deserialize(deserializer)?;

    Ok(dimmed_maybe.map(|dimmed| match dimmed {
        Data::Boolean(dim) => Dimmed {
            enabled: dim,
            alpha: None,
        },
        Data::Float(dim) => Dimmed {
            enabled: true,
            alpha: Some(dim),
        },
    }))
}
