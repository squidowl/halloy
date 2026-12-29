use std::io;
use std::path::PathBuf;
use std::time::Instant;

use futures::FutureExt;
use futures::future::BoxFuture;
use hashbrown::HashMap;
use irc::proto;
use irc::proto::format;
use nom::character::complete::char;
use nom::combinator::{cut, map, rest, verify};
use nom::multi::{many_m_n, many0_count, many1_count};
use nom::{Finish, IResult, Parser};
use tokio::time::Duration;

pub use self::draft::Draft;
use crate::capabilities::{Capabilities, MultilineBatchKind};
use crate::config::buffer::text_input::{AutoFormat, MarkdownFeatures};
use crate::features::Features;
use crate::history::storage;
use crate::message::formatting;
use crate::target::Target;
use crate::user::Nick;
use crate::{
    Command, Config, Server, buffer, command, environment, isupport, message,
};

pub mod draft;

const INPUT_HISTORY_LENGTH: usize = 100;

/// Save input drafts with this period (or longer if no changes are made)
const DRAFT_SAVE_EVERY: Duration = Duration::from_secs(10);

pub fn parse(
    buffer: buffer::Upstream,
    auto_format: &AutoFormat,
    input: &str,
    code_fence: Option<&CodeFence>,
    our_nickname: Option<&Nick>,
    in_channel: Option<bool>,
    is_connected: bool,
    isupport: &HashMap<isupport::Kind, isupport::Parameter>,
    capabilities: &Capabilities,
    features: &Features,
    filehost_url: Option<&str>,
    relay_bytes: usize,
    config: &Config,
) -> Result<Parsed, Error> {
    let content = if let Some(open_code_fence) = code_fence {
        if let Some(close_code_fence) = parse_code_fence(input)
            .finish()
            .ok()
            .map(|(_, code_fence)| code_fence)
            && close_code_fence.backticks >= open_code_fence.backticks
            && close_code_fence.info.is_none()
        {
            return Ok(Parsed::CodeFence(close_code_fence));
        }

        Content::Text(format!(
            "\u{11}{}\u{11}",
            remove_indent(input, open_code_fence)
                .finish()
                .ok()
                .map_or(input, |(_, unindented)| unindented)
        ))
    } else {
        if auto_format.encodes_markdown_features(MarkdownFeatures::Code)
            && let Some(open_code_fence) = parse_code_fence(input)
                .finish()
                .ok()
                .map(|(_, code_fence)| code_fence)
        {
            return Ok(Parsed::CodeFence(open_code_fence));
        }

        match command::parse(
            input,
            Some(&buffer),
            our_nickname,
            auto_format,
            is_connected,
            isupport,
            capabilities,
            features,
            filehost_url,
            config,
        ) {
            Ok(Command::Internal(command)) => {
                if is_connected {
                    if matches!(command, command::Internal::Reconnect) {
                        return Err(Error::Command(command::Error::Connected));
                    } else {
                        return Ok(Parsed::Internal(command));
                    }
                } else if matches!(
                    command,
                    command::Internal::Reconnect
                        | command::Internal::Connect(_)
                        | command::Internal::Exec(_)
                        | command::Internal::Search(_)
                        | command::Internal::ShowBuffers(_)
                ) {
                    return Ok(Parsed::Internal(command));
                } else {
                    return Err(Error::Command(command::Error::Disconnected));
                }
            }
            // Auto-formatting for commands is done in command parsing, so that
            // plain/format commands can be parsed directly as their
            // corresponding IRC command.
            Ok(Command::Irc(command, warning)) => {
                Content::Command(command, warning)
            }
            Err(command::Error::MissingSlash) => {
                let text = if let Some(encoding) = auto_format.encoding() {
                    formatting::encode(input, encoding)
                } else {
                    input.to_string()
                };

                Content::Text(text)
            }
            Err(command::Error::HasDoubleSlash) => {
                let text = input.strip_prefix('/').unwrap_or(input);

                let text = if let Some(encoding) = auto_format.encoding() {
                    formatting::encode(text, encoding)
                } else {
                    text.to_string()
                };

                Content::Text(text)
            }
            Err(error) => return Err(Error::Command(error)),
        }
    };

    let is_command = matches!(content, Content::Command(..));

    let parsed = Parsed::Input(Input { buffer, content });

    if let Some(multiline_limits) = capabilities.multiline_limits()
        && let Some((text, _)) = parsed
            .multiline_content(isupport::get_casemapping_or_default(isupport))
    {
        if text.len() > multiline_limits.max_bytes {
            return Err(Error::ExceedsByteLimit {
                bytes: text.len(),
                bytes_limit: multiline_limits.max_bytes,
            });
        }
    } else if let Parsed::Input(Input { buffer, content }) = &parsed
        && let Some(message_bytes) = content
            .proto(buffer)
            .map(|message| format::message(message).len())
    {
        let message_bytes = match &content {
            Content::Text(_)
            | Content::Command(command::Irc::Msg(_, _), _)
            | Content::Command(command::Irc::Me(_, _), _)
            | Content::Command(command::Irc::Notice(_, _), _) => {
                message_bytes + relay_bytes
            }
            Content::Command(_, _) => message_bytes,
        };

        if message_bytes > format::BYTE_LIMIT {
            return Err(Error::ExceedsByteLimit {
                bytes: message_bytes,
                bytes_limit: format::BYTE_LIMIT,
            });
        }
    }

    if !is_connected {
        return Err(Error::Command(command::Error::Disconnected));
    } else if in_channel.is_some_and(|in_channel| !in_channel && !is_command) {
        return Err(Error::Command(command::Error::NotInChannel));
    }

    Ok(parsed)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    Input(Input),
    Internal(command::Internal),
    CodeFence(CodeFence),
}

impl Parsed {
    pub fn code_fence(&self) -> Option<&CodeFence> {
        match &self {
            Parsed::Input(_) | Parsed::Internal(_) => None,
            Parsed::CodeFence(code_fence) => Some(code_fence),
        }
    }

    pub fn is_message_to_buffer(&self, casemapping: isupport::CaseMap) -> bool {
        match self {
            Parsed::Input(input)
                if matches!(input.command(), Some(command::Irc::Me(..))) =>
            {
                true
            }
            Parsed::Input(_) => self.multiline_content(casemapping).is_some(),
            Parsed::Internal(_) | Parsed::CodeFence(_) => false,
        }
    }

    pub fn multiline_batch_kind(
        &self,
        casemapping: isupport::CaseMap,
    ) -> Option<MultilineBatchKind> {
        self.multiline_content(casemapping).map(|(_, kind)| kind)
    }

    pub fn multiline_content(
        &self,
        casemapping: isupport::CaseMap,
    ) -> Option<(&str, MultilineBatchKind)> {
        match self {
            Parsed::Input(input) => match &input.content {
                Content::Text(text) => {
                    Some((text.as_str(), MultilineBatchKind::PRIVMSG))
                }
                Content::Command(command, _) => match command {
                    command::Irc::Msg(command_target, text) => {
                        input.buffer.target().and_then(|buffer_target| {
                            (buffer_target.as_normalized_str()
                                == casemapping.normalize(command_target))
                            .then_some((
                                text.as_str(),
                                MultilineBatchKind::PRIVMSG,
                            ))
                        })
                    }
                    command::Irc::Notice(command_target, text) => {
                        input.buffer.target().and_then(|buffer_target| {
                            (buffer_target.as_normalized_str()
                                == casemapping.normalize(command_target))
                            .then_some((
                                text.as_str(),
                                MultilineBatchKind::NOTICE,
                            ))
                        })
                    }
                    _ => None,
                },
            },
            Parsed::Internal(_) => None,
            // Not included in batch, but should not delimit a batch
            Parsed::CodeFence(_) => Some(("", MultilineBatchKind::PRIVMSG)),
        }
    }

    pub fn warning(&self) -> Option<&command::Warning> {
        match &self {
            Self::Input(input) => input.warning(),
            Self::Internal(_) | Self::CodeFence(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Input {
    pub buffer: buffer::Upstream,
    content: Content,
}

impl Input {
    pub fn from_command(
        buffer: buffer::Upstream,
        command: command::Irc,
    ) -> Self {
        Self {
            buffer,
            content: Content::Command(command, None),
        }
    }

    pub fn command(&self) -> Option<&command::Irc> {
        match &self.content {
            Content::Text(_) => None,
            Content::Command(command, _) => Some(command),
        }
    }

    pub fn into_command(
        self,
        buffer: &buffer::Upstream,
    ) -> Option<command::Irc> {
        self.content.command(buffer)
    }

    pub fn warning(&self) -> Option<&command::Warning> {
        match &self.content {
            Content::Text(_) => None,
            Content::Command(_, warning) => warning.as_ref(),
        }
    }

    pub fn server(&self) -> &Server {
        self.buffer.as_server()
    }

    pub fn targets(
        &self,
        chantypes: &[char],
        statusmsg: &[char],
        casemapping: isupport::CaseMap,
    ) -> Option<Vec<Target>> {
        let command = self.content.command(&self.buffer)?;

        match command {
            command::Irc::Msg(targets, _)
            | command::Irc::Notice(targets, _) => Some(
                targets
                    .split(',')
                    .map(|target| {
                        Target::parse(target, chantypes, statusmsg, casemapping)
                    })
                    .collect(),
            ),
            command::Irc::Me(target, _) => Some(vec![Target::parse(
                &target,
                chantypes,
                statusmsg,
                casemapping,
            )]),
            _ => None,
        }
    }

    pub fn encoded(&self) -> Option<message::Encoded> {
        self.content.proto(&self.buffer).map(message::Encoded::from)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Content {
    Text(String),
    Command(command::Irc, Option<command::Warning>),
}

impl Content {
    fn command(&self, buffer: &buffer::Upstream) -> Option<command::Irc> {
        match self {
            Self::Text(text) => {
                let target = buffer.target()?;
                Some(command::Irc::Msg(target.to_string(), text.clone()))
            }
            Self::Command(command, _) => Some(command.clone()),
        }
    }

    fn proto(&self, buffer: &buffer::Upstream) -> Option<proto::Message> {
        self.command(buffer)
            .and_then(|command| proto::Message::try_from(command).ok())
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DraftReply {
    pub id: message::Id,
    pub time: message::Time,
    pub nick: String,
    #[serde(default = "default_true")]
    pub mention_author: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone)]
pub struct RawInput {
    pub buffer: buffer::Upstream,
    pub draft: Draft,
    pub reply: Option<DraftReply>,
}

#[derive(Debug, Clone, Default)]
pub struct Storage {
    sent: HashMap<buffer::Upstream, Vec<Draft>>,
    draft_messages: HashMap<buffer::Upstream, Draft>,
    draft_reply: HashMap<buffer::Upstream, DraftReply>,
    cursor_position: HashMap<buffer::Upstream, (usize, usize)>,
    oldest_unsaved_draft_at: Option<Instant>,
    saving: bool,
}

impl Storage {
    pub fn get<'a>(&'a self, buffer: &buffer::Upstream) -> Cache<'a> {
        Cache {
            history: self
                .sent
                .get(buffer)
                .map(Vec::as_slice)
                .unwrap_or_default(),
            draft: self.draft_messages.get(buffer),
            draft_reply: self.draft_reply.get(buffer),
            cursor_position: self.cursor_position.get(buffer),
        }
    }

    pub fn record(&mut self, buffer: &buffer::Upstream, draft: Draft) {
        if self.oldest_unsaved_draft_at.is_none() {
            self.oldest_unsaved_draft_at = Some(Instant::now());
        }

        self.draft_messages.remove(buffer);
        self.draft_reply.remove(buffer);

        let history = self.sent.entry(buffer.clone()).or_default();

        history.insert(0, draft);
        history.truncate(INPUT_HISTORY_LENGTH);
    }

    pub fn store_draft(&mut self, raw_input: RawInput) {
        if self.oldest_unsaved_draft_at.is_none() {
            self.oldest_unsaved_draft_at = Some(Instant::now());
        }

        if raw_input.draft.is_empty() {
            self.draft_messages.remove(&raw_input.buffer);
        } else {
            self.draft_messages
                .insert(raw_input.buffer.clone(), raw_input.draft);
        }
        match raw_input.reply {
            Some(reply) => {
                self.draft_reply.insert(raw_input.buffer, reply);
            }
            None => {
                self.draft_reply.remove(&raw_input.buffer);
            }
        }
    }

    pub fn tick(
        &mut self,
        now: Instant,
        config: &Config,
    ) -> Option<BoxFuture<'static, Result<usize, storage::Error>>> {
        if let Some(oldest_unsaved_draft) = self.oldest_unsaved_draft_at
            && now.duration_since(oldest_unsaved_draft) >= DRAFT_SAVE_EVERY
        {
            self.save(config)
        } else {
            None
        }
    }

    pub fn save(
        &mut self,
        config: &Config,
    ) -> Option<BoxFuture<'static, Result<usize, storage::Error>>> {
        if config.buffer.text_input.persist
            && self.oldest_unsaved_draft_at.is_some()
            && !self.saving
        {
            self.saving = true;

            self.oldest_unsaved_draft_at = None;

            let drafts = self
                .draft_messages
                .iter()
                .map(|(buffer, draft)| {
                    (
                        buffer.clone(),
                        SavedDraft {
                            draft: draft.clone(),
                            reply: self.draft_reply.get(buffer).cloned(),
                        },
                    )
                })
                .collect();

            Some(async move { save_drafts(drafts).await }.boxed())
        } else {
            None
        }
    }

    pub fn saved(&mut self) {
        self.saving = false;
    }

    pub fn load(&mut self, config: &Config) {
        if config.buffer.text_input.persist {
            match load_drafts() {
                Ok(drafts) => {
                    log::debug!("loaded input drafts: {} drafts", drafts.len());

                    for (buffer, saved) in drafts {
                        if !saved.draft.is_empty() {
                            self.draft_messages
                                .insert(buffer.clone(), saved.draft);
                        }
                        if let Some(reply) = saved.reply {
                            self.draft_reply.insert(buffer, reply);
                        }
                    }
                }
                Err(error) => {
                    log::error!("failed to load input drafts: {error}");
                }
            }
        }
    }

    pub fn clear() -> Result<(), storage::Error> {
        let path = draft_path();

        if path.exists() {
            Ok(std::fs::remove_file(path)?)
        } else {
            Ok(())
        }
    }
}

fn draft_path() -> PathBuf {
    environment::data_dir().join("drafts.json")
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct SavedDraft {
    #[serde(flatten)]
    pub draft: Draft,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<DraftReply>,
}

async fn save_drafts(
    drafts: HashMap<buffer::Upstream, SavedDraft>,
) -> Result<usize, storage::Error> {
    let path = draft_path();

    if drafts.is_empty() {
        return match tokio::fs::remove_file(path).await {
            Ok(()) => Ok(0),
            Err(error) => {
                if matches!(error.kind(), io::ErrorKind::NotFound) {
                    Ok(0)
                } else {
                    Err(error.into())
                }
            }
        };
    }

    let pairs: Vec<(buffer::Upstream, SavedDraft)> =
        drafts.into_iter().collect();

    let bytes = serde_json::to_vec(&pairs)?;

    tokio::fs::write(path, &bytes).await?;

    Ok(pairs.len())
}

fn load_drafts() -> Result<HashMap<buffer::Upstream, SavedDraft>, storage::Error>
{
    let bytes = match std::fs::read(draft_path()) {
        Ok(bytes) => bytes,
        Err(error) => {
            if matches!(error.kind(), io::ErrorKind::NotFound) {
                return Ok(HashMap::new());
            } else {
                return Err(error.into());
            }
        }
    };

    let drafts =
        serde_json::from_slice::<Vec<(buffer::Upstream, SavedDraft)>>(&bytes)?;

    Ok(drafts.into_iter().collect())
}

/// Cached values for a buffers input
#[derive(Debug, Clone, Copy)]
pub struct Cache<'a> {
    pub history: &'a [Draft],
    pub draft: Option<&'a Draft>,
    pub draft_reply: Option<&'a DraftReply>,
    pub cursor_position: Option<&'a (usize, usize)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CodeFence {
    indent: usize,
    backticks: usize,
    info: Option<String>,
}

fn parse_code_fence(input: &str) -> IResult<&str, CodeFence> {
    cut(map(
        (parse_indent, parse_backticks, parse_info),
        |(indent, backticks, info)| {
            let info = info.trim();
            CodeFence {
                indent,
                backticks,
                info: (!info.is_empty()).then(|| info.to_string()),
            }
        },
    ))
    .parse(input)
}

fn parse_indent(input: &str) -> IResult<&str, usize> {
    verify(many0_count(char(' ')), |indent: &usize| *indent <= 3).parse(input)
}

fn parse_backticks(input: &str) -> IResult<&str, usize> {
    verify(many1_count(char('`')), |backticks: &usize| *backticks >= 3)
        .parse(input)
}

fn parse_info(input: &str) -> IResult<&str, &str> {
    verify(rest, |info: &str| !info.contains('`')).parse(input)
}

fn remove_indent<'a>(
    input: &'a str,
    code_fence: &CodeFence,
) -> IResult<&'a str, &'a str> {
    map(
        (many_m_n(0, code_fence.indent, char(' ')), rest),
        |(_, unindented)| unindented,
    )
    .parse(input)
}

/// where the text of the message sent by `line` begins, as a byte offset into
/// `line`. `None` when the line sends no message text: commands other than
/// messages, and code blocks.
///
/// `code_fence` is the code block open before `line`, as given to [`parse`].
pub fn message_start(
    line: &str,
    parsed: &Result<Parsed, Error>,
    code_fence: Option<&CodeFence>,
    casemapping: isupport::CaseMap,
    config: &Config,
) -> Option<usize> {
    // inside a code block, or the fence closing one
    if code_fence.is_some() {
        return None;
    }

    // words before the message
    let command_words = match parsed {
        // can't be sent as is, so judge the line by its text
        Err(_) => 0,
        Ok(Parsed::Internal(_) | Parsed::CodeFence(_)) => return None,
        Ok(parsed @ Parsed::Input(input)) => {
            let words = match input.command() {
                None => 0,
                Some(command::Irc::Me(..)) => 1,
                Some(command::Irc::Msg(..) | command::Irc::Notice(..))
                    if parsed.multiline_content(casemapping).is_some() =>
                {
                    2
                }
                Some(_) => return None,
            };

            // an alias rewrites the line, so we can't trust the length
            if words > 0 && command::invokes_alias(line, config) {
                1
            } else {
                words
            }
        }
    };

    if command_words > 0 {
        Some(skip_words(line, command_words))
    } else if line.starts_with("//") {
        Some(1)
    } else if line.starts_with('/') {
        None
    } else {
        Some(0)
    }
}

/// the offset after the first `count` words of `line` and the whitespace
/// following them
fn skip_words(line: &str, count: usize) -> usize {
    let mut offset = 0;

    for _ in 0..count {
        let rest = &line[offset..];
        let word = rest.trim_start();
        offset += rest.len() - word.len();
        offset += word.find(char::is_whitespace).unwrap_or(word.len());
    }

    let rest = &line[offset..];
    offset + rest.len() - rest.trim_start().len()
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Error {
    #[error(
        "message exceeds maximum encoded length ({}/{} bytes)",
        bytes,
        bytes_limit
    )]
    ExceedsByteLimit { bytes: usize, bytes_limit: usize },
    #[error(transparent)]
    Command(#[from] command::Error),
}

#[cfg(test)]
mod test {
    use crate::capabilities::Capabilities;
    use crate::config::buffer::text_input::{AutoFormat, MarkdownFeatures};
    use crate::input::{CodeFence, Content, Input, Parsed, parse};
    use crate::user::Nick;
    use crate::{Config, Server, buffer, command, features, isupport, target};

    #[test]
    fn parsing() {
        let config = Config::default();
        let isupport = &isupport::DEFAULT;
        let mut capabilities = Capabilities::default();
        capabilities.acknowledge(
            [String::from("draft/multiline=max-bytes=4096,max-lines=24")]
                .into_iter(),
        );
        let features = &features::DEFAULT;

        let nick = Nick::from_str(
            "tester",
            isupport::get_casemapping_or_default(isupport),
        );
        let buffer = buffer::Upstream::Channel(
            Server {
                name: "Libera".into(),
                network: None,
            },
            target::Channel::from_str(
                "##chat",
                isupport::get_chantypes_or_default(isupport),
                isupport::get_casemapping_or_default(isupport),
            ),
        );
        let tests = [
            (
                (
                    AutoFormat::Disabled,
                    "``` no autoformat ``` _at_ **all**",
                    None,
                ),
                Ok(Parsed::Input(Input {
                    buffer: buffer.clone(),
                    content: Content::Text(String::from(
                        "``` no autoformat ``` _at_ **all**",
                    )),
                })),
            ),
            (
                (AutoFormat::Markdown, "```toml", None),
                Ok(Parsed::CodeFence(CodeFence {
                    indent: 0,
                    backticks: 3,
                    info: Some(String::from("toml")),
                })),
            ),
            (
                (
                    AutoFormat::MarkdownFeatures(MarkdownFeatures::Code),
                    "```toml",
                    None,
                ),
                Ok(Parsed::CodeFence(CodeFence {
                    indent: 0,
                    backticks: 3,
                    info: Some(String::from("toml")),
                })),
            ),
            (
                (
                    AutoFormat::Markdown,
                    "```toml",
                    Some(&CodeFence {
                        indent: 0,
                        backticks: 3,
                        info: Some(String::from("toml")),
                    }),
                ),
                Ok(Parsed::Input(Input {
                    buffer: buffer.clone(),
                    content: Content::Text(String::from("\u{11}```toml\u{11}")),
                })),
            ),
            (
                (
                    AutoFormat::Markdown,
                    "  ```",
                    Some(&CodeFence {
                        indent: 0,
                        backticks: 3,
                        info: Some(String::from("toml")),
                    }),
                ),
                Ok(Parsed::CodeFence(CodeFence {
                    indent: 2,
                    backticks: 3,
                    info: None,
                })),
            ),
            (
                (
                    AutoFormat::Markdown,
                    "`````",
                    Some(&CodeFence {
                        indent: 0,
                        backticks: 3,
                        info: Some(String::from("toml")),
                    }),
                ),
                Ok(Parsed::CodeFence(CodeFence {
                    indent: 0,
                    backticks: 5,
                    info: None,
                })),
            ),
            (
                (
                    AutoFormat::Markdown,
                    "    key_bindings = \"emacs\"",
                    Some(&CodeFence {
                        indent: 2,
                        backticks: 3,
                        info: None,
                    }),
                ),
                Ok(Parsed::Input(Input {
                    buffer: buffer.clone(),
                    content: Content::Text(String::from(
                        "\u{11}  key_bindings = \"emacs\"\u{11}",
                    )),
                })),
            ),
            (
                (
                    AutoFormat::Markdown,
                    "  key_bindings = \"emacs\"",
                    Some(&CodeFence {
                        indent: 3,
                        backticks: 3,
                        info: None,
                    }),
                ),
                Ok(Parsed::Input(Input {
                    buffer: buffer.clone(),
                    content: Content::Text(String::from(
                        "\u{11}key_bindings = \"emacs\"\u{11}",
                    )),
                })),
            ),
            (
                (
                    AutoFormat::Markdown,
                    "/me thinks in _italics_ and **bold**",
                    None,
                ),
                Ok(Parsed::Input(Input {
                    buffer: buffer.clone(),
                    content: Content::Command(
                        command::Irc::Me(
                            String::from("##chat"),
                            String::from(
                                "thinks in \u{1d}italics\u{1d} and \u{2}bold\u{2}",
                            ),
                        ),
                        None,
                    ),
                })),
            ),
        ];
        for ((auto_format, input, code_fence), expected) in tests {
            let parsed = parse(
                buffer.clone(),
                &auto_format,
                input,
                code_fence,
                Some(&nick),
                Some(true),
                true,
                isupport,
                &capabilities,
                features,
                None,
                128,
                &config,
            );

            assert_eq!(parsed, expected);
        }
    }

    #[test]
    fn message_start_finds_message_text() {
        use crate::input::{Error, message_start};

        let mut config = Config::default();
        config
            .buffer
            .commands
            .aliases
            .insert("m".into(), "/msg $channel $1-".into());

        let casemapping = isupport::CaseMap::default();
        let buffer = buffer::Upstream::Channel(
            Server {
                name: "Libera".into(),
                network: None,
            },
            target::Channel::from_str(
                "##chat",
                isupport::get_chantypes_or_default(&isupport::DEFAULT),
                casemapping,
            ),
        );

        let text = |text: &str| {
            Ok(Parsed::Input(Input {
                buffer: buffer.clone(),
                content: Content::Text(text.to_owned()),
            }))
        };
        let command = |command| {
            Ok(Parsed::Input(Input::from_command(buffer.clone(), command)))
        };
        let disconnected = Err(Error::Command(command::Error::Disconnected));
        let code_fence = CodeFence {
            indent: 0,
            backticks: 3,
            info: None,
        };

        let start = |line, parsed: &Result<Parsed, Error>, code_fence| {
            message_start(line, parsed, code_fence, casemapping, &config)
        };

        assert_eq!(start("hi bob", &text("hi bob"), None), Some(0));
        assert_eq!(start("//me bob", &text("/me bob"), None), Some(1));
        assert_eq!(
            start(
                "/me waves at bob",
                &command(command::Irc::Me(
                    "##chat".into(),
                    "waves at bob".into()
                )),
                None,
            ),
            Some(4)
        );
        assert_eq!(
            start(
                "/msg  ##chat  hi bob",
                &command(command::Irc::Msg("##chat".into(), "hi bob".into())),
                None,
            ),
            Some(14)
        );
        // an alias's arguments all may end up in the message
        assert_eq!(
            start(
                "/m hi bob",
                &command(command::Irc::Msg("##chat".into(), "hi bob".into())),
                None,
            ),
            Some(3)
        );
        // messages to other targets aren't sent from this buffer
        assert_eq!(
            start(
                "/msg ##other hi bob",
                &command(command::Irc::Msg("##other".into(), "hi bob".into())),
                None,
            ),
            None
        );
        assert_eq!(
            start(
                "/whois bob",
                &command(command::Irc::Whois(None, "bob".into())),
                None,
            ),
            None
        );
        // inside a code block
        assert_eq!(start("hi bob", &text("hi bob"), Some(&code_fence)), None);
        assert_eq!(
            start("```", &Ok(Parsed::CodeFence(code_fence.clone())), None),
            None
        );
        // lines that can't be sent are judged by their text
        assert_eq!(start("hi bob", &disconnected, None), Some(0));
        assert_eq!(start("/kick bob", &disconnected, None), None);
    }
}
