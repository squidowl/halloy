use std::borrow::Cow;
use std::collections::BTreeMap;
use std::iter;
use std::sync::{Arc, LazyLock};

use const_format::concatcp;
use fancy_regex::{Match, Regex, RegexBuilder};
use hashbrown::{HashMap, HashSet};
use indexmap::IndexMap;
use irc::proto;
use irc::proto::Command;
use itertools::{Either, Itertools};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use url::Url;

pub use self::broadcast::{Broadcast, BroadcastWithContext};
pub use self::display::{MessageDisplay, ReplyPreview};
pub use self::formatting::{Color, Formatting};
pub use self::highlight::Highlight;
pub use self::source::Source;
pub use self::source::server::{Change, Kind, StandardReply};
pub use self::time::Time;
pub use self::with_context::MessageWithContext;
use crate::buffer::BuffersContext;
use crate::capabilities::LabeledResponseContext;
use crate::client::Destination;
use crate::config::buffer::{CondensationFormat, UsernameFormat};
use crate::config::{self, Highlights};
use crate::dashboard::BufferAction;
use crate::history::reroute::RerouteRules;
use crate::log::Level;
use crate::reaction::Reaction;
use crate::redaction::Redaction;
use crate::server::Server;
use crate::time::rfc2822_from_seconds;
use crate::user::{ChannelUsers, Nick};
use crate::{
    Config, User, buffer, command, ctcp, format, history, isupport, message,
    target,
};

// References:
// - https://datatracker.ietf.org/doc/html/rfc1738#section-5
// - https://www.ietf.org/rfc/rfc2396.txt
const URL_PATH_UNRESERVED: &str = r#"\p{Letter}\p{Number}\-._~"#;

const URL_PATH_RESERVED: &str = r#":?@!&'()*+,;=\[\]"#;

static URL_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    RegexBuilder::new(concatcp!(
        r#"(?i)("#,
        r#"(?:https?|ircs?|wss?|gophers?|gemini):\/\/"#,
        r#"[\p{Letter}\p{Number}\-@:%._+~#=\[\]]{1,256}"#,
        r#"(?:\.[\p{Letter}\p{Number}]{1,63})?"#,
        r#"\b(?:"#,
        r#"["#,
        URL_PATH_UNRESERVED,
        URL_PATH_RESERVED,
        r#"%\/#]"#,
        r#"*)|halloy:\/\/[^ ]*)"#
    ))
    .delegate_size_limit(15728640) // 1.5x default size_limit
    .build()
    .unwrap()
});

// Restrict characters per spec: https://modern.ircdocs.horse/#channels
static CHANNEL_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    RegexBuilder::new(r#"(?i)(?<!\w)#([^\s,\x07]+)(?!\w)"#)
        .build()
        .unwrap()
});

// Regex for nicks per spec: https://modern.ircdocs.horse/#clients
// The capturing group is split in `MUST NOT start with` and `MUST NOT contain`
const NICK_CHARS_START_RESTRICTED: &str = r#" ,*?!@$:#&~%*+"#;
const NICK_CHARS_CONTAIN_RESTRICTED: &str = r#" ,*?!@\."#;

const NICK_CHARS_HIGHLIGHT_RESTRICTED: &str = r#"\"()<>"#;

static USER_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    RegexBuilder::new(concatcp!(
        r#"(?i)(?<!\w)([^\s"#,
        NICK_CHARS_START_RESTRICTED,
        NICK_CHARS_HIGHLIGHT_RESTRICTED,
        r#"][^\s"#,
        NICK_CHARS_CONTAIN_RESTRICTED,
        NICK_CHARS_HIGHLIGHT_RESTRICTED,
        r#"]*)(?!\w)"#,
    ))
    .build()
    .unwrap()
});

static NICK_DELIMITER_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    RegexBuilder::new(concatcp!(
        r#"^[\s"#,
        NICK_CHARS_CONTAIN_RESTRICTED,
        NICK_CHARS_HIGHLIGHT_RESTRICTED,
        "]",
    ))
    .build()
    .unwrap()
});

// used for matching punctuation that are commonly used at the end of a word
static EXCLUDED_TRAILING_CHARS_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    RegexBuilder::new(r#"(?i)([\.,:;?!]*)$"#).build().unwrap()
});

// matching delimiters, used to match and strip trailing chars if no matching delimiter
const PAIRED_DELIMITERS: [(char, char); 4] =
    [('(', ')'), ('{', '}'), ('[', ']'), ('<', '>')];

const SYMMETRIC_DELIMITERS: [char; 2] = ['"', '\''];

// used for matching delimiter chars at the end of a word
static EXCLUDED_TRAILING_DELIMITER_CHARS_REGEX: LazyLock<Regex> =
    LazyLock::new(|| RegexBuilder::new(r#"(?i)(["')\]}>])$"#).build().unwrap());

pub mod broadcast;
pub mod display;
pub mod formatting;
pub mod highlight;
pub mod source;
pub mod time;
pub mod with_context;

pub fn reroute_private_message_target(
    target: &Target,
    reroute_rules: &RerouteRules,
    server: &Server,
    focused_buffer: Option<&buffer::Upstream>,
) -> Option<Target> {
    match target {
        Target::Query { query } => reroute_rules.target_for_direct_message(
            query,
            server,
            focused_buffer,
        ),
        _ => None,
    }
}

pub fn reroute_private_notice_target(
    target: &Target,
    reroute_rules: &RerouteRules,
    server: &Server,
    focused_buffer: Option<&buffer::Upstream>,
) -> Option<Target> {
    match target {
        Target::Query { query } => reroute_rules.target_for_direct_notice(
            query,
            server,
            focused_buffer,
        ),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct Encoded(pub(crate) proto::Message);

/// client tags an outgoing message carries from the input
#[derive(Debug, Clone, Copy, Default)]
pub struct ClientTags<'a> {
    pub reply_to: Option<&'a Id>,
    pub mentions: &'a [Nick],
}

impl Encoded {
    pub fn user(&self, casemapping: isupport::CaseMap) -> Option<User> {
        let source = self.source.as_ref()?;

        match source {
            proto::Source::User(user) => Some(User::from_proto_user(
                user.clone(),
                casemapping,
                self.from_bot(),
            )),
            _ => None,
        }
    }

    pub fn message_id(&self) -> Option<Id> {
        self.tags.get("msgid").map(|val| Id::from(&**val))
    }

    pub fn in_reply_to(&self) -> Option<Id> {
        self.tags
            .get("+reply")
            .or_else(|| self.tags.get("+draft/reply"))
            .map(|val| Id::from(&**val))
    }

    pub fn set_reply_to(&mut self, reply_id: Option<&Id>) {
        if let Some(id) = reply_id {
            self.tags.insert("+reply".to_string(), id.to_string());
            self.tags.insert("+draft/reply".to_string(), id.to_string());
        }
    }

    /// nicknames listed in the `+draft/mentions` client tag.
    ///
    /// returns `None` when tag is absent from message
    /// (i.e. the sender does not support mentions).
    pub fn mentions(
        &self,
        casemapping: isupport::CaseMap,
    ) -> Option<Vec<Nick>> {
        let value = self.tags.get("+draft/mentions")?;

        let mut mentions: Vec<Nick> = vec![];

        for mention in value.split(',') {
            // mentions beginning with `$` are reserved; receivers MUST ignore them
            if mention.starts_with('$') {
                continue;
            }

            // `@` and any following text are reserved; receivers MUST remove
            // them
            let nick =
                mention.split_once('@').map_or(mention, |(nick, _)| nick);

            if nick.is_empty() {
                continue;
            }

            let nick = Nick::from_str(nick, casemapping);

            if !mentions.contains(&nick) {
                mentions.push(nick);
            }
        }

        Some(mentions)
    }

    pub fn set_mentions(&mut self, mentions: &[Nick]) {
        self.tags.insert(
            "+draft/mentions".to_string(),
            mentions.iter().map(Nick::as_str).join(","),
        );
    }

    pub fn remove_mentions(&mut self) {
        self.tags.remove("+draft/mentions");
    }

    pub fn set_client_tags(&mut self, tags: ClientTags<'_>) {
        self.set_reply_to(tags.reply_to);

        // the client decides whether an empty tag goes out
        if !tags.mentions.is_empty() {
            self.set_mentions(tags.mentions);
        }
    }

    pub fn server_time(&self) -> Option<Timestamp> {
        self.tags
            .get("time")
            .and_then(|rfc3339| rfc3339.parse().ok())
    }

    pub fn time(&self) -> Time {
        Time::maybe_server(self.server_time())
    }

    pub fn from_bot(&self) -> bool {
        self.tags.contains_key("bot")
    }

    pub fn relayed_by(&self, casemapping: isupport::CaseMap) -> Option<Nick> {
        self.tags
            .get("draft/relaymsg")
            .filter(|nick| !nick.is_empty())
            .map(|nick| Nick::from_str(nick, casemapping))
    }

    pub fn is_join_topic(&self) -> bool {
        self.tags.contains_key(":join_topic")
    }

    pub fn channel_context(
        &self,
        chantypes: &[char],
        statusmsg: &[char],
        casemapping: isupport::CaseMap,
    ) -> Option<target::Channel> {
        self.tags
            .get("+channel-context")
            .or_else(|| self.tags.get("+draft/channel-context"))
            .and_then(|channel| {
                target::Channel::parse(
                    channel,
                    chantypes,
                    statusmsg,
                    casemapping,
                )
                .ok()
            })
    }

    pub fn references(&self) -> MessageReferences {
        MessageReferences {
            timestamp: self.server_time(),
            id: self.message_id(),
        }
    }
}

impl std::ops::Deref for Encoded {
    type Target = proto::Message;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Encoded {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl From<proto::Message> for Encoded {
    fn from(proto: proto::Message) -> Self {
        Self(proto)
    }
}

impl From<Encoded> for proto::Message {
    fn from(encoded: Encoded) -> Self {
        encoded.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Target {
    Server,
    Channel {
        channel: target::Channel,
    },
    Query {
        query: target::Query,
    },
    Logs,
    Highlights {
        server: Server,
        channel: target::Channel,
        history_id: history::Id,
    },
    ChannelMonitor {
        server: Server,
        channel: target::Channel,
        history_id: history::Id,
    },
}

impl From<Option<target::Target>> for Target {
    fn from(target: Option<target::Target>) -> Self {
        match target {
            None => Target::Server,
            Some(target::Target::Channel(channel)) => {
                Target::Channel { channel }
            }
            Some(target::Target::Query(query)) => Target::Query { query },
        }
    }
}

impl Target {
    pub fn prefixes(&self) -> Option<&[char]> {
        match self {
            Target::Channel { channel } => {
                if channel.prefixes().is_empty() {
                    None
                } else {
                    Some(channel.prefixes())
                }
            }
            Target::Server
            | Target::Query { .. }
            | Target::Logs
            | Target::Highlights { .. }
            | Target::ChannelMonitor { .. } => None,
        }
    }

    pub fn raw(&self) -> Option<&str> {
        match self {
            Target::Channel { channel } => Some(channel.as_str()),
            Target::Query { query } => Some(query.as_str()),
            Target::Server
            | Target::Logs
            | Target::Highlights { .. }
            | Target::ChannelMonitor { .. } => None,
        }
    }

    pub fn as_server(&self) -> Option<&Server> {
        match self {
            Target::Highlights { server, .. }
            | Target::ChannelMonitor { server, .. } => Some(server),
            Target::Server
            | Target::Channel { .. }
            | Target::Query { .. }
            | Target::Logs => None,
        }
    }

    pub fn as_channel(&self) -> Option<&target::Channel> {
        match self {
            Target::Channel { channel } => Some(channel),
            Target::Server
            | Target::Query { .. }
            | Target::Logs
            | Target::Highlights { .. }
            | Target::ChannelMonitor { .. } => None,
        }
    }

    pub fn as_targetref(&self) -> Option<target::TargetRef<'_>> {
        match self {
            Target::Channel { channel }
            | Target::Highlights { channel, .. }
            | Target::ChannelMonitor { channel, .. } => {
                Some(target::TargetRef::Channel(channel))
            }
            Target::Query { query } => Some(target::TargetRef::Query(query)),
            Target::Server | Target::Logs => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Direction {
    Sent {
        command: Option<command::Irc>,
        at: Option<Timestamp>,
    },
    Received {
        is_echo: bool,
    },
}

impl Direction {
    pub fn as_command(&self) -> Option<&command::Irc> {
        if let Direction::Sent { command, .. } = self {
            command.as_ref()
        } else {
            None
        }
    }

    pub fn as_command_mut(&mut self) -> Option<&mut command::Irc> {
        if let Direction::Sent { command, .. } = self {
            command.as_mut()
        } else {
            None
        }
    }
}

/// An IRC as stored in the message store (i.e. recorded to disk).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub history_id: history::Id,
    pub time: Time,
    pub direction: Direction,
    pub source: Source,
    pub target: Target,
    pub content: Content,
    pub id: Option<Id>,
    pub hidden_urls: HashSet<Url>,
    pub reactions: Vec<Reaction>,
    pub relayed_by: Option<Nick>,
    pub rerouted_from: Option<Target>,
    pub redaction: Option<Redaction>,
    pub reply_to: Option<Id>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<Nick>,
    #[serde(default)]
    pub mentions_us: bool,
}

impl Message {
    pub fn is_echo(&self) -> bool {
        matches!(self.direction, Direction::Received { is_echo } if is_echo)
    }

    pub fn is_ours(&self) -> bool {
        self.is_sent() || self.is_echo()
    }

    pub fn is_sent(&self) -> bool {
        matches!(self.direction, Direction::Sent { .. })
    }

    pub fn has_command(&self) -> bool {
        matches!(&self.direction, Direction::Sent { command, .. } if command.is_some())
    }

    pub fn as_command(&self) -> Option<&command::Irc> {
        self.direction.as_command()
    }

    pub fn as_command_mut(&mut self) -> Option<&mut command::Irc> {
        self.direction.as_command_mut()
    }

    pub fn is_redactable(&self) -> bool {
        self.redaction.is_none()
            && matches!(&self.source, Source::User(_) | Source::Action(_))
    }

    pub fn has_redaction(&self) -> bool {
        self.redaction.is_some()
    }

    pub fn is_relayed(&self) -> bool {
        self.relayed_by.is_some()
    }

    pub fn is_rerouted(&self) -> bool {
        self.rerouted_from.is_some()
    }

    pub fn server_time(&self) -> Option<Timestamp> {
        self.time.try_into_server_time()
    }

    pub fn can_condense(
        &self,
        condensation_config: &config::buffer::Condensation,
    ) -> bool {
        if let Source::Server(Some(source)) = &self.source {
            condensation_config.kind(source)
        } else {
            false
        }
    }

    pub fn can_reference(
        &self,
        message_reference_types: &[isupport::MessageReferenceType],
    ) -> bool {
        if self.is_sent()
            || self.is_echo()
            || matches!(self.source, Source::Internal(_))
        {
            return false;
        } else if let Source::Server(source) = &self.source
            && source.as_ref().is_none_or(|source| !source.can_reference())
        {
            return false;
        }

        (matches!(self.time.source, time::Source::Server)
            && message_reference_types
                .contains(&isupport::MessageReferenceType::Timestamp))
            || (self.id.is_some()
                && message_reference_types
                    .contains(&isupport::MessageReferenceType::MessageId))
    }

    pub fn references(&self) -> MessageReferences {
        MessageReferences {
            timestamp: self.server_time(),
            id: self.id.clone(),
        }
    }

    pub fn show_in_channel_monitor(&self) -> bool {
        matches!(&self.target, Target::Channel { .. })
            && matches!(&self.source, Source::User(_) | Source::Action(_))
    }

    /// Create a `MessageWithContext` from an IRC message received from a
    /// server.
    pub fn received<'a>(
        encoded: Encoded,
        our_nick: &Nick,
        config: &'a Config,
        reroute_rules: &RerouteRules,
        buffers_context: &dyn BuffersContext,
        resolve_attributes: impl Fn(&User, &target::Channel) -> Option<User>,
        channel_users: impl Fn(&target::Channel) -> Option<&'a ChannelUsers>,
        server: &Server,
        chantypes: &[char],
        statusmsg: &[char],
        casemapping: isupport::CaseMap,
        prefix: &[isupport::PrefixMap],
    ) -> Option<MessageWithContext> {
        let time = encoded.time();
        let is_echo = encoded
            .user(casemapping)
            .is_some_and(|user| user.nickname() == our_nick);
        let id = encoded.message_id();
        let reply_to = encoded.in_reply_to();
        let relayed_by = encoded.relayed_by(casemapping);
        let mentions = encoded.mentions(casemapping).unwrap_or_default();

        let (source, target, rerouted_from) = source_and_target(
            &encoded,
            our_nick,
            reroute_rules,
            buffers_context,
            &resolve_attributes,
            server,
            chantypes,
            statusmsg,
            casemapping,
        )?;

        let (content, highlight) = content(
            encoded,
            &target,
            our_nick,
            config,
            &resolve_attributes,
            &channel_users,
            server,
            chantypes,
            statusmsg,
            casemapping,
            prefix,
        )?;

        let mut message = Message {
            history_id: history::Id::default(),
            time,
            direction: Direction::Received { is_echo },
            source,
            target,
            content,
            id,
            reply_to,
            relayed_by,
            hidden_urls: HashSet::default(),
            reactions: vec![],
            rerouted_from,
            redaction: None,
            mentions,
            mentions_us: false,
        };

        let highlight = if message.is_echo() { None } else { highlight };
        // a highlight from the mentions tag alone leaves no highlight fragment
        // in the content. nick highlights take precedence over matches
        message.mentions_us =
            matches!(highlight, Some(highlight::Kind::Nick { .. }))
                && message.mentions.contains(our_nick);

        Some(message::MessageWithContext {
            inner: message,
            highlight,
            historical: false,
            labeled_response_context: None,
            notification_allowed: true,
        })
    }

    /// Create a sent message to be with the provided `Content`.  `command`, if
    /// provided, should be the `command::Irc` that corresponds to sending only
    /// the returned `Message`.  If the originating command also produces other
    /// `Message`s, then it needs to be reformulated.
    pub fn sent(
        source: Source,
        target: Target,
        content: Content,
        command: Option<command::Irc>,
        time: message::Time,
    ) -> Self {
        Message {
            history_id: history::Id::default(),
            time,
            direction: Direction::Sent {
                command,
                at: Some(Timestamp::now()),
            },
            target,
            source,
            content,
            id: None,
            reply_to: None,
            relayed_by: None,
            hidden_urls: HashSet::default(),
            reactions: vec![],
            rerouted_from: None,
            mentions: vec![],
            mentions_us: false,
            redaction: None,
        }
    }

    pub fn file_transfer_request_received(
        from: &User,
        query: &target::Query,
        filename: &str,
    ) -> MessageWithContext {
        let content = plain(format!(
            "{} wants to send you \"{filename}\"",
            from.nickname()
        ));

        MessageWithContext {
            inner: Message {
                history_id: history::Id::default(),
                time: Time::client(Timestamp::now()),
                direction: Direction::Received { is_echo: false },
                source: Source::Action(None),
                target: Target::Query {
                    query: query.clone(),
                },
                content,
                id: None,
                reply_to: None,
                relayed_by: None,
                hidden_urls: HashSet::default(),
                reactions: vec![],
                rerouted_from: None,
                mentions: vec![],
                mentions_us: false,
                redaction: None,
            },
            highlight: None,
            labeled_response_context: None,
            historical: false,
            notification_allowed: true,
        }
    }

    pub fn file_transfer_request_sent(
        to: &User,
        query: &target::Query,
        filename: &str,
    ) -> MessageWithContext {
        let content =
            plain(format!("Offering to send {} \"{filename}\"", to.nickname()));

        MessageWithContext {
            inner: Message {
                history_id: history::Id::default(),
                time: Time::client(Timestamp::now()),
                direction: Direction::Sent {
                    command: None,
                    at: Some(Timestamp::now()),
                },
                source: Source::Action(None),
                target: Target::Query {
                    query: query.clone(),
                },
                content,
                id: None,
                reply_to: None,
                relayed_by: None,
                hidden_urls: HashSet::default(),
                reactions: vec![],
                rerouted_from: None,
                mentions: vec![],
                mentions_us: false,
                redaction: None,
            },
            highlight: None,
            labeled_response_context: None,
            historical: false,
            notification_allowed: true,
        }
    }

    pub fn status(
        status: source::Status,
        target: Target,
        content: String,
        sent_time: Timestamp,
    ) -> MessageWithContext {
        let message = Message {
            history_id: history::Id::default(),
            time: Time::client(sent_time),
            direction: Direction::Received { is_echo: false },
            target,
            source: Source::Internal(source::Internal::Status(status)),
            content: plain(content),
            id: None,
            reply_to: None,
            relayed_by: None,
            hidden_urls: HashSet::default(),
            reactions: vec![],
            rerouted_from: None,
            mentions: vec![],
            mentions_us: false,
            redaction: None,
        };

        MessageWithContext {
            inner: message,
            highlight: None,
            labeled_response_context: None,
            historical: false,
            notification_allowed: true,
        }
    }

    pub fn with_target(self, destination: Destination) -> Self {
        Self {
            target: match destination {
                Destination::Server => Target::Server,
                Destination::Target(target::Target::Channel(channel)) => {
                    Target::Channel { channel }
                }
                Destination::Target(target::Target::Query(query)) => {
                    Target::Query { query }
                }
            },
            ..self
        }
    }

    pub fn with_labeled_response_context(
        self,
        labeled_response_context: Option<LabeledResponseContext>,
    ) -> Self {
        if let Some(labeled_response_context) = labeled_response_context {
            Self {
                time: labeled_response_context.time,
                id: Some(labeled_response_context.label_as_id),
                ..self
            }
        } else {
            self
        }
    }

    pub fn reroute_with_target(self, target: Target) -> Self {
        Self {
            rerouted_from: Some(self.target),
            target,
            ..self
        }
    }

    pub fn plain(&self) -> Option<&str> {
        match &self.content {
            Content::Plain(s) => Some(s),
            Content::Fragments(_) => None,
            Content::Log(_) => None,
        }
    }

    pub fn text(&self) -> Cow<'_, str> {
        self.content.text()
    }

    pub fn log(record: crate::log::Record) -> Self {
        let time = Time::client(record.timestamp);
        let target = Target::Logs;
        let source = Source::Internal(source::Internal::Logs(record.level));
        let content = Content::Log(record);

        Self {
            history_id: history::Id::default(),
            time,
            direction: Direction::Received { is_echo: false },
            target,
            source,
            content,
            id: None,
            reply_to: None,
            relayed_by: None,
            hidden_urls: HashSet::default(),
            reactions: vec![],
            rerouted_from: None,
            mentions: vec![],
            mentions_us: false,
            redaction: None,
        }
    }

    pub fn renormalize(&mut self, casemapping: isupport::CaseMap) {
        match &mut self.source {
            Source::User(user) | Source::Action(Some(user)) => {
                user.renormalize(casemapping);
            }
            Source::Server(Some(server)) => server.renormalize(casemapping),
            _ => (),
        }

        if let Some(relayed_by) = &mut self.relayed_by {
            relayed_by.renormalize(casemapping);
        }

        for nick in &mut self.mentions {
            nick.renormalize(casemapping);
        }

        if let Content::Fragments(fragments) = &mut self.content {
            fragments.iter_mut().for_each(|fragment| match fragment {
                Fragment::User(user, _) | Fragment::HighlightNick(user, _) => {
                    user.renormalize(casemapping);
                }
                _ => (),
            });
        }
    }

    pub fn user(&self) -> Option<&User> {
        match &self.source {
            Source::User(user) => Some(user),
            Source::Action(user) => user.as_ref(),
            Source::Server(_) | Source::Internal(_) => None,
        }
    }

    pub fn triggers_unread(
        &self,
        server_messages_config: &config::buffer::ServerMessages,
    ) -> bool {
        !self.is_ours()
            && match &self.source {
                Source::User(_) => true,
                Source::Action(_) => true,
                Source::Server(server) => server_messages_config
                    .triggers_unread(server.as_ref().map(|source| source.kind)),
                Source::Internal(source::Internal::Logs(level)) => {
                    match level {
                        Level::Warn | Level::Error => true,
                        Level::Info | Level::Debug | Level::Trace => false,
                    }
                }
                _ => false,
            }
    }

    pub fn triggers_highlight(&self) -> bool {
        if !self.is_ours() {
            if self.mentions_us {
                true
            } else if let Content::Fragments(fragments) = &self.content
                && fragments.iter().any(|fragment| {
                    matches!(
                        fragment,
                        Fragment::HighlightNick(_, _)
                            | Fragment::HighlightMatch(_)
                    )
                })
            {
                true
            } else {
                matches!(
                    self.source,
                    Source::Internal(source::Internal::Logs(Level::Error))
                )
            }
        } else {
            false
        }
    }

    pub fn selected_reactions(&self, our_nick: Option<&Nick>) -> Vec<String> {
        let Some(our_nick) = our_nick else {
            return vec![];
        };

        let mut selected = BTreeMap::new();

        for reaction in &self.reactions {
            if reaction.sender.as_str() == our_nick.as_str() {
                let count =
                    selected.entry(reaction.text.as_str()).or_insert(0i16);
                if reaction.unreact {
                    *count -= 1;
                } else {
                    *count += 1;
                }
            }
        }

        selected
            .into_iter()
            .filter(|(_, count)| *count >= 1)
            .map(|(text, _)| text.to_string())
            .collect()
    }
}

#[derive(Default)]
struct Summary {
    joins: usize,
    parts: usize,
    quits: usize,
    kicks: usize,
    nick_changes: usize,
    host_changes: usize,
    popped_in: usize,
    nipped_out: usize,
}

impl Summary {
    fn add(&mut self, fragments: &[Fragment]) {
        let mut events = fragments
            .iter()
            .filter_map(|fragment| {
                if let Fragment::Condensed { source, .. } = fragment {
                    Some(&source.kind)
                } else {
                    None
                }
            })
            .peekable();

        while let Some(kind) = events.next() {
            match kind {
                Kind::Join
                    if matches!(
                        events.peek(),
                        Some(Kind::Part | Kind::Quit)
                    ) =>
                {
                    self.popped_in += 1;
                    events.next();
                }
                Kind::Part | Kind::Quit
                    if matches!(events.peek(), Some(Kind::Join)) =>
                {
                    self.nipped_out += 1;
                    events.next();
                }
                Kind::Join => self.joins += 1,
                Kind::Part => self.parts += 1,
                Kind::Quit => self.quits += 1,
                Kind::Kick => self.kicks += 1,
                Kind::ChangeNick => self.nick_changes += 1,
                Kind::ChangeHost => self.host_changes += 1,
                _ => (),
            }
        }
    }

    fn into_fragments(self) -> Vec<Fragment> {
        let mut fragments = vec![];
        let mut push = |count,
                        singular_target: &str,
                        plural_target: &str,
                        singular_action,
                        plural_action,
                        kind| {
            if count > 0 {
                let mut text = if !fragments.is_empty() {
                    format!(", {count} ")
                } else {
                    format!("{count} ")
                };

                if count == 1 {
                    if !singular_target.is_empty() {
                        text.push_str(singular_target);
                        text.push(' ');
                    }
                } else if !plural_target.is_empty() {
                    text.push_str(plural_target);
                    text.push(' ');
                };

                fragments.push(Fragment::Text(text));

                fragments.push(Fragment::Condensed {
                    text: String::from(if count == 1 {
                        singular_action
                    } else {
                        plural_action
                    }),
                    source: source::Server::new(kind, None, None, false),
                });
            }
        };

        push(self.joins, "user", "users", "joined", "joined", Kind::Join);
        push(self.parts, "user", "users", "left", "left", Kind::Part);
        push(self.quits, "user", "users", "quit", "quit", Kind::Quit);
        push(
            self.kicks,
            "user",
            "users",
            "was kicked",
            "were kicked",
            Kind::Kick,
        );
        push(
            self.nick_changes,
            "",
            "",
            "nick changed",
            "nicks changed",
            Kind::ChangeNick,
        );
        push(
            self.host_changes,
            "user",
            "users",
            "changed host",
            "changed host",
            Kind::ChangeHost,
        );
        push(
            self.popped_in,
            "user",
            "users",
            "popped in",
            "popped in",
            Kind::Join,
        );
        push(
            self.nipped_out,
            "user",
            "users",
            "nipped out",
            "nipped out",
            Kind::Part,
        );

        fragments
    }
}

pub fn condense(
    messages: &[&MessageDisplay],
    condense: &config::buffer::Condensation,
) -> Option<Arc<MessageDisplay>> {
    if let (Some(first_message), Some(last_message)) =
        (messages.first(), messages.last())
    {
        let source = Source::Internal(source::Internal::Condensed(
            last_message.time().utc,
        ));

        let target = first_message.inner.target.clone();

        let nick_associations = find_nickname_associations(messages);

        let mut condensed_fragments: IndexMap<&Nick, Vec<Fragment>> =
            IndexMap::new();

        // Convert messages to condensed fragments while grouping them based on
        // nickname association
        messages.iter().for_each(|message| {
            if let Source::Server(Some(source)) = &message.inner.source
                && let Some(nick) = source.nick.as_ref()
                && let Some((nick, nick_fragment)) = match source.kind {
                    Kind::Join => Some((
                        nick,
                        Fragment::Condensed {
                            text: String::from("+\u{FEFF}"),
                            source: source.clone(),
                        },
                    )),
                    Kind::Part => Some((
                        nick,
                        Fragment::Condensed {
                            text: String::from("-\u{FEFF}"),
                            source: source.clone(),
                        },
                    )),
                    Kind::Quit => Some((
                        nick,
                        Fragment::Condensed {
                            text: String::from("-\u{FEFF}"),
                            source: source.clone(),
                        },
                    )),
                    Kind::Kick => {
                        let kicked = if let Some(Change::Nick(kicked)) =
                            source.change.as_ref()
                        {
                            Some(kicked)
                        } else {
                            find_other_nickname_in_message_content(
                                &message.inner.content,
                                nick,
                            )
                        };

                        kicked.map(|kicked| {
                            // Kicks are usually associated with the kicker (for
                            // ignore purposes), but for condensation purposes
                            // we want to associate them with the kicked
                            (
                                kicked,
                                Fragment::Condensed {
                                    text: String::from("!\u{FEFF}"),
                                    source: source::Server::new(
                                        Kind::Kick,
                                        Some(kicked.to_owned()),
                                        None,
                                        source.is_ours,
                                    ),
                                },
                            )
                        })
                    }
                    Kind::ChangeNick => {
                        if source.change.is_some() {
                            Some((
                                nick,
                                Fragment::Condensed {
                                    text: String::from("→\u{FEFF}"),
                                    source: source.clone(),
                                },
                            ))
                        } else {
                            find_other_nickname_in_message_content(
                                &message.inner.content,
                                nick,
                            )
                            .cloned()
                            .map(|new_nick| {
                                (
                                    nick,
                                    Fragment::Condensed {
                                        text: String::from("→\u{FEFF}"),
                                        source: source::Server::new(
                                            Kind::ChangeNick,
                                            Some(nick.to_owned()),
                                            Some(Change::Nick(new_nick)),
                                            source.is_ours,
                                        ),
                                    },
                                )
                            })
                        }
                    }
                    Kind::ChangeHost => {
                        if source.change.is_some() {
                            Some((
                                nick,
                                Fragment::Condensed {
                                    text: String::from("→\u{FEFF}"),
                                    source: source.clone(),
                                },
                            ))
                        } else {
                            // Don't try to find hostnames in message content,
                            // just hide the host change
                            None
                        }
                    }
                    _ => None,
                }
                && let Some(associated_nick) = nick_associations
                    .get(&nick)
                    .and_then(|association| match association {
                        NickAssociation::Association(_) => Some(nick),
                        NickAssociation::Associate(association_index) => {
                            nick_associations
                                .get_index(*association_index)
                                .map(|(nick, _)| *nick)
                        }
                    })
            {
                condensed_fragments
                    .entry(associated_nick)
                    .or_default()
                    .push(nick_fragment);
            }
        });

        let is_summary = matches!(condense.format, CondensationFormat::Summary);

        // Summary re-uses the detailed format.
        let summary_format = config::buffer::Condensation {
            format: CondensationFormat::Detailed,
            format_self: None,
            ..condense.clone()
        };

        let condense = if is_summary {
            &summary_format
        } else {
            condense
        };

        let condensed_groups = condensed_fragments
            .into_iter()
            .filter_map(|(_, nick_fragments)| {
                let is_ours = nick_fragments.iter().any(|fragment| {
                    if let Fragment::Condensed { source, .. } = fragment {
                        source.is_ours
                    } else {
                        false
                    }
                });

                filter_associated_fragments(nick_fragments, condense, is_ours)
                    .map(|nick_fragments| (nick_fragments, is_ours))
            })
            .map(|(nick_fragments, is_ours)| {
                condense_associated_fragments(nick_fragments, condense, is_ours)
            });

        let mut condensed_fragments = if is_summary {
            let mut summary = Summary::default();
            for fragments in condensed_groups {
                summary.add(&fragments);
            }
            summary.into_fragments()
        } else {
            let mut fragments: Vec<_> = condensed_groups.flatten().collect();
            fragments.pop(); // Remove trailing whitespace fragment
            fragments
        };

        if let Some(max) = condense.max.filter(|_| !is_summary) {
            let max = max as usize;
            let total_groups = condensed_fragments
                .iter()
                .filter(|f| matches!(f, Fragment::Text(_)))
                .count()
                + 1;

            if total_groups > max + 1 {
                let mut sep_count = 0;
                let truncate_pos = condensed_fragments.iter().position(|f| {
                    if matches!(f, Fragment::Text(_)) {
                        sep_count += 1;
                        sep_count == max
                    } else {
                        false
                    }
                });

                if let Some(pos) = truncate_pos {
                    condensed_fragments.truncate(pos);
                    let hidden = total_groups - max;
                    condensed_fragments
                        .push(Fragment::Text(format!("  (… {hidden} more)")));
                }
            }
        }

        let condensed_message = Message {
            history_id: *first_message.history_id(),
            time: *first_message.time(),
            direction: Direction::Received { is_echo: false },
            source,
            target,
            content: Content::Fragments(condensed_fragments),
            id: None,
            reply_to: None,
            relayed_by: None,
            hidden_urls: HashSet::default(),
            reactions: vec![],
            rerouted_from: None,
            mentions: vec![],
            mentions_us: false,
            redaction: None,
        };

        Some(Arc::new(MessageDisplay {
            inner: Arc::new(condensed_message),
            blocked: false,
            condensed: None,
            expanded: false,
            reply_preview: None,
        }))
    } else {
        None
    }
}

fn find_other_nickname_in_message_content<'a>(
    content: &'a Content,
    except: &Nick,
) -> Option<&'a Nick> {
    if let Content::Fragments(fragments) = content {
        fragments.iter().find_map(|fragment| {
            if let Fragment::User(user, _) = fragment {
                (user.nickname() != except).then_some(user.nickname())
            } else {
                None
            }
        })
    } else {
        None
    }
}

#[derive(Clone, Debug)]
enum NickAssociation<'a> {
    Association(HashSet<&'a Nick>),
    Associate(usize), // Index of an association (not an index of another associate)
}

// Finds associations between nicknames via nickname changes
fn find_nickname_associations<'a>(
    messages: &'a [&'a MessageDisplay],
) -> IndexMap<&'a Nick, NickAssociation<'a>> {
    let mut nick_associations: IndexMap<&Nick, NickAssociation> =
        IndexMap::new();

    messages.iter().for_each(|message| {
        if let Source::Server(Some(source)) = &message.inner.source
            && let Some(nick) = source.nick.as_ref()
        {
            match source.kind {
                Kind::Join | Kind::Part | Kind::Quit | Kind::ChangeHost => {
                    // If the nick does not have an entry then create an
                    // association for it
                    nick_associations.entry(nick).or_insert(
                        NickAssociation::Association(HashSet::new()),
                    );
                }
                Kind::Kick => {
                    let kicked = if let Some(Change::Nick(kicked)) =
                        source.change.as_ref()
                    {
                        Some(kicked)
                    } else {
                        find_other_nickname_in_message_content(
                            &message.inner.content,
                            nick,
                        )
                    };

                    if let Some(kicked) = kicked {
                        // If the nick does not have an entry then create an
                        // association for it
                        nick_associations.entry(kicked).or_insert(
                            NickAssociation::Association(HashSet::new()),
                        );
                    }
                }
                Kind::ChangeNick => {
                    let new_nick = if let Some(Change::Nick(new_nick)) =
                        source.change.as_ref()
                    {
                        Some(new_nick)
                    } else {
                        find_other_nickname_in_message_content(
                            &message.inner.content,
                            nick,
                        )
                    };

                    if let Some(new_nick) = new_nick {
                        associate_nicknames(
                            nick,
                            new_nick,
                            &mut nick_associations,
                        );
                    }
                }
                _ => (),
            }
        }
    });

    nick_associations
}

fn associate_nicknames<'a>(
    nick: &'a Nick,
    new_nick: &'a Nick,
    nick_associations: &mut IndexMap<&'a Nick, NickAssociation<'a>>,
) {
    match (
        nick_associations.get_index_of(&nick),
        nick_associations.get_index_of(&new_nick),
    ) {
        (None, None) => {
            let (nick_index, _) = nick_associations.insert_full(
                nick,
                NickAssociation::Association(HashSet::from([new_nick])),
            );
            nick_associations
                .insert(new_nick, NickAssociation::Associate(nick_index));
        }
        (Some(nick_index), None) => {
            // Existing entry is either an association or contains the index of
            // an association.
            if let Some(association_index) = nick_associations
                .get_index(nick_index)
                .map(|(_, nick_association)| match nick_association {
                    NickAssociation::Association(_) => nick_index,
                    NickAssociation::Associate(association_index) => {
                        *association_index
                    }
                })
                && let Some((_, NickAssociation::Association(associated_nicks))) =
                    nick_associations.get_index_mut(association_index)
            {
                associated_nicks.insert(new_nick);
                nick_associations.insert(
                    new_nick,
                    NickAssociation::Associate(association_index),
                );
            }
        }
        (None, Some(new_nick_index)) => {
            // Existing entry is either an association or contains the index of
            // an association.
            if let Some(association_index) = nick_associations
                .get_index(new_nick_index)
                .map(|(_, new_nick_association)| match new_nick_association {
                    NickAssociation::Association(_) => new_nick_index,
                    NickAssociation::Associate(association_index) => {
                        *association_index
                    }
                })
                && let Some((_, NickAssociation::Association(associated_nicks))) =
                    nick_associations.get_index_mut(association_index)
            {
                associated_nicks.insert(nick);
                nick_associations.insert(
                    nick,
                    NickAssociation::Associate(association_index),
                );
            }
        }
        (Some(nick_index), Some(new_nick_index)) => {
            // Existing entries are either an association or contain the index
            // of an association.  Which association absorbs the other is
            // immaterial to how nickname associations are used, so we will
            // arbitrarily absorb new_nick's associations into nick's.
            if let Some(nick_association_index) = nick_associations
                .get_index(nick_index)
                .map(|(_, nick_association)| match nick_association {
                    NickAssociation::Association(_) => nick_index,
                    NickAssociation::Associate(association_index) => {
                        *association_index
                    }
                })
                && let Some(new_nick_association_index) = nick_associations
                    .get_index(new_nick_index)
                    .map(|(_, new_nick_association)| match new_nick_association
                    {
                        NickAssociation::Association(_) => new_nick_index,
                        NickAssociation::Associate(association_index) => {
                            *association_index
                        }
                    })
                && let Some((_, new_nick_association)) =
                    nick_associations.get_index(new_nick_association_index)
                && let new_nick_association = new_nick_association.clone()
                && let Some((_, nick_association)) =
                    nick_associations.get_index_mut(nick_association_index)
            {
                if let NickAssociation::Association(nick_associated_nicks) =
                    nick_association
                    && let NickAssociation::Association(
                        ref new_nick_associated_nicks,
                    ) = new_nick_association
                {
                    // Move all associated nicks from the absorbed association
                    // into the absorbing association
                    for new_nick_associated_nick in
                        new_nick_associated_nicks.iter()
                    {
                        nick_associated_nicks.insert(*new_nick_associated_nick);
                    }

                    // Add the key nick for the absorbed association to the
                    // absorbing association
                    nick_associated_nicks.insert(new_nick);
                }

                //
                if let NickAssociation::Association(new_nick_associated_nicks) =
                    new_nick_association
                {
                    // Update the association index for all newly absorbed nicks
                    // to the index of the absorbing association
                    for new_nick_associated_nick in
                        new_nick_associated_nicks.into_iter()
                    {
                        nick_associations.insert(
                            new_nick_associated_nick,
                            NickAssociation::Associate(nick_association_index),
                        );
                    }

                    // Overwrite absorbed association with the association index
                    // of the absorbing association
                    nick_associations.insert(
                        new_nick,
                        NickAssociation::Associate(nick_association_index),
                    );
                }
            }
        }
    }
}

fn filter_associated_fragments(
    mut fragments: Vec<Fragment>,
    condense: &config::buffer::Condensation,
    is_ours: bool,
) -> Option<Vec<Fragment>> {
    if matches!(condense.format(is_ours), CondensationFormat::Brief) {
        // Remove the longest chain of condensed messages that results in no
        // state change

        let changeless_chain_len = longest_changeless_chain_len(&fragments);

        if changeless_chain_len == fragments.len() {
            None
        } else {
            fragments.drain(..changeless_chain_len);
            Some(fragments)
        }
    } else {
        Some(fragments)
    }
}

/// Finds the longest chain of condensable fragments and returns its length.
fn longest_changeless_chain_len<'a>(fragments: &'a [Fragment]) -> usize {
    // Nick -> (initial_state, current_state)
    let mut states: HashMap<&Nick, (bool, bool)> = HashMap::new();

    for fragment in fragments {
        if let Fragment::Condensed { source, .. } = fragment
            && let Some(nick) = source.nick.as_ref()
        {
            match source.kind {
                Kind::Join => {
                    states.entry(nick).or_insert((false, false));
                }
                Kind::Part | Kind::Quit | Kind::Kick => {
                    states.entry(nick).or_insert((true, true));
                }
                Kind::ChangeNick => {
                    if let Some(Change::Nick(new_nick)) = source.change.as_ref()
                    {
                        states.entry(nick).or_insert((true, true));
                        states.entry(new_nick).or_insert((false, false));
                    }
                }
                _ => (),
            }
        }
    }

    let mut mismatched = 0;
    let mut changeless_chain_len = 0;

    let mut set_state =
        |nick: &'a Nick, new_state: bool, mismatched: &mut usize| {
            if let Some((initial, current)) = states.get_mut(&nick)
                && *current != new_state
            {
                *current = new_state;

                if *current == *initial {
                    *mismatched -= 1;
                } else {
                    *mismatched += 1;
                }
            }
        };

    for (index, fragment) in fragments.iter().enumerate() {
        if let Fragment::Condensed { source, .. } = fragment
            && let Some(nick) = source.nick.as_ref()
        {
            match source.kind {
                Kind::Join => {
                    set_state(nick, true, &mut mismatched);
                }
                Kind::Part | Kind::Quit | Kind::Kick => {
                    set_state(nick, false, &mut mismatched);
                }
                Kind::ChangeNick => {
                    if let Some(Change::Nick(new_nick)) = source.change.as_ref()
                    {
                        set_state(nick, false, &mut mismatched);
                        set_state(new_nick, true, &mut mismatched);
                    }
                }
                _ => (),
            }
        }

        if mismatched == 0 {
            changeless_chain_len = index + 1;
        }
    }

    changeless_chain_len
}

fn condense_associated_fragments(
    fragments: Vec<Fragment>,
    condense: &config::buffer::Condensation,
    is_ours: bool,
) -> Vec<Fragment> {
    let fragments =
        if matches!(condense.format(is_ours), CondensationFormat::Brief) {
            // Condense nickname change chains
            fragments
                .into_iter()
                .chunk_by(|fragment| {
                    if let Fragment::Condensed { source, .. } = &fragment
                        && matches!(source.kind, Kind::ChangeNick)
                    {
                        true
                    } else {
                        false
                    }
                })
                .into_iter()
                .flat_map(|(is_change_nick, fragments)| {
                    if is_change_nick {
                        let mut fragments = fragments.into_iter();
                        let first_fragment = fragments.next();
                        let last_fragment = fragments.last();

                        first_fragment.and_then(|first_fragment| {
                            if let Some(last_fragment) = last_fragment {
                                if let Fragment::Condensed {
                                    text, source, ..
                                } = first_fragment
                                    && let Some(old_nick) = source.nick
                                    && let Fragment::Condensed {
                                        source, ..
                                    } = last_fragment
                                    && let Some(Change::Nick(new_nick)) =
                                        source.change
                                    && old_nick != new_nick
                                {
                                    Some(vec![Fragment::Condensed {
                                        text,
                                        source: source::Server::new(
                                            Kind::ChangeNick,
                                            Some(old_nick),
                                            Some(Change::Nick(new_nick)),
                                            source.is_ours,
                                        ),
                                    }])
                                } else {
                                    None
                                }
                            } else {
                                Some(vec![first_fragment])
                            }
                        })
                    } else {
                        Some(fragments.collect())
                    }
                })
                .flatten()
                .collect()
        } else {
            fragments
        };

    let fragments =
        if matches!(condense.format(is_ours), CondensationFormat::Brief) {
            // Condense hostname change chains
            fragments
                .into_iter()
                .chunk_by(|fragment| {
                    if let Fragment::Condensed { source, .. } = &fragment
                        && matches!(source.kind, Kind::ChangeHost)
                    {
                        true
                    } else {
                        false
                    }
                })
                .into_iter()
                .flat_map(|(is_change_host, fragments)| {
                    if is_change_host {
                        let mut fragments = fragments.into_iter();
                        let first_fragment = fragments.next();
                        let last_fragment = fragments.last();

                        first_fragment.and_then(|first_fragment| {
                            if let Some(last_fragment) = last_fragment {
                                if let Fragment::Condensed {
                                    text, source, ..
                                } = first_fragment
                                    && let Some(nick) = source.nick
                                    && let Some(Change::Host(old_hostname, _)) =
                                        source.change
                                    && let Fragment::Condensed {
                                        source, ..
                                    } = last_fragment
                                    && let Some(Change::Host(_, new_hostname)) =
                                        source.change
                                    && old_hostname != new_hostname
                                {
                                    Some(vec![Fragment::Condensed {
                                        text,
                                        source: source::Server::new(
                                            Kind::ChangeHost,
                                            Some(nick),
                                            Some(Change::Host(
                                                old_hostname,
                                                new_hostname,
                                            )),
                                            source.is_ours,
                                        ),
                                    }])
                                } else {
                                    None
                                }
                            } else {
                                Some(vec![first_fragment])
                            }
                        })
                    } else {
                        Some(fragments.collect())
                    }
                })
                .flatten()
                .collect()
        } else {
            fragments
        };

    let fragments = if matches!(
        condense.format(is_ours),
        CondensationFormat::Brief | CondensationFormat::Detailed
    ) {
        // Condense join/part/quit/kick chains
        fragments
            .into_iter()
            .chunk_by(|fragment| {
                if let Fragment::Condensed { source, .. } = &fragment
                    && matches!(
                        source.kind,
                        Kind::Join | Kind::Part | Kind::Quit | Kind::Kick
                    )
                {
                    true
                } else {
                    false
                }
            })
            .into_iter()
            .flat_map(|(is_join_part_quit, mut nick_fragments)| {
                if is_join_part_quit {
                    let first_nick_fragment = nick_fragments.next();
                    let last_nick_fragment = nick_fragments.last();

                    first_nick_fragment.and_then(|first_nick_fragment| {
                        if let Some(last_nick_fragment) = last_nick_fragment
                            && last_nick_fragment.as_str()
                                != first_nick_fragment.as_str()
                        {
                            matches!(
                                condense.format(is_ours),
                                CondensationFormat::Detailed
                            )
                            .then(|| {
                                vec![first_nick_fragment, last_nick_fragment]
                            })
                        } else {
                            Some(vec![first_nick_fragment])
                        }
                    })
                } else {
                    Some(nick_fragments.collect())
                }
            })
            .flatten()
            .collect()
    } else {
        fragments
    };

    fragments
        .into_iter()
        .chunk_by(|fragment| {
            if let Fragment::Condensed { source, .. } = &fragment
                && let Some(nick) = source.nick.as_ref()
            {
                Some((nick.clone(), source.change.clone()))
            } else {
                None
            }
        })
        .into_iter()
        .flat_map(|(chunk_key, nick_fragments)| {
            if let Some((nick, change)) = chunk_key {
                let user = User::from(nick);

                // When history is incomplete it is possible to have repeat
                // Change::Nick or Change::Host fragments.
                let nick_fragments: Vec<Fragment> = match change {
                    Some(Change::Nick(new_nick)) => if matches!(
                        condense.format(is_ours),
                        CondensationFormat::Brief
                            | CondensationFormat::Detailed
                    ) {
                        Either::Left(nick_fragments.take(1))
                    } else {
                        Either::Right(nick_fragments)
                    }
                    .flat_map(|nick_fragment| {
                        let nick = user.nickname().to_string() + "\u{FEFF}";

                        let new_user = User::from(new_nick.clone());

                        let new_nick = new_user.nickname().to_string();

                        vec![
                            Fragment::User(user.clone(), nick),
                            nick_fragment,
                            Fragment::User(new_user, new_nick),
                            Fragment::Text(String::from("  ")),
                        ]
                    })
                    .collect(),
                    Some(Change::Host(old_hostname, new_hostname)) => {
                        if matches!(
                            condense.format(is_ours),
                            CondensationFormat::Brief
                                | CondensationFormat::Detailed
                        ) {
                            Either::Left(nick_fragments.take(1))
                        } else {
                            Either::Right(nick_fragments)
                        }
                        .flat_map(|nick_fragment| {
                            let nick = user.nickname().to_string();

                            vec![
                                Fragment::User(user.clone(), nick),
                                Fragment::Condensed {
                                    text: String::from("@"),
                                    source: source::Server::new(
                                        Kind::ChangeHost,
                                        Some(user.nickname().to_owned()),
                                        None,
                                        is_ours,
                                    ),
                                },
                                Fragment::User(
                                    user.clone(),
                                    old_hostname.clone(),
                                ),
                                nick_fragment,
                                Fragment::User(
                                    user.clone(),
                                    new_hostname.clone(),
                                ),
                                Fragment::Text(String::from("  ")),
                            ]
                        })
                        .collect()
                    }
                    None => {
                        let nick = user.nickname().to_string();

                        nick_fragments
                            .chain(vec![
                                Fragment::User(user, nick),
                                Fragment::Text(String::from("  ")),
                            ])
                            .collect()
                    }
                };

                Some(nick_fragments)
            } else {
                None
            }
        })
        .flatten()
        .collect()
}

pub fn find_nicks(
    text: &str,
    nicks: &[Nick],
    casemapping: isupport::CaseMap,
) -> Vec<(std::ops::Range<usize>, Nick)> {
    nick_matches(text, casemapping, |nick| {
        nicks.iter().find(|candidate| **candidate == nick).cloned()
    })
}

pub fn find_urls(text: &str) -> Vec<std::ops::Range<usize>> {
    URL_REGEX
        .find_iter(text)
        .filter_map(Result::ok)
        .map(|url| url.range())
        .collect()
}

/// finds where `text` spelled exactly like `lookup`
pub fn find_known_nicks(
    text: &str,
    casemapping: isupport::CaseMap,
    case_insensitive: bool,
    mut lookup: impl FnMut(Nick) -> Option<Nick>,
) -> Vec<(std::ops::Range<usize>, Nick)> {
    nick_matches(text, casemapping, |typed| {
        lookup(typed.clone()).filter(|found| {
            case_insensitive || found.as_str() == typed.as_str()
        })
    })
}

fn nick_matches<T>(
    text: &str,
    casemapping: isupport::CaseMap,
    mut lookup: impl FnMut(Nick) -> Option<T>,
) -> Vec<(std::ops::Range<usize>, T)> {
    USER_REGEX
        .find_iter(text)
        .filter_map(Result::ok)
        .filter(|re_match| {
            // attempting to skip matching of abbreviations
            // skip if preceded by period: `.<match>`
            if re_match.start() > 0 && text[..re_match.start()].ends_with('.') {
                return false;
            }
            // skip if followed by period and a nickname character: `<match>.<nick char>`
            if let Some(after) = text[re_match.end()..].strip_prefix('.')
                && !after.is_empty()
                && !NICK_DELIMITER_REGEX.is_match(after).unwrap_or(true)
            {
                return false;
            }
            true
        })
        .filter_map(|re_match| {
            let (matching, _) = filter_trailing_punctuation(re_match, text);
            // extend filtering to strip possessives
            let matching = matching.strip_suffix("'s").unwrap_or(matching);

            let start = re_match.start();

            lookup(Nick::from_str(matching, casemapping))
                .map(|found| (start..start + matching.len(), found))
        })
        .collect()
}

pub fn plain(text: String) -> Content {
    Content::Plain(text)
}

pub fn parse_fragments_with_highlights(
    text: String,
    message_user: Option<&User>,
    users: UserLookup<'_>,
    target: &target::Target,
    our_nick: &Nick,
    highlights: &Highlights,
    server: &Server,
    casemapping: isupport::CaseMap,
) -> (Content, Option<highlight::Kind>) {
    let mut highlight_kind = None;
    let mut sounds = HashSet::new();
    let mentions = users.mentions();

    let target_included = highlights.nickname.is_target_included(
        message_user,
        target.as_targetref(),
        server,
        casemapping,
    );

    let is_our_nick = |user: &User, raw: &str| match mentions {
        // the sender declared which users are mentioned, so only highlight our
        // nick if it is listed
        Some(mentions) => {
            user.nickname() == our_nick && mentions.contains(our_nick)
        }
        // no mentions tag, fall back to searching the text for our nick
        None => {
            (highlights.nickname.case_insensitive
                && user.nickname() == our_nick)
                || raw == our_nick.as_str()
        }
    };

    let mut fragments =
        parse_fragments_with_users_inner(text, users, casemapping)
            .map(|fragment| match fragment {
                Fragment::User(user, raw)
                    if target_included && is_our_nick(&user, &raw) =>
                {
                    highlight_kind.get_or_insert_with(|| {
                        highlight::Kind::Nick { sounds: Vec::new() }
                    });
                    Fragment::HighlightNick(user, raw)
                }
                fragment => fragment,
            })
            .collect::<Vec<_>>();

    // the sender listed us as mentioned, even if our nick isn't in the text
    if target_included
        && mentions.is_some_and(|mentions| mentions.contains(our_nick))
    {
        highlight_kind.get_or_insert_with(|| highlight::Kind::Nick {
            sounds: Vec::new(),
        });
    }

    for m in highlights.matches.iter().filter(|m| {
        m.is_target_included(
            message_user,
            target.as_targetref(),
            server,
            casemapping,
        )
    }) {
        fragments = fragments
            .into_iter()
            .flat_map(|fragment| match fragment {
                Fragment::Text(text) => Either::Left(
                    parse_regex_fragments(
                        &m.regex,
                        text,
                        |text| {
                            sounds.extend(m.sound.iter().cloned());
                            highlight_kind.get_or_insert_with(|| {
                                highlight::Kind::Match {
                                    matching: m.notification_name().to_owned(),
                                    sounds: Vec::new(),
                                }
                            });

                            Some(Fragment::HighlightMatch(text.to_owned()))
                        },
                        |_| false,
                        true,
                        |_| None,
                    )
                    .into_iter(),
                ),
                fragment => Either::Right(iter::once(fragment)),
            })
            .collect();
    }

    if let Some(
        highlight::Kind::Nick { sounds: sound }
        | highlight::Kind::Match { sounds: sound, .. },
    ) = &mut highlight_kind
    {
        sound.extend(sounds);
    }

    (content_from_fragments(fragments), highlight_kind)
}

/// how nicknames in text resolve to users
#[derive(Clone, Copy)]
pub struct UserLookup<'a> {
    users: Users<'a>,
    mentions: Option<&'a [Nick]>,
    actor: Option<&'a User>,
}

#[derive(Clone, Copy)]
enum Users<'a> {
    User(&'a User),
    Query(&'a target::Query),
    Channel(Option<&'a ChannelUsers>),
}

impl Users<'_> {
    fn is_empty(self) -> bool {
        match self {
            Users::Channel(channel_users) => {
                channel_users.is_none_or(ChannelUsers::is_empty)
            }
            Users::User(_) | Users::Query(_) => false,
        }
    }

    fn get(self, nick: &Nick) -> Option<User> {
        match self {
            Users::Channel(channel_users) => {
                channel_users?.get_by_nick(nick).cloned()
            }
            Users::User(user) => {
                (user.nickname() == nick).then(|| user.clone())
            }
            Users::Query(query) => {
                let query = Nick::from(query);

                (query == *nick).then(|| User::from(query))
            }
        }
    }
}

impl<'a> UserLookup<'a> {
    fn from_users(users: Users<'a>) -> Self {
        Self {
            users,
            mentions: None,
            actor: None,
        }
    }

    pub fn channel(channel_users: Option<&'a ChannelUsers>) -> Self {
        Self::from_users(Users::Channel(channel_users))
    }

    pub fn query(query: &'a target::Query) -> Self {
        Self::from_users(Users::Query(query))
    }

    pub fn user(user: &'a User) -> Self {
        Self::from_users(Users::User(user))
    }

    pub fn restrict_to_mentions(self, mentions: Option<&'a [Nick]>) -> Self {
        Self { mentions, ..self }
    }

    pub fn with_actor(self, actor: &'a User) -> Self {
        Self {
            actor: Some(actor),
            ..self
        }
    }

    fn mentions(self) -> Option<&'a [Nick]> {
        self.mentions
    }

    fn has_users(self) -> bool {
        self.actor.is_some()
            || match self.mentions {
                Some(mentions) => !mentions.is_empty(),
                None => !self.users.is_empty(),
            }
    }

    pub fn get(self, nick: Nick) -> Option<User> {
        if let Some(actor) = self.actor
            && *actor.nickname() == nick
        {
            return Some(actor.clone());
        }

        match self.mentions {
            None => self.users.get(&nick),
            Some(mentions) => mentions.contains(&nick).then(|| {
                // the tag records who the sender meant, since user may have
                // since left
                self.users.get(&nick).unwrap_or_else(|| User::from(nick))
            }),
        }
    }
}

pub fn parse_fragments_with_user(
    text: String,
    user: &User,
    casemapping: isupport::CaseMap,
) -> Content {
    let fragments = parse_fragments_with_users_inner(
        text,
        UserLookup::user(user),
        casemapping,
    )
    .collect();

    content_from_fragments(fragments)
}

pub fn parse_fragments_with_users(
    text: String,
    users: UserLookup<'_>,
    casemapping: isupport::CaseMap,
) -> Content {
    let fragments =
        parse_fragments_with_users_inner(text, users, casemapping).collect();

    content_from_fragments(fragments)
}

pub fn parse_fragments(text: String) -> Content {
    let fragments = parse_fragments_inner(text).collect();

    content_from_fragments(fragments)
}

fn content_from_fragments(mut fragments: Vec<Fragment>) -> Content {
    if let [Fragment::Text(text)] = fragments.as_mut_slice() {
        return Content::Plain(std::mem::take(text));
    }

    Content::Fragments(fragments)
}

fn parse_fragments_with_users_inner(
    text: String,
    users: UserLookup<'_>,
    casemapping: isupport::CaseMap,
) -> impl Iterator<Item = Fragment> + use<'_> {
    let has_users = users.has_users();

    parse_fragments_inner(text).flat_map(move |fragment| match fragment {
        Fragment::Text(text) if has_users => {
            let matches =
                nick_matches(&text, casemapping, |nick| users.get(nick));

            let mut fragments = Vec::with_capacity(matches.len() * 2 + 1);
            let mut i = 0;

            for (range, user) in matches {
                merge_text_fragment(&mut fragments, &text[i..range.start]);
                fragments
                    .push(Fragment::User(user, text[range.clone()].to_owned()));
                i = range.end;
            }

            merge_text_fragment(&mut fragments, &text[i..]);

            Either::Left(fragments.into_iter())
        }
        fragment => Either::Right(iter::once(fragment)),
    })
}

fn parse_fragments_inner<'a>(
    text: String,
) -> impl Iterator<Item = Fragment> + use<'a> {
    let mut modifiers = HashSet::new();
    let mut fg = None;
    let mut bg = None;

    // To preserve the integrity of the code block, formatting is
    // ignored and links not detected within code blocks.  When code
    // styling is able to encompass multiple Spans we should reconsider
    // whether we want to permit formatting and/or link detection within
    // code blocks.
    formatting::parse_code_fragments(&text)
        .into_iter()
        .map(Fragment::from)
        .flat_map(|fragment| match fragment {
            Fragment::Text(text) => Either::Left(
                parse_regex_fragments(
                    &URL_REGEX,
                    text,
                    |url| {
                        Url::parse(url).ok().map(|canonical| {
                            Fragment::Url(canonical, url.to_string())
                        })
                    },
                    |_| false,
                    true,
                    |_| None,
                )
                .into_iter(),
            ),
            fragment => Either::Right(iter::once(fragment)),
        })
        .flat_map(|fragment| match fragment {
            Fragment::Text(text) => Either::Left(
                parse_regex_fragments(
                    &CHANNEL_REGEX,
                    text,
                    |channel| Some(Fragment::Channel(channel.to_owned())),
                    |_| false,
                    true,
                    |_| None,
                )
                .into_iter(),
            ),
            fragment => Either::Right(iter::once(fragment)),
        })
        .flat_map(move |fragment| match fragment {
            Fragment::Text(text) => match formatting::parse_fragments(
                &text,
                &mut modifiers,
                &mut fg,
                &mut bg,
            ) {
                Some(fragments) if fragments.is_empty() => {
                    Either::Right(Either::Left(iter::empty()))
                }
                Some(fragments)
                    if fragments.iter().any(|fragment| {
                        matches!(
                            fragment,
                            formatting::Fragment::Formatted(_, _)
                        )
                    }) =>
                {
                    Either::Left(fragments.into_iter().map(Fragment::from))
                }
                // If there are no Formatted fragments,
                // then fragments should contain a single Unformatted fragment
                Some(fragments) => {
                    // Even if the fragment is Unformatted there may have been formatting
                    // characters in the text input into formatting::parse. They are
                    // stripped from the text contained in the fragment.
                    let text = match fragments.into_iter().next() {
                        Some(formatting::Fragment::Unformatted(stripped)) => {
                            stripped
                        }
                        _ => text,
                    };
                    Either::Right(Either::Right(iter::once(Fragment::Text(
                        text,
                    ))))
                }
                None if text.is_empty() => {
                    Either::Right(Either::Left(iter::empty()))
                }
                None => Either::Right(Either::Right(iter::once(
                    Fragment::Text(text),
                ))),
            },
            fragment => Either::Right(Either::Right(iter::once(fragment))),
        })
}

fn parse_regex_fragments<'a>(
    regex: &Regex,
    text: impl Into<Cow<'a, str>>,
    mut fragment_match: impl FnMut(&str) -> Option<Fragment>,
    should_skip: impl Fn((&Match, &str)) -> bool,
    filter_delimiters: bool,
    filter_trailing_extended: impl Fn(&str) -> Option<(&str, Option<&str>)>,
) -> Vec<Fragment> {
    let text: Cow<'a, str> = text.into();

    let mut i = 0;
    let mut fragments = Vec::with_capacity(1);

    for re_match in regex.find_iter::<str>(&text).filter_map(Result::ok) {
        if should_skip((&re_match, &text)) {
            continue;
        }

        let (mut leading_delimiter, mut trailing_delimiter) = (None, None);
        let (mut matching, trailing_punctuation) =
            filter_trailing_punctuation(re_match, &text);
        if filter_delimiters {
            (matching, trailing_delimiter) = filter_trailing_delimiter(
                matching,
                re_match.start(),
                re_match.end(),
                &text,
            );
            (matching, leading_delimiter) = filter_leading_delimiter(matching);
        }
        let (matching, trailing_extended) =
            if let Some((matching, trailing_extended)) =
                filter_trailing_extended(matching)
            {
                (matching, trailing_extended)
            } else {
                (matching, None)
            };

        if let Some(fragment) = fragment_match(matching) {
            let mut leading_text = String::new();
            if i < re_match.start() {
                leading_text.push_str(&text[i..re_match.start()]);
            }
            if let Some(delimiter) = leading_delimiter {
                leading_text.push_str(delimiter);
            }
            if !leading_text.is_empty() {
                merge_text_fragment(&mut fragments, &leading_text);
            }

            fragments.push(fragment);

            if trailing_delimiter.is_some()
                || trailing_punctuation.is_some()
                || trailing_extended.is_some()
            {
                let mut trailing = String::new();
                if let Some(delimiter) = trailing_delimiter {
                    trailing.push_str(delimiter);
                }
                if let Some(punctuation) = trailing_punctuation {
                    trailing.push_str(punctuation);
                }
                if let Some(extended) = trailing_extended {
                    trailing.push_str(extended);
                }
                fragments.push(Fragment::Text(trailing));
            }

            i = re_match.end();
        }
    }

    if i == 0 {
        merge_text_fragment(&mut fragments, &text);
    } else {
        merge_text_fragment(&mut fragments, &text[i..]);
    }

    fragments
}

fn merge_text_fragment(fragments: &mut Vec<Fragment>, text: &str) {
    if text.is_empty() {
        return;
    }
    match fragments.last_mut() {
        Some(Fragment::Text(last)) => last.push_str(text),
        _ => fragments.push(Fragment::Text(text.to_owned())),
    }
}

fn filter_trailing_punctuation<'a>(
    re_match: Match<'a>,
    text: &str,
) -> (&'a str, Option<&'a str>) {
    let matching = re_match.as_str();
    let (matching, trailing) = if let Some(Ok(trailing)) =
        EXCLUDED_TRAILING_CHARS_REGEX.find_iter(matching).next()
    {
        let trimmed_end = trailing.start();
        let is_end_of_text = re_match.end() >= text.len()
            || text[re_match.end()..].starts_with(|c: char| c.is_whitespace());

        if trimmed_end > 0 && trimmed_end < matching.len() && is_end_of_text {
            (&matching[..trimmed_end], Some(&matching[trimmed_end..]))
        } else {
            (matching, None)
        }
    } else {
        (matching, None)
    };

    (matching, trailing)
}

fn filter_trailing_delimiter<'a>(
    matching: &'a str,
    start: usize,
    end: usize,
    text: &str,
) -> (&'a str, Option<&'a str>) {
    let Some(Ok(trailing)) = EXCLUDED_TRAILING_DELIMITER_CHARS_REGEX
        .find_iter(matching)
        .next()
    else {
        return (matching, None);
    };

    let preceding_match = &text[..start];

    let mut trim_at = None;
    for (i, ch) in trailing.as_str().char_indices() {
        let preceding_trail = &matching[..trailing.start() + i];

        let filter = if SYMMETRIC_DELIMITERS.contains(&ch) {
            let unmatched_before_match =
                preceding_match.matches(ch).count() % 2 == 1;
            let unmatched_before_trail =
                preceding_trail.matches(ch).count() % 2 == 0;
            unmatched_before_match && unmatched_before_trail
        } else if let Some((open, _)) =
            PAIRED_DELIMITERS.iter().find(|(_, close)| *close == ch)
        {
            let orphaned_before_match = preceding_match.matches(*open).count()
                > preceding_match.matches(ch).count();
            let immediately_preceding = preceding_match.ends_with(*open);
            let orphaned_in_match = preceding_trail.matches(*open).count()
                <= preceding_trail.matches(ch).count();
            (orphaned_before_match || immediately_preceding)
                && orphaned_in_match
        } else {
            continue;
        };

        if filter {
            trim_at = Some(trailing.start() + i);
            break;
        }
    }

    if let Some(trimmed_end) = trim_at {
        let is_end_of_text = end >= text.len()
            || text[end..].starts_with(|c: char| c.is_whitespace())
            || matches!(
                EXCLUDED_TRAILING_CHARS_REGEX.find_iter(&text[end..]).next(),
                Some(Ok(_))
            );
        if trimmed_end > 0 && trimmed_end < matching.len() && is_end_of_text {
            (&matching[..trimmed_end], Some(&matching[trimmed_end..]))
        } else {
            (matching, None)
        }
    } else {
        (matching, None)
    }
}

fn filter_leading_delimiter(matching: &str) -> (&str, Option<&str>) {
    let Some(first_char) = matching.chars().next() else {
        return (matching, None);
    };

    if SYMMETRIC_DELIMITERS.contains(&first_char) {
        return (&matching[1..], Some(&matching[..1]));
    }

    (matching, None)
}

#[derive(Debug, Clone, Eq, Serialize, Deserialize)]
pub enum Content {
    Plain(String),
    Fragments(Vec<Fragment>),
    Log(crate::log::Record),
}

impl Content {
    pub fn text(&self) -> Cow<'_, str> {
        match self {
            Content::Plain(s) => s.into(),
            Content::Fragments(fragments) => {
                fragments.iter().map(Fragment::as_str).join("").into()
            }
            Content::Log(record) => (&record.message).into(),
        }
    }

    pub fn preview_text(&self) -> String {
        static NEWLINES: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\n+").unwrap());
        NEWLINES.replace_all(&self.text(), " ").into_owned()
    }

    pub fn echo_cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.text().trim_end().cmp(other.text().trim_end())
    }
}

impl PartialEq for Content {
    fn eq(&self, other: &Self) -> bool {
        self.text() == other.text()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Fragment {
    Text(String),
    Channel(String),
    User(User, String),
    Url(url::Url, String),
    Formatted {
        text: String,
        formatting: Formatting,
    },
    HighlightNick(User, String),
    HighlightMatch(String),
    Condensed {
        text: String,
        source: source::Server,
    },
}

impl Fragment {
    pub fn url(&self) -> Option<&url::Url> {
        if let Self::Url(url, _) = self {
            Some(url)
        } else {
            None
        }
    }

    pub fn is_focus_target(&self) -> bool {
        matches!(
            self,
            Fragment::Url(..) | Fragment::Channel(_) | Fragment::User(..)
        )
    }

    pub fn as_str(&self) -> &str {
        match self {
            Fragment::Text(s) => s,
            Fragment::Channel(c) => c,
            Fragment::User(_, t) => t,
            Fragment::Url(_, s) => s,
            Fragment::Formatted { text, .. } => text,
            Fragment::HighlightNick(_, s) => s,
            Fragment::HighlightMatch(s) => s,
            Fragment::Condensed { text, .. } => text,
        }
    }
}

impl From<formatting::Fragment> for Fragment {
    fn from(value: formatting::Fragment) -> Self {
        match value {
            formatting::Fragment::Unformatted(text) => Self::Text(text),
            formatting::Fragment::Formatted(text, formatting) => {
                Self::Formatted { text, formatting }
            }
        }
    }
}

fn source_and_target(
    message: &Encoded,
    our_nick: &Nick,
    reroute_rules: &RerouteRules,
    buffers_context: &dyn BuffersContext,
    resolve_attributes: &dyn Fn(&User, &target::Channel) -> Option<User>,
    server: &Server,
    chantypes: &[char],
    statusmsg: &[char],
    casemapping: isupport::CaseMap,
) -> Option<(Source, Target, Option<Target>)> {
    use proto::command::Numeric::*;

    let user = message.user(casemapping);
    let is_ours = user
        .as_ref()
        .is_some_and(|user| user.nickname() == our_nick);

    match &message.command {
        // Channel
        Command::MODE(target, ..) => {
            if let Ok(channel) = target::Channel::parse(
                target,
                chantypes,
                statusmsg,
                casemapping,
            ) {
                Some((
                    Source::Server(Some(source::Server::new(
                        Kind::ChangeMode,
                        Some(user?.nickname().to_owned()),
                        None,
                        is_ours,
                    ))),
                    Target::Channel { channel },
                    None,
                ))
            } else {
                Some((Source::Server(None), Target::Server, None))
            }
        }
        Command::TOPIC(channel, _) => {
            let channel = target::Channel::parse(
                channel,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()?;

            Some((
                Source::Server(Some(source::Server::new(
                    Kind::ChangeTopic,
                    Some(user?.nickname().to_owned()),
                    None,
                    is_ours,
                ))),
                Target::Channel { channel },
                None,
            ))
        }
        Command::KICK(channel, victim, _) => {
            let channel = target::Channel::parse(
                channel,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()?;

            Some((
                Source::Server(Some(source::Server::new(
                    Kind::Kick,
                    Some(user?.nickname().to_owned()),
                    Some(Change::Nick(Nick::from_str(
                        victim.as_str(),
                        casemapping,
                    ))),
                    is_ours,
                ))),
                Target::Channel { channel },
                None,
            ))
        }
        Command::PART(channel, _) => {
            let channel = target::Channel::parse(
                channel,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()?;

            Some((
                Source::Server(Some(source::Server::new(
                    Kind::Part,
                    Some(user?.nickname().to_owned()),
                    None,
                    is_ours,
                ))),
                Target::Channel { channel },
                None,
            ))
        }
        Command::QUIT(_) => Some((
            Source::Server(Some(source::Server::new(
                source::server::Kind::Quit,
                Some(user?.nickname().to_owned()),
                None,
                is_ours,
            ))),
            Target::Server,
            None,
        )),
        Command::JOIN(channel, _) => {
            let channel = target::Channel::parse(
                channel,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()?;

            Some((
                Source::Server(Some(source::Server::new(
                    Kind::Join,
                    Some(user?.nickname().to_owned()),
                    None,
                    is_ours,
                ))),
                Target::Channel { channel },
                None,
            ))
        }
        Command::NICK(new_nick) => {
            let new_nick = Nick::from_str(new_nick, casemapping);

            Some((
                Source::Server(Some(source::Server::new(
                    source::server::Kind::ChangeNick,
                    Some(user?.nickname().to_owned()),
                    Some(source::server::Change::Nick(new_nick)),
                    is_ours,
                ))),
                Target::Server,
                None,
            ))
        }
        Command::Numeric(
            RPL_TOPIC | RPL_TOPICWHOTIME | RPL_NOTOPIC,
            params,
        ) => {
            let channel = target::Channel::parse(
                params.get(1)?,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()?;
            let kind = if message.is_join_topic() {
                Kind::JoinTopic
            } else {
                Kind::RequestTopic
            };

            Some((
                Source::Server(Some(source::Server::new(
                    kind, None, None, is_ours,
                ))),
                Target::Channel { channel },
                None,
            ))
        }
        Command::Numeric(RPL_CHANNELMODEIS, params) => {
            let channel = target::Channel::parse(
                params.get(1)?,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()?;
            Some((Source::Server(None), Target::Channel { channel }, None))
        }
        Command::Numeric(RPL_AWAY, params) => {
            let user = params.get(1)?;

            let query =
                target::Query::parse(user, chantypes, statusmsg, casemapping)
                    .ok()?;

            Some((
                Source::Server(Some(source::Server::new(
                    Kind::Away,
                    Some(Nick::from_string(user.clone(), casemapping)),
                    None,
                    is_ours,
                ))),
                Target::Query { query },
                None,
            ))
        }
        Command::Numeric(
            ERR_NOSUCHCHANNEL | ERR_TOOMANYCHANNELS | ERR_CHANNELISFULL
            | ERR_INVITEONLYCHAN | ERR_BANNEDFROMCHAN | ERR_BADCHANNELKEY
            | ERR_BADCHANMASK | ERR_NOCHANMODES,
            params,
        ) => {
            let channel = target::Channel::parse(
                params.get(1)?,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()?;

            Some((
                Source::Server(Some(source::Server::new(
                    Kind::StandardReply(StandardReply::Fail),
                    None,
                    None,
                    is_ours,
                ))),
                Target::Channel { channel },
                None,
            ))
        }
        Command::PRIVMSG(target, text) | Command::NOTICE(target, text) => {
            let is_notice = matches!(message.0.command, Command::NOTICE(_, _));
            let is_privmsg =
                matches!(message.0.command, Command::PRIVMSG(_, _));

            let is_action = is_action(text);

            let source_from_user = |user| {
                if is_action {
                    Source::Action(Some(user))
                } else {
                    Source::User(user)
                }
            };

            let resolve_attributes_with_bot =
                |user: &User, channel: &target::Channel| -> Option<User> {
                    resolve_attributes(user, channel)
                        .map(|user| user.with_bot(message.from_bot()))
                };

            if target == "*" {
                let source =
                    user.map_or(Source::Server(None), source_from_user);

                return Some((source, Target::Server, None));
            }

            // Mass message
            if target.starts_with('$') {
                if let Some(user) = user {
                    return Some((
                        source_from_user(user.clone()),
                        Target::Query {
                            query: target::Query::from(user),
                        },
                        None,
                    ));
                } else {
                    return Some((Source::Server(None), Target::Server, None));
                }
            }

            // CTCP Handling.
            let (source, target, rerouted_from) = if ctcp::is_query(text)
                && !is_action
            {
                let user = user.as_ref()?;
                let target = User::from(Nick::from_str(target, casemapping));

                // We want to show both requests, and responses in query with the client.
                let user = if user.nickname() == our_nick {
                    target
                } else {
                    user.clone()
                };

                (
                    Source::Server(None),
                    Target::Query {
                        query: target::Query::from(user),
                    },
                    None,
                )
            } else {
                match (
                    target::Target::parse(
                        target,
                        chantypes,
                        statusmsg,
                        casemapping,
                    ),
                    &user,
                ) {
                    (target::Target::Channel(channel), Some(user)) => {
                        let source = source_from_user(
                            resolve_attributes_with_bot(user, &channel)
                                .unwrap_or_else(|| user.clone()),
                        );
                        (source, Target::Channel { channel }, None)
                    }
                    (target::Target::Channel(channel), None) => (
                        Source::Server(None),
                        Target::Channel { channel },
                        None,
                    ),
                    (target::Target::Query(query), Some(user)) => {
                        let query = if user.nickname() == our_nick {
                            // Message from ourself, from another client.
                            query
                        } else {
                            // Message from conversation partner.
                            target::Query::from(user.clone())
                        };

                        let source = source_from_user(user.clone());

                        let target = Target::Query { query };

                        if is_privmsg
                            && let Some(rerouted_target) =
                                reroute_private_message_target(
                                    &target,
                                    reroute_rules,
                                    server,
                                    buffers_context.focused_upstream_buffer(),
                                )
                        {
                            (source, rerouted_target, Some(target))
                        } else if is_notice
                            && let Some(rerouted_target) =
                                reroute_private_notice_target(
                                    &target,
                                    reroute_rules,
                                    server,
                                    buffers_context.focused_upstream_buffer(),
                                )
                        {
                            (source, rerouted_target, Some(target))
                        } else {
                            (source, target, None)
                        }
                    }
                    (target::Target::Query(_), None) => {
                        (Source::Server(None), Target::Server, None)
                    }
                }
            };

            let channel_context =
                message.channel_context(chantypes, statusmsg, casemapping);

            Some(if let Some(channel_context) = channel_context {
                // Resolve attributes in the context channel
                let source =
                    user.as_ref().map_or(Source::Server(None), |user| {
                        source_from_user(
                            resolve_attributes_with_bot(user, &channel_context)
                                .unwrap_or_else(|| user.clone()),
                        )
                    });

                let channel_context = Target::Channel {
                    channel: channel_context,
                };

                if rerouted_from.is_some() {
                    (source, channel_context, rerouted_from)
                } else {
                    (source, channel_context, Some(target))
                }
            } else if rerouted_from.is_some()
                && let Target::Channel { channel } = target
            {
                // Resolve attributes in the target channel
                let source = match source {
                    Source::User(user) => Source::User(
                        resolve_attributes_with_bot(&user, &channel)
                            .unwrap_or(user),
                    ),
                    Source::Action(Some(user)) => Source::Action(Some(
                        resolve_attributes_with_bot(&user, &channel)
                            .unwrap_or(user),
                    )),
                    Source::Action(None)
                    | Source::Server(_)
                    | Source::Internal(_) => source,
                };

                (source, Target::Channel { channel }, rerouted_from)
            } else {
                (source, target, rerouted_from)
            })
        }
        Command::Numeric(RPL_MONONLINE, _) => Some((
            Source::Server(Some(source::Server::new(
                Kind::MonitoredOnline,
                None,
                None,
                is_ours,
            ))),
            Target::Server,
            None,
        )),
        Command::Numeric(RPL_MONOFFLINE, _) => Some((
            Source::Server(Some(source::Server::new(
                Kind::MonitoredOffline,
                None,
                None,
                is_ours,
            ))),
            Target::Server,
            None,
        )),
        Command::FAIL(_, _, _, _) => Some((
            Source::Server(Some(source::Server::new(
                Kind::StandardReply(StandardReply::Fail),
                None,
                None,
                is_ours,
            ))),
            Target::Server,
            None,
        )),
        Command::WARN(_, _, _, _) => Some((
            Source::Server(Some(source::Server::new(
                Kind::StandardReply(StandardReply::Warn),
                None,
                None,
                is_ours,
            ))),
            Target::Server,
            None,
        )),
        Command::NOTE(_, _, _, _) => Some((
            Source::Server(Some(source::Server::new(
                Kind::StandardReply(StandardReply::Note),
                None,
                None,
                is_ours,
            ))),
            Target::Server,
            None,
        )),
        Command::WALLOPS(_) => Some((
            Source::Server(Some(source::Server::new(
                Kind::WAllOps,
                None,
                None,
                is_ours,
            ))),
            Target::Server,
            None,
        )),
        Command::Numeric(ERR_CANNOTSENDTOCHAN, params) => {
            match target::Target::parse(
                params.get(1)?,
                chantypes,
                statusmsg,
                casemapping,
            ) {
                target::Target::Channel(channel) => Some((
                    Source::Server(Some(source::Server::new(
                        Kind::StandardReply(StandardReply::Fail),
                        None,
                        None,
                        false,
                    ))),
                    Target::Channel { channel },
                    None,
                )),
                target::Target::Query(query) => {
                    Some((Source::Server(None), Target::Query { query }, None))
                }
            }
        }
        Command::INVITE(invitee, channel) => {
            let invitee = User::from(Nick::from_str(invitee, casemapping));

            let source = Source::Server(Some(source::Server::new(
                Kind::Invite,
                Some(invitee.nickname().to_owned()),
                None,
                is_ours,
            )));

            if invitee.nickname() == our_nick {
                if let Some(user) = user {
                    return Some((
                        source,
                        Target::Query {
                            query: target::Query::from(user),
                        },
                        None,
                    ));
                } else {
                    return Some((source, Target::Server, None));
                }
            }

            let channel = target::Channel::parse(
                channel,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()?;

            Some((source, Target::Channel { channel }, None))
        }
        Command::Numeric(RPL_TARGUMODEG | RPL_TARGNOTIFY, params) => {
            let target = match target::Target::parse(
                params.get(1)?,
                chantypes,
                statusmsg,
                casemapping,
            ) {
                target::Target::Channel(_) => Target::Server, // Should never be the case, fall back to server
                target::Target::Query(query) => Target::Query { query },
            };

            Some((Source::Server(None), target, None))
        }
        Command::Numeric(RPL_UMODEGMSG, params) => {
            let target = match target::Target::parse(
                params.get(2)?,
                chantypes,
                statusmsg,
                casemapping,
            ) {
                target::Target::Channel(_) => Target::Server, // Should never be the case, fall back to server
                target::Target::Query(query) => Target::Query { query },
            };

            Some((Source::Server(None), target, None))
        }
        Command::Numeric(numeric, _) if numeric.is_error() => Some((
            Source::Server(Some(source::Server::new(
                Kind::StandardReply(StandardReply::Fail),
                None,
                None,
                false,
            ))),
            Target::Server,
            None,
        )),
        // Server
        Command::PASS(_)
        | Command::CHGHOST(_, _)
        | Command::USER(_, _)
        | Command::OPER(_, _)
        | Command::SQUIT(_, _)
        | Command::NAMES(_)
        | Command::LIST(_, _)
        | Command::MOTD(_)
        | Command::LUSERS
        | Command::VERSION(_)
        | Command::STATS(_, _)
        | Command::LINKS
        | Command::TIME(_)
        | Command::CONNECT(_, _, _)
        | Command::ADMIN(_)
        | Command::INFO
        | Command::WHO(_, _, _)
        | Command::WHOIS(_, _)
        | Command::WHOWAS(_, _)
        | Command::KILL(_, _)
        | Command::PING(_)
        | Command::PONG(_, _)
        | Command::ERROR(_)
        | Command::AWAY(_)
        | Command::REHASH
        | Command::RESTART
        | Command::USERHOST(_)
        | Command::CAP(_, _, _, _)
        | Command::AUTHENTICATE(_)
        | Command::ACCOUNT(_)
        | Command::BATCH(_, _)
        | Command::CHATHISTORY(_, _)
        | Command::CNOTICE(_, _, _)
        | Command::CPRIVMSG(_, _, _)
        | Command::KNOCK(_, _)
        | Command::MARKREAD(_, _)
        | Command::MONITOR(_, _)
        | Command::SETNAME(_)
        | Command::TAGMSG(_)
        | Command::USERIP(_)
        | Command::HELP(_)
        | Command::Numeric(_, _)
        | Command::Unknown(_, _)
        | Command::BOUNCER(_, _)
        | Command::REDACT(_, _, _)
        | Command::METADATA(_, _)
        | Command::Raw(_) => Some((Source::Server(None), Target::Server, None)),
    }
}

pub type Id = Arc<str>;

fn content<'a>(
    message: Encoded,
    message_target: &Target,
    our_nick: &Nick,
    config: &Config,
    resolve_attributes: &dyn Fn(&User, &target::Channel) -> Option<User>,
    channel_users: impl Fn(&target::Channel) -> Option<&'a ChannelUsers>,
    server: &Server,
    chantypes: &[char],
    statusmsg: &[char],
    casemapping: isupport::CaseMap,
    prefix: &[isupport::PrefixMap],
) -> Option<(Content, Option<highlight::Kind>)> {
    use irc::proto::command::Numeric::*;

    match &message.command {
        Command::TOPIC(target, topic) => {
            let raw_user = message.user(casemapping)?;
            let user = target::Channel::parse(
                target,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()
            .and_then(|channel| resolve_attributes(&raw_user, &channel))
            .unwrap_or(raw_user);

            let topic = topic.as_ref()?;

            if topic.is_empty() {
                Some((
                    parse_fragments_with_user(
                        format!("{} cleared the topic", user.nickname()),
                        &user,
                        casemapping,
                    ),
                    None,
                ))
            } else {
                Some((
                    parse_fragments_with_user(
                        format!(
                            "{} changed the topic to {topic}",
                            user.nickname()
                        ),
                        &user,
                        casemapping,
                    ),
                    None,
                ))
            }
        }
        Command::PART(target, text) => {
            let raw_user = message.user(casemapping)?;
            let user = target::Channel::parse(
                target,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()
            .and_then(|channel| resolve_attributes(&raw_user, &channel))
            .unwrap_or(raw_user);

            let text =
                text.as_ref().map_or_default(|text| format!(" ({text})"));

            Some((
                parse_fragments_with_user(
                    format!(
                        "{} {} has left the channel{text}",
                        config.display.direction_arrows.left,
                        user.formatted(
                            config.buffer.server_messages.username_format(
                                Some(Kind::Part),
                                user.nickname() == our_nick
                            )
                        )
                    ),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::JOIN(target, _) => {
            let raw_user = message.user(casemapping)?;
            let user = target::Channel::parse(
                target,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()
            .and_then(|channel| resolve_attributes(&raw_user, &channel))
            .unwrap_or(raw_user);

            Some((
                parse_fragments_with_user(
                    format!(
                        "{} {} has joined the channel",
                        config.display.direction_arrows.right,
                        user.formatted(
                            config.buffer.server_messages.username_format(
                                Some(Kind::Join),
                                user.nickname() == our_nick
                            )
                        )
                    ),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::NICK(new_nick) => {
            let old_user = message.user(casemapping)?;
            let ourself = old_user.nickname() == our_nick;

            let new_nick = Nick::from_str(new_nick.as_str(), casemapping);

            Some((
                nickname_text(
                    old_user.nickname(),
                    &new_nick,
                    ourself,
                    casemapping,
                ),
                None,
            ))
        }
        Command::QUIT(comment) => {
            let user = message.user(casemapping)?;

            Some((
                quit_text(
                    &user,
                    comment,
                    user.nickname() == our_nick,
                    config,
                    casemapping,
                ),
                None,
            ))
        }
        Command::KICK(channel, victim, reason) => {
            let channel = target::Channel::parse(
                channel,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok();

            let raw_victim_user =
                User::from(Nick::from_str(victim.as_str(), casemapping));
            let victim = channel
                .as_ref()
                .and_then(|channel| {
                    resolve_attributes(&raw_victim_user, channel)
                })
                .unwrap_or(raw_victim_user);

            let ourself = victim.nickname() == our_nick;

            let raw_user = message.user(casemapping)?;
            let user = channel
                .as_ref()
                .and_then(|channel| resolve_attributes(&raw_user, channel))
                .unwrap_or(raw_user);

            Some((
                kick_text(
                    user,
                    victim,
                    ourself,
                    reason,
                    None,
                    &config.display.direction_arrows,
                    casemapping,
                ),
                None,
            ))
        }
        Command::MODE(target, modes, args) => {
            let raw_user = message.user(casemapping)?;

            let modes = modes
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ");

            let mut args = args
                .iter()
                .flatten()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ");

            if !args.is_empty() {
                args.insert(0, ' ');
            }

            if let Ok(channel) = target::Channel::parse(
                target,
                chantypes,
                statusmsg,
                casemapping,
            ) {
                let user =
                    resolve_attributes(&raw_user, &channel).unwrap_or(raw_user);

                let channel_users = target::Channel::parse(
                    target,
                    chantypes,
                    statusmsg,
                    casemapping,
                )
                .ok()
                .and_then(|channel| channel_users(&channel));

                Some((
                    parse_fragments_with_users(
                        format!("{} sets mode {modes}{args}", user.nickname()),
                        UserLookup::channel(channel_users),
                        casemapping,
                    ),
                    None,
                ))
            } else if raw_user.nickname() == our_nick {
                if casemapping.normalize(target) == our_nick.as_normalized_str()
                {
                    Some((
                        parse_fragments(format!("User mode set {modes}{args}")),
                        None,
                    ))
                } else {
                    Some((
                        parse_fragments(format!(
                            "Set {target} mode {modes}{args}"
                        )),
                        None,
                    ))
                }
            } else {
                let channel_users =
                    [raw_user.clone(), User::from(our_nick.to_owned())]
                        .into_iter()
                        .collect::<ChannelUsers>();

                Some((
                    parse_fragments_with_users(
                        format!(
                            "{} sets {target} mode {modes}{args}",
                            raw_user.nickname()
                        ),
                        UserLookup::channel(Some(&channel_users)),
                        casemapping,
                    ),
                    None,
                ))
            }
        }
        Command::PRIVMSG(target, text) | Command::NOTICE(target, text) => {
            let target = target::Target::parse(
                target,
                chantypes,
                statusmsg,
                casemapping,
            );

            let user = message.user(casemapping);

            let channel_users =
                message_target.as_channel().and_then(channel_users);

            let mentions = message.mentions(casemapping);

            // Check if a synthetic action message

            if let Some(user) = user.as_ref()
                && let Some(action) = parse_action(
                    user,
                    text,
                    channel_users,
                    &target,
                    our_nick,
                    mentions.as_deref(),
                    &config.highlights,
                    server,
                    casemapping,
                )
            {
                return Some(action);
            }

            if let Some(query) = ctcp::parse_query(text) {
                let arrow = if target.as_normalized_str()
                    == our_nick.as_normalized_str()
                {
                    "←"
                } else {
                    "→"
                };

                let command = query.command.as_ref();

                let text = if let Some(params) = query.params {
                    [arrow, command, params].join(" ")
                } else {
                    [arrow, command].join(" ")
                };

                return Some((parse_fragments(text), None));
            }

            if user
                .as_ref()
                .is_some_and(|user| user.nickname() == our_nick)
            {
                Some((
                    parse_fragments_with_users(
                        text.clone(),
                        UserLookup::channel(channel_users)
                            .restrict_to_mentions(mentions.as_deref()),
                        casemapping,
                    ),
                    None,
                ))
            } else {
                Some(parse_fragments_with_highlights(
                    text.clone(),
                    user.as_ref(),
                    UserLookup::channel(channel_users)
                        .restrict_to_mentions(mentions.as_deref()),
                    &target,
                    our_nick,
                    &config.highlights,
                    server,
                    casemapping,
                ))
            }
        }
        Command::Numeric(RPL_TOPIC, params) => {
            let topic = params.get(2)?;

            Some((parse_fragments(format!("Topic is {topic}")), None))
        }
        Command::Numeric(RPL_ENDOFWHOIS, _) => {
            // We skip the end message of a WHOIS.
            None
        }
        Command::Numeric(RPL_WHOISIDLE, params) => {
            let user = User::from(Nick::from_str(
                params.get(1)?.as_str(),
                casemapping,
            ));

            let idle = params.get(2)?.parse::<i64>().ok()?;
            let sign_on = params.get(3)?.parse::<i64>().ok()?;

            let sign_on_date_time =
                rfc2822_from_seconds(sign_on, TimeZone::system()).ok()?;

            let idle_duration = SignedDuration::from_secs(idle);

            Some((
                parse_fragments_with_user(
                    format!(
                        "{} signed on at {sign_on_date_time} and has been idle for {idle_duration:#}",
                        user.nickname()
                    ),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::Numeric(RPL_WHOISSERVER, params) => {
            let user = User::from(Nick::from_str(
                params.get(1)?.as_str(),
                casemapping,
            ));

            let server = params.get(2)?;
            let region = params.get(3)?;

            Some((
                parse_fragments_with_user(
                    format!(
                        "{} is connected on {server} ({region})",
                        user.nickname()
                    ),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::Numeric(RPL_WHOISUSER, params) => {
            let user = User::from(Nick::from_str(
                params.get(1)?.as_str(),
                casemapping,
            ));

            let userhost = format!("{}@{}", params.get(2)?, params.get(3)?);
            let real_name = params.get(5)?;

            Some((
                parse_fragments_with_user(
                    format!(
                        "{} has userhost {userhost} and real name '{real_name}'",
                        user.nickname()
                    ),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::Numeric(RPL_WHOISCHANNELS, params) => {
            let user = User::from(Nick::from_str(
                params.get(1)?.as_str(),
                casemapping,
            ));
            let channels = params.get(2)?;

            Some((
                parse_fragments_with_user(
                    format!("{} is in {channels}", user.nickname()),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::Numeric(RPL_WHOISACTUALLY, params) => {
            let user: User = User::from(Nick::from_str(
                params.get(1)?.as_str(),
                casemapping,
            ));
            let ip = params.get(2)?;
            let status_text = params.get(3)?;

            Some((
                parse_fragments_with_user(
                    format!("{} {status_text} {ip}", user.nickname()),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::Numeric(
            RPL_WHOISCERTFP | RPL_WHOISHOST | RPL_WHOISSECURE | RPL_WHOISBOT
            | RPL_WHOISMODES,
            params,
        ) => {
            let user: User = User::from(Nick::from_str(
                params.get(1)?.as_str(),
                casemapping,
            ));
            let status_text = params.get(2)?;

            Some((
                parse_fragments_with_user(
                    format!("{} {status_text}", user.nickname()),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::Numeric(RPL_WHOISACCOUNT, params) => {
            let user: User = User::from(Nick::from_str(
                params.get(1)?.as_str(),
                casemapping,
            ));
            let account = params.get(2)?;
            let status_text = params.get(3)?;

            Some((
                parse_fragments_with_user(
                    format!("{} {status_text} {account}", user.nickname()),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::Numeric(RPL_WHOISKEYVALUE, params) => {
            let user: User = User::from(Nick::from_str(
                params.get(1)?.as_str(),
                casemapping,
            ));
            let key = params.get(2)?;
            let visibility = params.get(3)?;
            let value = params.get(4)?;

            Some((
                parse_fragments_with_user(
                    format!(
                        "{} has {key} {value} (visibility: {visibility})",
                        user.nickname()
                    ),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::Numeric(RPL_TOPICWHOTIME, params) => {
            let user =
                User::parse(params.get(2)?.as_str(), casemapping, prefix)
                    .ok()?;

            let date_time =
                params.get(3)?.parse::<i64>().ok().and_then(|second| {
                    rfc2822_from_seconds(second, TimeZone::system()).ok()
                })?;

            Some((
                parse_fragments_with_user(
                    format!("Topic set by {} at {date_time}", user.nickname()),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::Numeric(RPL_NOTOPIC, _) => {
            Some((plain("No topic is set".to_string()), None))
        }
        Command::Numeric(RPL_CHANNELMODEIS, params) => {
            let mode = params
                .iter()
                .skip(2)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" ");

            Some((parse_fragments(format!("Channel mode is {mode}")), None))
        }
        Command::Numeric(RPL_UMODEIS, params) => {
            let mode = params
                .iter()
                .skip(1)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" ");

            Some((parse_fragments(format!("User mode is {mode}")), None))
        }
        Command::Numeric(RPL_AWAY, params) => {
            let user = User::from(Nick::from_str(
                params.get(1)?.as_str(),
                casemapping,
            ));
            let away_message =
                params.get(2).map_or_default(|away| format!(" ({away})"));

            Some((
                parse_fragments_with_user(
                    format!("{} is away{away_message}", user.nickname()),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::Numeric(numeric, params)
            if matches!(numeric, RPL_MONONLINE | RPL_MONOFFLINE) =>
        {
            let target_users = params
                .get(1)?
                .split(',')
                .map(|target| User::parse_or_force(target, casemapping, prefix))
                .collect::<ChannelUsers>();

            let target_usernames = target_users
                .iter()
                .map(|user| user.formatted(UsernameFormat::Full))
                .collect::<Vec<_>>();

            let targets = monitored_targets_text(target_usernames)?;

            Some((
                parse_fragments_with_users(
                    match numeric {
                        RPL_MONONLINE => format!("Monitored {targets} online"),
                        RPL_MONOFFLINE => {
                            format!("Monitored {targets} offline")
                        }
                        _ => {
                            log::debug!("Unexpected numeric {numeric:?}");
                            format!("Monitored {targets}")
                        }
                    },
                    UserLookup::channel(Some(&target_users)),
                    casemapping,
                ),
                None,
            ))
        }
        Command::Numeric(RPL_MONLIST, params) => {
            let user = User::from(Nick::from_str(params.get(1)?, casemapping));

            Some((
                parse_fragments_with_user(
                    format!("{} is being monitored", user.nickname()),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::CHATHISTORY(sub, args) => {
            if sub == "TARGETS" {
                let target = args.first()?;
                let timestamp = args.get(1)?;

                Some((
                    plain(format!("Chat history for {target} at {timestamp}")),
                    None,
                ))
            } else {
                None
            }
        }
        Command::FAIL(command, _, context, description) => {
            if let Some(context) = context {
                Some((
                    plain(format!(
                        "{command} ({}) failed: {description}",
                        context.join(", ")
                    )),
                    None,
                ))
            } else {
                Some((plain(format!("{command} failed: {description}")), None))
            }
        }
        Command::WARN(command, _, context, description) => {
            if let Some(context) = context {
                Some((
                    plain(format!(
                        "{command} ({}) warning: {description}",
                        context.join(", ")
                    )),
                    None,
                ))
            } else {
                Some((plain(format!("{command} warning: {description}")), None))
            }
        }
        Command::NOTE(command, _, context, description) => {
            if let Some(context) = context {
                Some((
                    plain(format!(
                        "{command} ({}) notice: {description}",
                        context.join(", ")
                    )),
                    None,
                ))
            } else {
                Some((plain(format!("{command} notice: {description}")), None))
            }
        }
        Command::WALLOPS(text) => {
            let user = message.user(casemapping)?;

            Some((
                parse_fragments_with_user(
                    format!(
                        "WALLOPS from {}: {}",
                        user.nickname(),
                        text.clone()
                    ),
                    &user,
                    casemapping,
                ),
                None,
            ))
        }
        Command::INVITE(user, channel) => {
            let channel = target::Channel::parse(
                channel,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()?;

            let raw_inviter = message.user(casemapping)?;
            let inviter = resolve_attributes(&raw_inviter, &channel)
                .unwrap_or(raw_inviter);
            let invitee =
                User::from(Nick::from_str(user.as_str(), casemapping));

            Some((
                invite_text(inviter, invitee, our_nick, channel, casemapping),
                None,
            ))
        }
        Command::Numeric(RPL_INVITING, params) => {
            let channel = target::Channel::parse(
                params.get(2)?,
                chantypes,
                statusmsg,
                casemapping,
            )
            .ok()?;

            let raw_inviter =
                User::from(Nick::from_str(params.first()?, casemapping));
            let inviter = resolve_attributes(&raw_inviter, &channel)
                .unwrap_or(raw_inviter);

            let invitee =
                User::from(Nick::from_str(params.get(1)?, casemapping));

            Some((
                invite_text(inviter, invitee, our_nick, channel, casemapping),
                None,
            ))
        }
        Command::Numeric(RPL_WELCOME, params) => Some((
            parse_fragments_with_user(
                params
                    .iter()
                    .map(String::as_str)
                    .skip(1)
                    .collect::<Vec<_>>()
                    .join(" "),
                &User::from(our_nick.to_owned()),
                casemapping,
            ),
            None,
        )),
        Command::Numeric(ERR_CANNOTSENDTOCHAN, params) => {
            match target::Target::parse(
                params.get(1)?,
                chantypes,
                statusmsg,
                casemapping,
            ) {
                target::Target::Channel(_) => {
                    Some((plain("Cannot send to channel".to_string()), None))
                }
                target::Target::Query(_) => {
                    Some((plain("Cannot send to user".to_string()), None))
                }
            }
        }
        Command::Numeric(_, responses) | Command::Unknown(_, responses) => {
            (!responses.is_empty()).then_some((
                parse_fragments(
                    responses
                        .iter()
                        .map(String::as_str)
                        .skip(1)
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
                None,
            ))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Limit {
    Top(usize),
    Bottom(usize),
    Around(usize, history::Id),
    Backlog(usize),
}

impl Limit {
    pub fn count(&self) -> usize {
        match self {
            Limit::Top(count)
            | Limit::Bottom(count)
            | Limit::Around(count, _)
            | Limit::Backlog(count) => *count,
        }
    }

    pub fn with_count(self, count: usize) -> Self {
        match self {
            Limit::Top(_) => Limit::Top(count),
            Limit::Bottom(_) => Limit::Bottom(count),
            Limit::Around(_, history_id) => Limit::Around(count, history_id),
            Limit::Backlog(_) => Limit::Backlog(count),
        }
    }
}

pub fn is_action(text: &str) -> bool {
    if let Some(query) = ctcp::parse_query(text) {
        matches!(query.command, ctcp::Command::Action)
    } else {
        false
    }
}

fn parse_action(
    user: &User,
    text: &str,
    channel_users: Option<&ChannelUsers>,
    target: &target::Target,
    our_nick: &Nick,
    mentions: Option<&[Nick]>,
    highlights: &Highlights,
    server: &Server,
    casemapping: isupport::CaseMap,
) -> Option<(Content, Option<highlight::Kind>)> {
    if !is_action(text) {
        return None;
    }

    let query = ctcp::parse_query(text)?;

    if user.nickname() == our_nick {
        Some((
            action_text(
                user,
                query.params,
                channel_users,
                mentions,
                casemapping,
            ),
            None,
        ))
    } else {
        Some(action_text_with_highlights(
            user,
            query.params,
            channel_users,
            target,
            our_nick,
            mentions,
            highlights,
            server,
            casemapping,
        ))
    }
}

pub fn action_text(
    user: &User,
    action: Option<&str>,
    channel_users: Option<&ChannelUsers>,
    mentions: Option<&[Nick]>,
    casemapping: isupport::CaseMap,
) -> Content {
    let text = if let Some(action) = action {
        format!("{} {action}", user.nickname())
    } else {
        user.nickname().to_string()
    };

    parse_fragments_with_users(
        text,
        UserLookup::channel(channel_users)
            .restrict_to_mentions(mentions)
            .with_actor(user),
        casemapping,
    )
}

pub fn action_text_with_highlights(
    user: &User,
    action: Option<&str>,
    channel_users: Option<&ChannelUsers>,
    target: &target::Target,
    our_nick: &Nick,
    mentions: Option<&[Nick]>,
    highlights: &Highlights,
    server: &Server,
    casemapping: isupport::CaseMap,
) -> (Content, Option<highlight::Kind>) {
    let text = if let Some(action) = action {
        format!("{} {action}", user.nickname())
    } else {
        user.nickname().to_string()
    };

    parse_fragments_with_highlights(
        text,
        Some(user),
        UserLookup::channel(channel_users)
            .restrict_to_mentions(mentions)
            .with_actor(user),
        target,
        our_nick,
        highlights,
        server,
        casemapping,
    )
}

fn invite_text(
    inviter: User,
    invitee: User,
    our_nick: &Nick,
    channel: target::Channel,
    casemapping: isupport::CaseMap,
) -> Content {
    parse_fragments_with_users(
        if invitee.nickname() == our_nick {
            format!("{} has invited you to {channel}", inviter.as_str())
        } else if inviter.nickname() == our_nick {
            format!("You have invited {} to {channel}", invitee.as_str())
        } else {
            format!(
                "{} has been invited to {channel} by {}",
                invitee.as_str(),
                inviter.as_str(),
            )
        },
        UserLookup::channel(Some(&[inviter, invitee].into_iter().collect())),
        casemapping,
    )
}

fn kick_text(
    kicker: User,
    victim: User,
    ourself: bool,
    reason: &Option<String>,
    channel: Option<target::Channel>,
    direction_arrows: &crate::config::display::DirectionArrows,
    casemapping: isupport::CaseMap,
) -> Content {
    let target = if ourself {
        "You have".to_string()
    } else {
        format!("{} has", victim.nickname())
    };

    let reason = reason
        .as_ref()
        .map_or_default(|reason| format!(" ({reason})"));

    parse_fragments_with_users(
        if let Some(channel) = channel {
            format!(
                "{target} been kicked from {channel} by {}{reason}",
                kicker.nickname()
            )
        } else {
            format!(
                "{} {target} been kicked by {}{reason}",
                direction_arrows.left,
                kicker.nickname()
            )
        },
        UserLookup::channel(Some(&[kicker, victim].into_iter().collect())),
        casemapping,
    )
}

pub fn nickname_text(
    old_nick: &Nick,
    new_nick: &Nick,
    ourself: bool,
    casemapping: isupport::CaseMap,
) -> Content {
    let old_user = User::from(old_nick.to_owned());
    let new_user = User::from(new_nick.to_owned());

    if ourself {
        parse_fragments_with_user(
            format!("You're now known as {new_nick}"),
            &new_user,
            casemapping,
        )
    } else {
        parse_fragments_with_users(
            format!("{old_nick} is now known as {new_nick}"),
            UserLookup::channel(Some(
                &[old_user.clone(), new_user].into_iter().collect(),
            )),
            casemapping,
        )
    }
}

fn monitored_targets_text(targets: Vec<String>) -> Option<String> {
    if targets.is_empty() {
        None
    } else if targets.len() == 1 {
        Some(format!("User {} is", targets.first()?))
    } else {
        Some(format!("Users {} are", format::join(&targets)))
    }
}

pub fn quit_text(
    user: &User,
    comment: &Option<String>,
    is_ours: bool,
    config: &Config,
    casemapping: isupport::CaseMap,
) -> Content {
    let comment = comment
        .as_ref()
        .map_or_default(|comment| format!(" ({comment})"));

    parse_fragments_with_user(
        format!(
            "{} {} has quit{comment}",
            config.display.direction_arrows.left,
            user.formatted(
                config
                    .buffer
                    .server_messages
                    .username_format(Some(source::server::Kind::Quit), is_ours)
            )
        ),
        user,
        casemapping,
    )
}

#[derive(Debug, Clone, Copy)]
pub enum MessageLink {
    Message(history::Id, message::Time),
    Highlight(history::Id),
}

#[derive(Debug, Clone)]
pub enum Link {
    Channel(Server, target::Channel, Option<BufferAction>, bool),
    Url(String),
    User(Server, User),
    GoToMessage(buffer::Upstream, MessageLink, Option<BufferAction>),
    ExpandMessage(message::Time, history::Id, Option<LinkContext>),
    ContractMessage(message::Time, history::Id, Option<LinkContext>),
}

#[derive(Debug, Clone)]
pub enum LinkContext {
    User(User),
    Url(String),
    Channel(Server, target::Channel),
}

impl Link {
    pub fn set_context(&mut self, other: &Link) {
        match self {
            Link::ExpandMessage(_, _, link_context)
            | Link::ContractMessage(_, _, link_context) => {
                *link_context = match other {
                    Link::Channel(server, channel, ..)
                    | Link::GoToMessage(
                        buffer::Upstream::Channel(server, channel),
                        _,
                        _,
                    ) => Some(LinkContext::Channel(
                        server.clone(),
                        channel.clone(),
                    )),
                    Link::GoToMessage(..) => None,
                    Link::Url(url) => Some(LinkContext::Url(url.clone())),
                    Link::User(_, user) => {
                        Some(LinkContext::User(user.clone()))
                    }
                    Link::ExpandMessage(..) | Link::ContractMessage(..) => None,
                };
            }
            Link::Channel(..)
            | Link::Url(..)
            | Link::User(..)
            | Link::GoToMessage(..) => (),
        }
    }
}

pub trait Temporal {
    fn time(&self) -> &Time;
}

impl Temporal for Message {
    fn time(&self) -> &Time {
        &self.time
    }
}

pub trait Searchable: Temporal {
    fn history_id(&self) -> &history::Id;

    fn id(&self) -> &Option<Id>;
}

impl Searchable for Message {
    fn history_id(&self) -> &history::Id {
        &self.history_id
    }

    fn id(&self) -> &Option<Id> {
        &self.id
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct MessageReferences {
    pub timestamp: Option<Timestamp>,
    pub id: Option<message::Id>,
}

impl MessageReferences {
    pub fn message_reference(
        &self,
        message_reference_types: &[isupport::MessageReferenceType],
    ) -> Option<isupport::MessageReference> {
        for message_reference_type in message_reference_types {
            match message_reference_type {
                isupport::MessageReferenceType::MessageId => {
                    if let Some(id) = &self.id {
                        return Some(isupport::MessageReference::MessageId(
                            id.clone(),
                        ));
                    }
                }
                isupport::MessageReferenceType::Timestamp => {
                    if let Some(timestamp) = &self.timestamp {
                        return Some(isupport::MessageReference::Timestamp(
                            *timestamp,
                        ));
                    }
                }
            }
        }

        None
    }
}

impl PartialEq for MessageReferences {
    fn eq(&self, other: &Self) -> bool {
        self.timestamp.eq(&other.timestamp)
    }
}

impl Eq for MessageReferences {}

impl Ord for MessageReferences {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.timestamp.cmp(&other.timestamp)
    }
}

impl PartialOrd for MessageReferences {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use hashbrown::HashSet;

    use super::{
        UserLookup, parse_fragments, parse_fragments_with_highlights,
        parse_fragments_with_users,
    };
    use crate::config::Highlights;
    use crate::config::buffer::{Condensation, CondensationFormat};
    use crate::config::highlights::Nickname;
    use crate::config::inclusivities::Inclusivities;
    use crate::history::reroute::RerouteRules;
    use crate::message::formatting::Color;
    use crate::message::{
        self, Content, Direction, Formatting, Fragment, Message,
        MessageDisplay, MessageWithContext, Source, Target, Time,
    };
    use crate::server::{Server, ServerName};
    use crate::user::{ChannelUsers, Nick, User};
    use crate::{isupport, target};

    #[test]
    fn summary_reduces_repeated_presence_changes() {
        use crate::message::source::server::Kind;

        let events = [
            // luca joins, leaves, and joins again => 1 user has joined
            ("luca", Kind::Join),
            ("luca", Kind::Part),
            ("luca", Kind::Join),
            // alice joins, bob joins, then alice leaves => 1 user has joined, 1 user has popped in
            ("alice", Kind::Join),
            ("bob", Kind::Join),
            ("alice", Kind::Part),
            // eve leaves, then joins again => 1 user has nipped out
            ("eve", Kind::Part),
            ("eve", Kind::Join),
        ];

        let messages: Vec<_> = events
            .into_iter()
            .map(|(nick, kind)| {
                MessageDisplay::from(Message {
                    history_id: crate::history::Id::default(),
                    time: Time::client("1970-01-01T00:00:00Z".parse().unwrap()),
                    direction: Direction::Received { is_echo: false },
                    source: Source::Server(Some(
                        crate::message::source::Server::new(
                            kind,
                            Some(Nick::from_str(
                                nick,
                                isupport::CaseMap::default(),
                            )),
                            None,
                            false,
                        ),
                    )),
                    target: Target::Channel {
                        channel: target::Channel::from_str(
                            "#test",
                            &['#'],
                            isupport::CaseMap::default(),
                        ),
                    },
                    content: Content::Plain(format!("{nick}: {kind:?}")),
                    id: None,
                    reply_to: None,
                    relayed_by: None,
                    hidden_urls: HashSet::default(),
                    reactions: vec![],
                    rerouted_from: None,
                    mentions: vec![],
                    mentions_us: false,
                    redaction: None,
                })
            })
            .collect();

        let config = Condensation {
            format: CondensationFormat::Summary,
            ..Condensation::default()
        };

        let message_refs: Vec<&MessageDisplay> = messages.iter().collect();
        let condensed = super::condense(&message_refs, &config)
            .expect("the events should produce a condensed message");

        let Content::Fragments(fragments) = &condensed.inner.content else {
            panic!("expected summary fragments");
        };

        assert_eq!(
            fragments,
            &vec![
                Fragment::Text("2 users ".into()),
                Fragment::Condensed {
                    text: "joined".into(),
                    source: crate::message::source::Server::new(
                        Kind::Join,
                        None,
                        None,
                        false,
                    ),
                },
                Fragment::Text(", 1 user ".into()),
                Fragment::Condensed {
                    text: "popped in".into(),
                    source: crate::message::source::Server::new(
                        Kind::Join,
                        None,
                        None,
                        false,
                    ),
                },
                Fragment::Text(", 1 user ".into()),
                Fragment::Condensed {
                    text: "nipped out".into(),
                    source: crate::message::source::Server::new(
                        Kind::Part,
                        None,
                        None,
                        false,
                    ),
                }
            ],
        );
    }

    #[test]
    fn special_targets() {
        use hashbrown::HashMap;
        use irc::proto;

        use crate::buffer::BuffersContextSnapshot;

        let reroute_rules = RerouteRules::default();
        let buffers_context = BuffersContextSnapshot::empty();

        let server = Server::from(ServerName::from("test-server"));

        let isupport = HashMap::<isupport::Kind, isupport::Parameter>::new();

        let chantypes = isupport::get_chantypes_or_default(&isupport);
        let statusmsg = isupport::get_statusmsg_or_default(&isupport);
        let casemapping = isupport::get_casemapping_or_default(&isupport);

        let our_nick = Nick::from_str("dan", casemapping);

        let our_user = User::from(our_nick.clone());

        let tests = [
            (
                ":dan!d@localhost NOTICE * :Server notice! \r\n",
                Some((
                    Source::User(User::from(Nick::from_str(
                        "dan",
                        casemapping,
                    ))),
                    Target::Server,
                    None,
                )),
            ),
            (
                ":dan!d@localhost PRIVMSG $$* :Mass message! \r\n",
                Some((
                    Source::User(User::from(Nick::from_str(
                        "dan",
                        casemapping,
                    ))),
                    Target::Query {
                        query: target::Query::from(our_user),
                    },
                    None,
                )),
            ),
        ];

        for (irc_message, expected) in tests {
            let encoded = proto::parse::message(irc_message).unwrap();

            let actual = message::source_and_target(
                &message::Encoded(encoded),
                &our_nick,
                &reroute_rules,
                &buffers_context,
                &|_: &User, _: &target::Channel| None,
                &server,
                chantypes,
                statusmsg,
                casemapping,
            );

            assert_eq!(expected, actual);
        }
    }

    #[test]
    fn fragments_parsing() {
        let tests = [
            (
                r##"#channel: "#foo" #foo's"##,
                vec![
                    Fragment::Channel("#channel".into()),
                    Fragment::Text(": \"".into()),
                    Fragment::Channel("#foo".into()),
                    Fragment::Text("\" ".into()),
                    Fragment::Channel("#foo's".into()),
                ],
            ),
            (
                "Test channels #test.123.,! and another #channel? and #testing!!",
                vec![
                    Fragment::Text("Test channels ".into()),
                    Fragment::Channel("#test.123.".into()),
                    Fragment::Text(",! and another ".into()),
                    Fragment::Channel("#channel".into()),
                    Fragment::Text("? and ".into()),
                    Fragment::Channel("#testing".into()),
                    Fragment::Text("!!".into()),
                ],
            ),
            (
                "Testing delimiters in channel name (#[channel] here).",
                vec![
                    Fragment::Text("Testing delimiters in channel name (".into()),
                    Fragment::Channel("#[channel]".into()),
                    Fragment::Text(" here).".into()),
                ],
            ),
            (
                "Testing delimiters \"quoting a #channel\" here.",
                vec![
                    Fragment::Text("Testing delimiters \"quoting a ".into()),
                    Fragment::Channel("#channel".into()),
                    Fragment::Text("\" here.".into()),
                ],
            ),
            (
                "Testing delimiters (this is a #channel) here.",
                vec![
                    Fragment::Text("Testing delimiters (this is a ".into()),
                    Fragment::Channel("#channel".into()),
                    Fragment::Text(") here.".into()),
                ],
            ),
            (
                "(#channel1 and #channel2).",
                vec![
                    Fragment::Text("(".into()),
                    Fragment::Channel("#channel1".into()),
                    Fragment::Text(" and ".into()),
                    Fragment::Channel("#channel2".into()),
                    Fragment::Text(").".into()),
                ],
            ),
            (
                "testing new line #match\ning.",
                vec![
                    Fragment::Text("testing new line ".into()),
                    Fragment::Channel("#match".into()),
                    Fragment::Text("\ning.".into()),
                ],
            ),
            (
                "\"a #test\",",
                vec![
                    Fragment::Text("\"a ".into()),
                    Fragment::Channel("#test".into()),
                    Fragment::Text("\",".into()),
                ],
            ),
            (
                "#!/bin/sh",
                vec![
                    Fragment::Channel("#!/bin/sh".into()),
                ],
            ),
            (
                "foo#bar and #foo",
                vec![
                    Fragment::Text("foo#bar and ".into()),
                    Fragment::Channel("#foo".into()),
                ],
            ),
            (
                "Checkout https://foo.bar/asdf?1=2 now!",
                vec![
                    Fragment::Text("Checkout ".into()),
                    Fragment::Url("https://foo.bar/asdf?1=2".parse().unwrap(), "https://foo.bar/asdf?1=2".to_string()),
                    Fragment::Text(" now!".into()),
                ],
            ),
            (
                "http://google.us.edi?34535/534534?dfg=g&fg",
                vec![Fragment::Url(
                    "http://google.us.edi?34535/534534?dfg=g&fg".parse().unwrap(), "http://google.us.edi?34535/534534?dfg=g&fg".to_string(),
                )],
            ),
            (
                "http://regexr.com is a great tool",
                vec![
                    Fragment::Url("http://regexr.com".parse().unwrap(), "http://regexr.com".to_string()),
                    Fragment::Text(" is a great tool".into()),
                ],
            ),
            (
                "We have a wiki at https://halloy.chat",
                vec![
                    Fragment::Text("We have a wiki at ".into()),
                    Fragment::Url("https://halloy.chat".parse().unwrap(), "https://halloy.chat".to_string()),
                ],
            ),
            (
                "https://catgirl.delivery/2024/07/25/sometimes-it-is-correct-to-blame-the-compiler/",
                vec![Fragment::Url(
                    "https://catgirl.delivery/2024/07/25/sometimes-it-is-correct-to-blame-the-compiler/".parse().unwrap(), "https://catgirl.delivery/2024/07/25/sometimes-it-is-correct-to-blame-the-compiler/".to_string()
                )],
            ),
            (
                "https://www.google.com/maps/@61.0873595,-27.322408,3z?entry=ttu",
                vec![Fragment::Url(
                    "https://www.google.com/maps/@61.0873595,-27.322408,3z?entry=ttu".parse().unwrap(), "https://www.google.com/maps/@61.0873595,-27.322408,3z?entry=ttu".to_string()
                )],
            ),
            (
                "https://doc.rust-lang.org/book/ch03-05-control-flow.html#loop-labels-to-disambiguate-between-multiple-loops",
                vec![Fragment::Url(
                    "https://doc.rust-lang.org/book/ch03-05-control-flow.html#loop-labels-to-disambiguate-between-multiple-loops".parse().unwrap(), "https://doc.rust-lang.org/book/ch03-05-control-flow.html#loop-labels-to-disambiguate-between-multiple-loops".to_string()
                )],
            ),
            (
                "(https://yt.drgnz.club/watch?v=s_VH36ChGXw and https://invidious.incogniweb.net/watch?v=H3v9unphfi0).",
                vec![
                    Fragment::Text("(".into()),
                    Fragment::Url("https://yt.drgnz.club/watch?v=s_VH36ChGXw".parse().unwrap(), "https://yt.drgnz.club/watch?v=s_VH36ChGXw".to_string()),
                    Fragment::Text(" and ".into()),
                    Fragment::Url("https://invidious.incogniweb.net/watch?v=H3v9unphfi0".parse().unwrap(), "https://invidious.incogniweb.net/watch?v=H3v9unphfi0".to_string()),
                    Fragment::Text(").".into()),
                ],
            ),
            (
                "https://www.reddit.com/r/witze/comments/1fcoz5a/ein_vampir_auf_einem_tandem_gerät_in_eine/", // spellchecker:disable-line
                vec![Fragment::Url(
                    "https://www.reddit.com/r/witze/comments/1fcoz5a/ein_vampir_auf_einem_tandem_gerät_in_eine/".parse().unwrap(), "https://www.reddit.com/r/witze/comments/1fcoz5a/ein_vampir_auf_einem_tandem_gerät_in_eine/".to_string() // spellchecker:disable-line
                )],
            ),
            (
                "http://öbb.at",
                vec![
                    Fragment::Url("http://öbb.at".parse().unwrap(), "http://öbb.at".to_string()),
                ],
            ),
            (
                "(Example brackets https://example.com)",
                vec![
                    Fragment::Text("(Example brackets ".into()),
                    Fragment::Url("https://example.com".parse().unwrap(), "https://example.com".to_string()),
                    Fragment::Text(")".into()),
                ]
            ),
            (
                "see website (https://website-url.com)",
                vec![
                    Fragment::Text("see website (".into()),
                    Fragment::Url("https://website-url.com".parse().unwrap(), "https://website-url.com".to_string()),
                    Fragment::Text(")".into()),
                ]
            ),
            (
                "This is a valid url https://www.example.com/test_(example)",
                vec![
                    Fragment::Text("This is a valid url ".into()),
                    Fragment::Url("https://www.example.com/test_(example)".parse().unwrap(), "https://www.example.com/test_(example)".to_string()),
                ]
            ),
            (
                "(This is also a valid url https://www.example.com/another_test_(example))",
                vec![
                    Fragment::Text("(This is also a valid url ".into()),
                    Fragment::Url("https://www.example.com/another_test_(example)".parse().unwrap(), "https://www.example.com/another_test_(example)".to_string()),
                    Fragment::Text(")".into()),
                ]
            ),
            (
                "test ) and another test (https://example.com/)",
                vec![
                    Fragment::Text("test ) and another test (".into()),
                    Fragment::Url("https://example.com/".parse().unwrap(), "https://example.com/".to_string()),
                    Fragment::Text(")".into()),
                ]
            ),
            (
                "what about https://example.com/]",
                vec![
                    Fragment::Text("what about ".into()),
                    Fragment::Url("https://example.com/]".parse().unwrap(), "https://example.com/]".to_string()),
                ]
            ),
            (
                "what about https://example.com/a[test]",
                vec![
                    Fragment::Text("what about ".into()),
                    Fragment::Url("https://example.com/a[test]".parse().unwrap(), "https://example.com/a[test]".to_string()),
                ]
            ),
            (
                "{test: https://halloy.chat/configuration/context-menu}",
                vec![
                    Fragment::Text("{test: ".into()),
                    Fragment::Url("https://halloy.chat/configuration/context-menu".parse().unwrap(), "https://halloy.chat/configuration/context-menu".to_string()),
                    Fragment::Text("}".into()),
                ],
            ),
            (
                "[another test!!!: https://themes.halloy.chat]",
                vec![
                    Fragment::Text("[another test!!!: ".into()),
                    Fragment::Url("https://themes.halloy.chat".parse().unwrap(), "https://themes.halloy.chat".to_string()),
                    Fragment::Text("]".into()),
                ],
            ),
            (
                r#""Check https://flathub.org/en/apps/org.squidowl.halloy""#,
                vec![
                    Fragment::Text(r#""Check "#.into()),
                    Fragment::Url("https://flathub.org/en/apps/org.squidowl.halloy".parse().unwrap(), "https://flathub.org/en/apps/org.squidowl.halloy".to_string()),
                    Fragment::Text(r#"""#.into()),
                ],
            ),
            (
                "\u{f}\u{3}03VLC\u{f} \u{3}05master\u{f} \u{3}06somenick\u{f} \u{3}14http://some.website.com/\u{f} * describe commit * \u{3}14https://code.videolan.org/videolan/vlc/\u{f}",
                vec![
                    Fragment::Formatted{ text: "VLC".into(), formatting: Formatting { fg: Some(Color::Green), ..Formatting::default() }},
                    Fragment::Text(" ".into()),
                    Fragment::Formatted{ text: "master".into(), formatting: Formatting { fg: Some(Color::Brown), ..Formatting::default() }},
                    Fragment::Text(" ".into()),
                    Fragment::Formatted{ text: "somenick".into(), formatting: Formatting { fg: Some(Color::Magenta), ..Formatting::default() }},
                    Fragment::Text(" ".into()),
                    Fragment::Url("http://some.website.com/".parse().unwrap(), "http://some.website.com/".to_string()),
                    Fragment::Text(" * describe commit * ".into()),
                    Fragment::Url("https://code.videolan.org/videolan/vlc/".parse().unwrap(), "https://code.videolan.org/videolan/vlc/".to_string()),
                ],
            ),
            (
                "\u{f}\u{11}code span that wraps a https://www.website.com/ like so\u{f}",
                vec![
                    Fragment::Formatted{ text: "code span that wraps a https://www.website.com/ like so".into(), formatting: Formatting { monospace: true, ..Formatting::default() }},
                ],
            ),
            (
                "\u{f}\u{3}09color that wraps a https://www.website.com/ like so\u{f}",
                vec![
                    Fragment::Formatted{ text: "color that wraps a ".into(), formatting: Formatting { fg: Some(Color::LightGreen), ..Formatting::default() }},
                    Fragment::Url("https://www.website.com/".parse().unwrap(), "https://www.website.com/".to_string()),
                    Fragment::Formatted{ text: " like so".into(), formatting: Formatting { fg: Some(Color::LightGreen), ..Formatting::default() }},
                ],
            ),
            (
                "\u{f}\u{3}11color that wraps a #channel like so\u{f}",
                vec![
                    Fragment::Formatted{ text: "color that wraps a ".into(), formatting: Formatting { fg: Some(Color::LightCyan), ..Formatting::default() }},
                    Fragment::Channel("#channel".into()),
                    Fragment::Formatted{ text: " like so".into(), formatting: Formatting { fg: Some(Color::LightCyan), ..Formatting::default() }},
                ],
            ),
            (
                "\u{3}22,33testing normal color with background and color \u{3}reset",
                vec![
                    Fragment::Formatted { text: "testing normal color with background and color ".into(), formatting: Formatting { fg: Some(Color::Code22), bg: Some(Color::Code33), ..Formatting::default() }},
                    Fragment::Text("reset".into()),
                ],
            ),
            (
                "\u{4}ffffff,0909aatesting hex color with background and color \u{4}reset",
                vec![
                    Fragment::Formatted { text: "testing hex color with background and color ".into(), formatting: Formatting { fg: Some(Color::Rgb(255, 255, 255)), bg: Some(Color::Rgb(9, 9, 170)), ..Formatting::default() }},
                    Fragment::Text("reset".into()),
                ],
            ),
            (
                "\u{3}22, testing comma that doesn't indicate background \u{3}reset",
                vec![
                    Fragment::Formatted { text: ", testing comma that doesn't indicate background ".into(), formatting: Formatting { fg: Some(Color::Code22), ..Formatting::default() }},
                    Fragment::Text("reset".into()),
                ],
            ),
            (
                "https://en.wiktionary.org/wiki/百聞は一見に如かず",
                vec![Fragment::Url(
                    "https://en.wiktionary.org/wiki/百聞は一見に如かず".parse().unwrap(), "https://en.wiktionary.org/wiki/百聞は一見に如かず".to_string()
                )],
            ),
            (
                "open http://localhost/foo in a browser",
                vec![
                    Fragment::Text("open ".into()),
                    Fragment::Url("http://localhost/foo".parse().unwrap(), "http://localhost/foo".to_string()),
                    Fragment::Text(" in a browser".into()),
                ],
            ),
            (
                "http://localhost:8080/api",
                vec![Fragment::Url(
                    "http://localhost:8080/api".parse().unwrap(), "http://localhost:8080/api".to_string(),
                )],
            ),
            (
                "https://localhost/secure",
                vec![Fragment::Url(
                    "https://localhost/secure".parse().unwrap(), "https://localhost/secure".to_string(),
                )],
            ),
            (
                "ws://localhost:9000/socket",
                vec![Fragment::Url(
                    "ws://localhost:9000/socket".parse().unwrap(), "ws://localhost:9000/socket".to_string(),
                )],
            ),
            (
                "http://127.0.0.1:8080/api",
                vec![Fragment::Url(
                    "http://127.0.0.1:8080/api".parse().unwrap(), "http://127.0.0.1:8080/api".to_string(),
                )],
            ),
            (
                "This is an IPv6 URL: http://[::1]:3000/test-link. And this is not an IPv6 URL: http://[::1]:[3000]/test-not-link.",
                vec![
                    Fragment::Text("This is an IPv6 URL: ".into()),
                    Fragment::Url("http://[::1]:3000/test-link".parse().unwrap(), "http://[::1]:3000/test-link".to_string()),
                    Fragment::Text(". And this is not an IPv6 URL: http://[::1]:[3000]/test-not-link.".into()),
                ],
            ),
        ];

        for (text, expected) in tests {
            let Content::Fragments(actual) = parse_fragments(text.to_string())
            else {
                panic!("expected fragments from {text}")
            };

            assert_eq!(expected, actual);
        }
    }

    #[test]
    fn fragment_url_preserves_raw_and_canonical() {
        // Non-ASCII URLs should display as is, but expose
        // percent-encoded canonical form for cache lookups and opening.
        let Content::Fragments(fragments) = parse_fragments(
            "https://en.wiktionary.org/wiki/百聞は一見に如かず".to_string(),
        ) else {
            panic!("expected fragments");
        };

        let [Fragment::Url(canonical, raw)] = fragments.as_slice() else {
            panic!("expected single Url fragment");
        };

        assert_eq!(raw, "https://en.wiktionary.org/wiki/百聞は一見に如かず");
        assert_eq!(
            canonical.as_str(),
            "https://en.wiktionary.org/wiki/%E7%99%BE%E8%81%9E%E3%81%AF%E4%B8%80%E8%A6%8B%E3%81%AB%E5%A6%82%E3%81%8B%E3%81%9A"
        );
    }

    #[test]
    fn fragment_url_preserves_percent_encoded_segments_after_parentheses() {
        let Content::Fragments(fragments) = parse_fragments(
            "https://billwurtz.com/(What)%20Love%20Is.mp3".to_string(),
        ) else {
            panic!("expected fragments");
        };

        let [Fragment::Url(canonical, raw)] = fragments.as_slice() else {
            panic!("expected single Url fragment");
        };

        assert_eq!(raw, "https://billwurtz.com/(What)%20Love%20Is.mp3");
        assert_eq!(
            canonical.as_str(),
            "https://billwurtz.com/(What)%20Love%20Is.mp3"
        );
    }

    #[test]
    fn fragment_url_with_extra_closing_paren_in_path() {
        let Content::Fragments(fragments) = parse_fragments(
            "https://billwurtz.com/(What)%20Lov)e%20Is.mp3".to_string(),
        ) else {
            panic!("expected fragments");
        };

        let [Fragment::Url(canonical, raw)] = fragments.as_slice() else {
            panic!("expected single Url fragment, got {fragments:?}");
        };

        assert_eq!(raw, "https://billwurtz.com/(What)%20Lov)e%20Is.mp3");
        assert_eq!(
            canonical.as_str(),
            "https://billwurtz.com/(What)%20Lov)e%20Is.mp3"
        );
    }

    #[test]
    fn fragments_with_users_parsing() {
        let casemapping = isupport::CaseMap::default();
        let tests = [
            (
                (
                    "Hey Dave!~Dave@user/Dave have you seen &`Bill`?"
                        .to_string(),
                    ["Greg", "Dave", "Bob", "George_", "`Bill`"]
                        .into_iter()
                        .map(|nick| {
                            User::from(Nick::from_str(nick, casemapping))
                        })
                        .collect::<ChannelUsers>(),
                ),
                vec![
                    Fragment::Text("Hey ".into()),
                    Fragment::User(
                        User::from(Nick::from_str("Dave", casemapping)),
                        "Dave".into(),
                    ),
                    Fragment::Text("!~".into()),
                    Fragment::User(
                        User::from(Nick::from_str("Dave", casemapping)),
                        "Dave".into(),
                    ),
                    Fragment::Text("@user/Dave have you seen &".into()),
                    Fragment::User(
                        User::from(Nick::from_str("`Bill`", casemapping)),
                        "`Bill`".into(),
                    ),
                    Fragment::Text("?".into()),
                ],
            ),
            (
                (
                    "And they said: \"Susan, where are you?\" Susan..."
                        .to_string(),
                    ["Susan"]
                        .into_iter()
                        .map(|nick| {
                            User::from(Nick::from_str(nick, casemapping))
                        })
                        .collect::<ChannelUsers>(),
                ),
                vec![
                    Fragment::Text("And they said: \"".into()),
                    Fragment::User(
                        User::from(Nick::from_str("Susan", casemapping)),
                        "Susan".into(),
                    ),
                    Fragment::Text(", where are you?\" ".into()),
                    Fragment::User(
                        User::from(Nick::from_str("Susan", casemapping)),
                        "Susan".into(),
                    ),
                    Fragment::Text("...".into()),
                ],
            ),
            (
                (
                    "This shouldn't match but t _his_ should!".to_string(),
                    ["t"]
                        .into_iter()
                        .map(|nick| {
                            User::from(Nick::from_str(nick, casemapping))
                        })
                        .collect::<ChannelUsers>(),
                ),
                vec![
                    Fragment::Text("This shouldn't match but ".into()),
                    Fragment::User(
                        User::from(Nick::from_str("t", casemapping)),
                        "t".into(),
                    ),
                    Fragment::Text(" _his_ should!".into()),
                ],
            ),
            (
                (
                    "This t's matches but i.t. and t.i. should not!"
                        .to_string(),
                    ["t"]
                        .into_iter()
                        .map(|nick| {
                            User::from(Nick::from_str(nick, casemapping))
                        })
                        .collect::<ChannelUsers>(),
                ),
                vec![
                    Fragment::Text("This ".into()),
                    Fragment::User(
                        User::from(Nick::from_str("t", casemapping)),
                        "t".into(),
                    ),
                    Fragment::Text(
                        "'s matches but i.t. and t.i. should not!".into(),
                    ),
                ],
            ),
            (
                (
                    "These brackets <ExcludeBracketsNick> should strip and these (Nick1 and Nick2)"
                        .to_string(),
                    ["ExcludeBracketsNick", "Nick1", "Nick2"]
                        .into_iter()
                        .map(|nick| {
                            User::from(Nick::from_str(nick, casemapping))
                        })
                        .collect::<ChannelUsers>(),
                ),
                vec![
                    Fragment::Text("These brackets <".into()),
                    Fragment::User(
                        User::from(Nick::from_str(
                            "ExcludeBracketsNick",
                            casemapping,
                        )),
                        "ExcludeBracketsNick".into(),
                    ),
                    Fragment::Text("> should strip and these (".into()),
                    Fragment::User(
                        User::from(Nick::from_str(
                            "Nick1",
                            casemapping,
                        )),
                        "Nick1".into(),
                    ),
                    Fragment::Text(" and ".into()),
                    Fragment::User(
                        User::from(Nick::from_str(
                            "Nick2",
                            casemapping,
                        )),
                        "Nick2".into(),
                    ),
                    Fragment::Text(")".into()),
                ],
            ),
        ];
        for ((text, channel_users), expected) in tests {
            if let Content::Fragments(actual) = parse_fragments_with_users(
                text.clone(),
                UserLookup::channel(Some(&channel_users)),
                casemapping,
            ) {
                assert_eq!(expected, actual);
            } else {
                panic!("expected fragments with users from {text}");
            }
        }
    }

    #[test]
    fn fragments_with_highlights_parsing() {
        use hashbrown::HashMap;

        let server = Server {
            name: "Test Server".into(),
            network: None,
        };

        let isupport = HashMap::<isupport::Kind, isupport::Parameter>::new();

        let chantypes = isupport::get_chantypes_or_default(&isupport);
        let statusmsg = isupport::get_statusmsg_or_default(&isupport);
        let casemapping = isupport::get_casemapping_or_default(&isupport);

        let tests = [
            (
                (
                    "Bob: I'm in #interesting with Greg, George_, &`bill`. I hope @Dave doesn't notice. Bob's message".to_string(),
                    User::from(Nick::from_str("Steve", casemapping)),
                    [
                        "Greg",
                        "Dave",
                        "Bob",
                        "George_",
                        "`Bill`",
                        "Steve",
                    ].into_iter().map(|nick| User::from(Nick::from_str(nick, casemapping))).collect::<ChannelUsers>(),
                    target::Target::parse("#interesting", chantypes, statusmsg, casemapping),
                    Nick::from_str("Bob", casemapping),
                    &Highlights {
                        nickname: Nickname {exclude: None, include: Some(Inclusivities::parse(vec!["#interesting".into()])), case_insensitive: true},
                        matches: vec![],
                    },
                ),
                Some(vec![
                    Fragment::HighlightNick(User::from(Nick::from_str("Bob", casemapping)), "Bob".into()),
                    Fragment::Text(": I'm in ".into()),
                    Fragment::Channel("#interesting".into()),
                    Fragment::Text(" with ".into()),
                    Fragment::User(User::from(Nick::from_str("Greg", casemapping)), "Greg".into()),
                    Fragment::Text(", ".into()),
                    Fragment::User(User::from(Nick::from_str("George_", casemapping)), "George_".into()),
                    Fragment::Text(", &".into()),
                    Fragment::User(User::from(Nick::from_str("`Bill`", casemapping)), "`bill`".into()),
                    Fragment::Text(". I hope @".into()),
                    Fragment::User(User::from(Nick::from_str("Dave", casemapping)), "Dave".into()),
                    Fragment::Text(" doesn't notice. ".into()),
                    Fragment::HighlightNick(User::from(Nick::from_str("Bob", casemapping)), "Bob".into()),
                    Fragment::Text("'s message".into()),
                ]),
            ),
            (
                (
                    "the boat would bob up and down!".to_string(),
                    User::from(Nick::from_str("Greg", casemapping)),
                    [
                        "Greg",
                        "Dave",
                        "Bob",
                        "George_",
                        "`Bill`",
                    ].into_iter().map(|nick| User::from(Nick::from_str(nick, casemapping))).collect::<ChannelUsers>(),
                    target::Target::parse("#interesting", chantypes, statusmsg, casemapping),
                    Nick::from_str("Bob", casemapping),
                    &Highlights {
                        nickname: Nickname {exclude: None, include: None, case_insensitive: false},
                        matches: vec![],
                    },
                ),
                Some(vec![
                    Fragment::Text("the boat would ".into()),
                    Fragment::User(User::from(Nick::from_str("Bob", casemapping)), "bob".into()),
                    Fragment::Text(" up and down!".into()),
                ]),
            ),
            (
                (
                    "\u{3}14<\u{3}\u{3}04lurk_\u{3}\u{3}14/rx>\u{3} f_~oftc: > A��\u{1f}qj\u{14}��L�5�g���5�P��yn_?�i3g�1\u{7f}mE�\\X��� Xe�\u{5fa}{d�+�`@�^��NK��~~ޏ\u{7}\u{8}\u{15}\\�\u{4}A� \u{f}\u{1c}�N\u{11}6�r�\u{4}t��Q��\u{1c}�m\u{19}��".to_string(),
                    User::from(Nick::from_str("rx", casemapping)),
                    [
                        "f_",
                        "rx",
                    ].into_iter().map(|nick| User::from(Nick::from_str(nick, casemapping))).collect::<ChannelUsers>(),
                    target::Target::parse("#funderscore-helped", chantypes, statusmsg, casemapping),
                    Nick::from_str("f_", casemapping),
                    &Highlights {
                        nickname: Nickname {exclude: None, include: Some(Inclusivities::all()), case_insensitive: true},
                        matches: vec![],
                    },
                ),
                None, // We only care that this message doesn't cause the parser to panic
            ),
        ];
        for (
            (text, user, channel_users, target, our_nick, highlights),
            expected,
        ) in tests
        {
            if let (Content::Fragments(actual), _) =
                parse_fragments_with_highlights(
                    text.clone(),
                    Some(&user),
                    UserLookup::channel(Some(&channel_users)),
                    &target,
                    &our_nick,
                    highlights,
                    &server,
                    casemapping,
                )
            {
                if let Some(expected) = expected {
                    assert_eq!(expected, actual);
                }
            } else {
                panic!("expected fragments with highlighting from {text}");
            }
        }
    }

    #[test]
    fn mentions_tag_parsing() {
        use irc::proto;

        use crate::message::Encoded;

        let casemapping = isupport::CaseMap::default();

        let mentions = |irc_message: &str| {
            Encoded::from(proto::parse::message(irc_message).unwrap())
                .mentions(casemapping)
                .map(|mentions| {
                    mentions
                        .iter()
                        .map(|nick| nick.as_str().to_owned())
                        .collect::<Vec<_>>()
                })
        };

        assert_eq!(mentions(":dan!d@h PRIVMSG #chan :hi\r\n"), None);
        assert_eq!(
            mentions("@+draft/mentions :dan!d@h PRIVMSG #chan :hi\r\n"),
            Some(vec![])
        );
        assert_eq!(
            mentions(
                "@+draft/mentions=alice,carol :dan!d@h PRIVMSG #chan :hi\r\n"
            ),
            Some(vec!["alice".to_owned(), "carol".to_owned()])
        );
        // repeated nicks (under casemapping) are a single mention, `@...` is
        // stripped, and `$...` is ignored
        assert_eq!(
            mentions(
                "@+draft/mentions=alice,ALICE,bob@future,$reserved :dan!d@h PRIVMSG #chan :hi\r\n"
            ),
            Some(vec!["alice".to_owned(), "bob".to_owned()])
        );
    }

    #[test]
    fn mentions_tag_controls_nick_rendering() {
        let server = Server {
            name: "Test Server".into(),
            network: None,
        };

        // nicks rendered as users (including highlighted ones)
        let users =
            |irc_message: &str| match message_with_context_from_irc_message(
                irc_message,
                &server,
            )
            .inner
            .content
            {
                Content::Fragments(fragments) => fragments
                    .into_iter()
                    .filter_map(|fragment| match fragment {
                        Fragment::User(_, raw)
                        | Fragment::HighlightNick(_, raw) => Some(raw),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
                _ => vec![],
            };

        // our own echo without mentions is plain text
        assert!(
            users("@+draft/mentions :our_nick!u@h PRIVMSG #chan :dan test\r\n")
                .is_empty()
        );
        // only mentioned nicks are rendered as nicks
        assert_eq!(
            users(
                "@+draft/mentions=dan :our_nick!u@h PRIVMSG #chan :dan and chat\r\n"
            ),
            ["dan"]
        );
        assert_eq!(
            users(
                "@+draft/mentions=chat :dan!d@h PRIVMSG #chan :chat and our_nick\r\n"
            ),
            ["chat"]
        );
        // actions keep the sender's nick, but other nicks need a mention
        assert_eq!(
            users(
                "@+draft/mentions :dan!d@h PRIVMSG #chan :\u{1}ACTION waves at chat\u{1}\r\n"
            ),
            ["dan"]
        );
    }

    #[test]
    fn mentions_tag_controls_nick_highlight() {
        let server = Server {
            name: "Test Server".into(),
            network: None,
        };

        let highlighted = |irc_message: &str| {
            message_with_context_from_irc_message(irc_message, &server)
                .highlight
                .is_some()
        };

        // no tag: fall back to searching the text
        assert!(highlighted(
            ":dan!d@localhost PRIVMSG #chan :our_nick: hello\r\n"
        ));
        // tag lists us
        assert!(highlighted(
            "@+draft/mentions=OUR_NICK :dan!d@localhost PRIVMSG #chan :our_nick: hello\r\n"
        ));
        // tag present without us: talking about us, not to us
        assert!(!highlighted(
            "@+draft/mentions=chat :dan!d@localhost PRIVMSG #chan :chat: ask our_nick\r\n"
        ));
        // actions respect the tag too
        assert!(!highlighted(
            "@+draft/mentions :dan!d@localhost PRIVMSG #chan :\u{1}ACTION waves at our_nick\u{1}\r\n"
        ));
        assert!(highlighted(
            "@+draft/mentions=our_nick :dan!d@localhost PRIVMSG #chan :\u{1}ACTION waves at our_nick\u{1}\r\n"
        ));
        // a reply that lists us without repeating our nick
        assert!(
            message_with_context_from_irc_message(
                "@+draft/reply=123;+draft/mentions=our_nick :dan!d@h PRIVMSG #chan :sounds good\r\n",
                &server,
            )
            .inner
            .triggers_highlight()
        );
        // our own echo never highlights us
        assert!(!highlighted(
            "@+draft/mentions=our_nick :our_nick!u@h PRIVMSG #chan :note to self\r\n"
        ));
    }

    pub fn message_with_context_from_irc_message(
        irc_message: &str,
        server: &Server,
    ) -> MessageWithContext {
        use hashbrown::HashMap;
        use irc::proto;

        use crate::buffer::BuffersContextSnapshot;
        use crate::config::Config;
        use crate::history::reroute::RerouteRules;
        use crate::message::Encoded;

        let isupport = HashMap::<isupport::Kind, isupport::Parameter>::new();

        let our_nick = Nick::from_str(
            "our_nick",
            isupport::get_casemapping_or_default(&isupport),
        );

        let channel_users: ChannelUsers = [
            User::from(Nick::from_str(
                "chat",
                isupport::get_casemapping_or_default(&isupport),
            )),
            User::from(Nick::from_str(
                "dan",
                isupport::get_casemapping_or_default(&isupport),
            )),
            User::from(our_nick.clone()),
        ]
        .into_iter()
        .collect();

        let encoded = proto::parse::message(irc_message).unwrap();

        Message::received(
            Encoded::from(encoded.clone()),
            &our_nick,
            &Config::default(),
            &RerouteRules::default(),
            &BuffersContextSnapshot::empty(),
            |user: &User, _channel: &target::Channel| {
                channel_users
                    .iter()
                    .find(|channel_user| *channel_user == user)
                    .cloned()
            },
            |_channel: &target::Channel| Some(&channel_users),
            server,
            isupport::get_chantypes_or_default(&isupport),
            isupport::get_statusmsg_or_default(&isupport),
            isupport::get_casemapping_or_default(&isupport),
            isupport::get_prefix_or_default(&isupport),
        )
        .expect("failed to create Message from {encoded:?}")
    }

    #[test]
    fn server_notice_with_wildcard_target_uses_server_buffer() {
        let server = Server {
            name: "Test Server".into(),
            network: None,
        };

        let message_with_context = message_with_context_from_irc_message(
            "@time=2026-03-22T02:29:14.051Z :osmium.libera.chat NOTICE * :*** Notice -- [snip]\r\n",
            &server,
        );

        assert!(message_with_context.highlight.is_none());
        assert!(matches!(
            message_with_context.inner.source,
            Source::Server(None)
        ));
        assert!(matches!(
            message_with_context.inner.target,
            crate::message::Target::Server
        ));
        assert_eq!(message_with_context.inner.text(), "*** Notice -- [snip]");
    }

    #[test]
    fn wildcard_target_with_user_source_uses_server_buffer() {
        let server = Server {
            name: "Test Server".into(),
            network: None,
        };

        let message_with_context = message_with_context_from_irc_message(
            ":dan!d@localhost NOTICE * :maintenance window\r\n",
            &server,
        );

        assert!(message_with_context.highlight.is_none());
        assert!(matches!(
            message_with_context.inner.source,
            Source::User(ref user) if user.nickname().to_string() == "dan"
        ));
        assert!(matches!(message_with_context.inner.target, Target::Server));
        assert_eq!(message_with_context.inner.text(), "maintenance window");
    }

    #[test]
    fn own_join_has_content() {
        let server = Server {
            name: "Test Server".into(),
            network: None,
        };

        let message_with_context = message_with_context_from_irc_message(
            ":our_nick!o@localhost JOIN #halloy\r\n",
            &server,
        );

        assert!(
            message_with_context
                .inner
                .text()
                .contains("our_nick has joined the channel")
        );
    }
}
