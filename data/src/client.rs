use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::collections::binary_heap::PeekMut;
use std::mem::take;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{fmt, io, iter};

use anyhow::{Context as ErrorContext, Result, anyhow, bail};
use futures::channel::mpsc;
use hashbrown::{HashMap, HashSet};
use indexmap::IndexMap;
use irc::proto::{self, Command, Tags, command, tags};
use itertools::{Either, Itertools};
use jiff::Timestamp;

pub use self::map::{ChannelState, ClientsContext, Map, State, Status};
pub use self::on_connect::on_connect;
use crate::bouncer::{self, BouncerNetwork};
use crate::buffer::BuffersContext;
use crate::capabilities::{
    Capabilities, Capability, LabeledResponseContext, MultilineBatchKind,
    MultilineLimits, chathistory_entry_server_time, multiline_concat_lines,
    multiline_encoded,
};
use crate::command::Irc;
use crate::environment::{SOURCE_WEBSITE, VERSION};
use crate::features::{Features, VersionRequest};
use crate::history::reroute::{EMPTY_REROUTE_RULES, RerouteRules};
use crate::history::{self, ReadMarker, storage};
use crate::isupport::{
    ChathistorySubcommand, MessageReference, WhoToken, find_target_limit,
    format_optional_message_reference,
};
use crate::message::{broadcast, source};
use crate::rate_limit::{TokenBucket, TokenPriority};
use crate::target::{self, Target};
use crate::time::{
    RFC3339_WITH_MILLIS, ServerTimeTracking, estimate_server_time,
};
use crate::user::{ChannelUsers, Nick};
use crate::{
    Server, User, buffer, channel_discovery, compression, config, ctcp, dcc,
    file_transfer, isupport, message, metadata, mode, reaction, redaction,
    server,
};

pub mod map;
pub mod on_connect;
pub mod who_queue;

const HIGHLIGHT_BLACKOUT_INTERVAL: Duration = Duration::from_secs(5);
const CLIENT_CHATHISTORY_LIMIT: u16 = 1000;
const CHATHISTORY_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const MODE_REQUEST_DELAY: Duration = Duration::from_millis(600);
const MODE_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const TYPING_TIMEOUT: Duration = Duration::from_secs(6);
const JOIN_TIMEOUT: Duration = Duration::from_secs(10);
// Upper bound on concurrently open IRCv3 batches. A server opens a batch with
// `BATCH +<ref>` and must close it with `BATCH -<ref>`; without a ceiling a
// malicious or buggy server could open batches without ever closing them and
// grow the `batches` map without bound. Far above any legitimate use (including
// nested multiline/chathistory batches).
const MAX_OPEN_BATCHES: usize = 1024;

#[derive(Debug, Clone)]
pub enum Destination {
    Server,
    Target(Target),
}

impl From<&buffer::Upstream> for Destination {
    fn from(buffer: &buffer::Upstream) -> Self {
        match buffer.target() {
            Some(target) => Self::Target(target),
            None => Self::Server,
        }
    }
}

impl From<buffer::Upstream> for Destination {
    fn from(buffer: buffer::Upstream) -> Self {
        match buffer.into_target() {
            Some(target) => Self::Target(target),
            None => Self::Server,
        }
    }
}

impl From<Target> for Destination {
    fn from(target: Target) -> Self {
        Self::Target(target)
    }
}

#[derive(Debug)]
pub enum Message {
    ChathistoryRequest(Server, ChathistorySubcommand),
    ChathistoryReference(ChathistoryLookup, Option<MessageReference>),
    ResendMessage(ResendLookup, Option<Box<message::Message>>),
    SendMarkread(Server, Target, ReadMarker),
}

#[derive(Debug)]
pub struct ChathistoryLookup {
    pub(crate) server: Server,
    pub(crate) target: Target,
    pub(crate) query: storage::ReferenceQuery,
    pub(crate) reference_types: Vec<isupport::MessageReferenceType>,
    pub(crate) priority: TokenPriority,
    pub(crate) token: Arc<()>,
}

#[derive(Debug)]
pub struct ResendLookup {
    pub(crate) buffer: buffer::Upstream,
    pub(crate) history_id: history::Id,
    pub(crate) time: message::Time,
    pub(crate) token: Arc<()>,
}

#[derive(Debug)]
pub enum Event {
    Message(message::MessageWithContext),
    Reaction(reaction::ReactionWithContext),
    Redaction(redaction::RedactionWithContext),
    Broadcast(broadcast::BroadcastWithContext),
    FileTransferRequest(file_transfer::ReceiveRequest),
    UpdateReadMarker(Target, ReadMarker),
    AddedIsupportParam(isupport::Parameter),
    MonitoredOnline(Vec<User>),
    MonitoredOffline(Vec<Nick>),
    OnConnect(on_connect::Stream),
    BouncerNetwork(Server, Arc<config::Server>),
    BouncerNetworksListed(Vec<Server>),
    ShowInSidebar(Target),
    AuthenticationFailed(Option<String>),
    UpdateIcon,
}

struct ChathistoryRequest {
    subcommand: ChathistorySubcommand,
    requested_at: Instant,
    autorequest: bool,
    continuation_message_reference: Option<MessageReference>,
}

#[derive(Clone, Debug)]
struct MonitoredUser {
    online: bool,
    automated: bool,
}

/// How Halloy should use a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectionRole {
    /// A normal IRC connection.
    Regular,
    /// Lists and manages a bouncer's networks.
    BouncerControl,
    /// A connection to one network on a bouncer.
    BouncerNetwork,
}

pub struct Client {
    server: Server,
    config: Arc<config::Server>,
    handle: server::Handle,
    alt_nick: Option<usize>,
    resolved_nick: Option<Nick>,
    resolved_user: Option<String>,
    resolved_host: Option<String>,
    configured_nick: Nick,
    chanmap: IndexMap<target::Channel, Channel>,
    querymap: IndexMap<target::Query, QueryState>,
    labels: HashMap<String, Context>,
    batches: HashMap<String, Batch>,
    server_time_tracking: Option<ServerTimeTracking>,
    reroute_responses_to: Option<buffer::Upstream>,
    logged_in: bool,
    away: bool,
    registration_step: RegistrationStep,
    capabilities: Capabilities,
    features: Features,
    sasl_succeeded: bool,
    pending_chathistory_requests:
        HashMap<Target, (ChathistorySubcommand, TokenPriority)>,
    chathistory_requests: HashMap<Target, ChathistoryRequest>,
    chathistory_lookups: HashMap<Target, Arc<()>>,
    resend_lookups: HashMap<(history::Kind, history::Id), Arc<()>>,
    chathistory_exhausted: HashMap<Target, bool>,
    chathistory_targets_request: Option<ChathistoryRequest>,
    notification_blackout: NotificationBlackout,
    registration_required_channels: Vec<target::Channel>,
    pending_joins: HashMap<target::Channel, Instant>,
    bouncer_network_listing: Option<Vec<Server>>,
    isupport: HashMap<isupport::Kind, isupport::Parameter>,
    who_queue: who_queue::WhoQueue,
    resolved_netid: Option<String>,
    anti_flood: Option<TokenBucket<message::Encoded>>,
    mode_requests: Vec<ModeRequest>,
    metadata_sub_requests: HashSet<String>,
    metadata_syncs: BinaryHeap<MetadataSync>,
    channel_discovery_manager: channel_discovery::Manager,
    http_client: Option<Arc<reqwest::Client>>, // Only Some if config.proxy.is_some()
    registry: metadata::ServerRegistry,
    monitored_users: HashMap<User, MonitoredUser>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").finish()
    }
}

impl Client {
    pub fn new(
        server: Server,
        config: Arc<config::Server>,
        sender: mpsc::Sender<proto::Message>,
    ) -> Self {
        // If config.proxy.is_none() then the default HTTP client will be used,
        // in that case http_client can be None
        let http_client = config.proxy.as_ref().and_then(|proxy| {
            match config::proxy::build_client(Some(proxy), None) {
                Ok(http_client) => Some(http_client),
                Err(error) => {
                    log::warn!("[{server}] Unable to build HTTP client, preview fetching and file upload disabled: {error}");

                    None
                }
            }
        });

        Self {
            server,
            handle: sender,
            resolved_nick: None,
            resolved_user: None,
            resolved_host: None,
            configured_nick: Nick::from_str(
                &config.nickname,
                isupport::CaseMap::default(),
            ),
            alt_nick: None,
            chanmap: IndexMap::default(),
            querymap: IndexMap::default(),
            labels: HashMap::new(),
            batches: HashMap::new(),
            server_time_tracking: None,
            reroute_responses_to: None,
            logged_in: false,
            away: false,
            registration_step: RegistrationStep::Start,
            capabilities: Capabilities::default(),
            features: Features::default(),
            sasl_succeeded: false,
            pending_chathistory_requests: HashMap::new(),
            chathistory_requests: HashMap::new(),
            chathistory_lookups: HashMap::new(),
            resend_lookups: HashMap::new(),
            chathistory_exhausted: HashMap::new(),
            chathistory_targets_request: None,
            notification_blackout: NotificationBlackout::Blackout(
                Instant::now(),
            ),
            registration_required_channels: vec![],
            pending_joins: HashMap::new(),
            bouncer_network_listing: None,
            isupport: HashMap::new(),
            who_queue: who_queue::WhoQueue::new(&config),
            resolved_netid: None,
            anti_flood: Some(TokenBucket::new(
                config.anti_flood.rate,
                config.anti_flood.burst,
            )),
            mode_requests: Vec::new(),
            metadata_sub_requests: HashSet::new(),
            metadata_syncs: BinaryHeap::new(),
            http_client: http_client.map(Arc::new),
            config,
            channel_discovery_manager: channel_discovery::Manager::new(),
            registry: metadata::ServerRegistry::new(),
            monitored_users: HashMap::new(),
        }
    }

    fn connection_role(&self) -> ConnectionRole {
        if !self.capabilities.acknowledged(Capability::BouncerNetworks) {
            ConnectionRole::Regular
        } else if self.server.bouncer_netid().is_some()
            || self.resolved_netid.is_some()
        {
            ConnectionRole::BouncerNetwork
        } else {
            ConnectionRole::BouncerControl
        }
    }

    pub fn connect(&mut self) -> Result<()> {
        // Begin registration
        self.handle.try_send(command!("CAP", "LS", "302"))?;

        // Identify
        let nick = &self.config.nickname;
        let user = self.config.username.as_ref().unwrap_or(nick);
        let real = self.config.realname.as_ref().unwrap_or(nick);

        if let Some(pass) = self.config.password.as_ref() {
            self.handle.try_send(command!("PASS", pass))?;
        }
        self.handle.try_send(command!("NICK", nick))?;
        self.handle.try_send(command!("USER", user, real))?;
        self.registration_step = RegistrationStep::List;
        Ok(())
    }

    pub fn update_config(
        &mut self,
        config: Arc<config::Server>,
        from_modal: bool,
    ) -> Vec<Event> {
        if self.registration_step == RegistrationStep::Complete {
            let requested =
                if config.do_not_request != self.config.do_not_request {
                    self.capabilities.create_update_requested(&config)
                } else {
                    vec![]
                };

            if !requested.is_empty() {
                for message in group_capability_requests(&requested) {
                    let _ = self.handle.try_send(message);
                }
            }

            if self.connection_role() == ConnectionRole::BouncerControl
                && config.reenables_bouncer_network(&self.config)
            {
                let _ =
                    self.handle.try_send(command!("BOUNCER", "LISTNETWORKS"));
            }

            if config.nickname != self.config.nickname {
                self.send(
                    None,
                    command!("NICK", &config.nickname).into(),
                    TokenPriority::High,
                );
            }

            // TODO: allow from_modal when modal matching to bouncer networks is added.
            if !self.capabilities.acknowledged(Capability::BouncerNetworks)
                || config.do_not_request.contains(&Capability::BouncerNetworks)
            {
                self.join(
                    &config
                        .channels
                        .iter()
                        .filter_map(|channel| {
                            target::Channel::parse(
                                &channel.name,
                                self.chantypes(),
                                self.statusmsg(),
                                self.casemapping(),
                            )
                            .ok()
                        })
                        .filter(|channel| !self.chanmap.contains_key(channel))
                        .collect::<Vec<_>>(),
                );
            }

            if !config.monitor.is_empty()
                && config.monitor != self.config.monitor
            {
                if let Some(isupport::Parameter::MONITOR(monitor_limit)) =
                    self.isupport.get(&isupport::Kind::MONITOR)
                {
                    let casemapping = self.casemapping();
                    let prefix =
                        isupport::get_prefix_or_default(&self.isupport);

                    let remove_monitors = self
                        .config
                        .monitor
                        .iter()
                        .filter_map(|existing_monitor| {
                            let user = User::parse_or_force(
                                existing_monitor,
                                casemapping,
                                prefix,
                            );
                            if !config.monitor.contains(existing_monitor)
                                && self.is_monitored_user_manual(&user)
                            {
                                Some(user)
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>();

                    for user in &remove_monitors {
                        self.monitored_users.remove(user);
                    }

                    let add_monitors = config
                        .monitor
                        .iter()
                        .filter_map(|monitor| {
                            let user = User::parse_or_force(
                                monitor,
                                casemapping,
                                prefix,
                            );
                            if let Some(monitored_user) =
                                self.monitored_users.get_mut(&user)
                            {
                                monitored_user.automated = false;
                                None
                            } else {
                                Some(user)
                            }
                        })
                        .collect::<Vec<_>>();

                    let monitor_target_limit =
                        find_target_limit(&self.isupport, "MONITOR");

                    let add_monitors = add_monitors
                        .into_iter()
                        .map(|user| user.as_str().to_owned())
                        .collect::<Vec<_>>();

                    let mut messages = group_add_monitors(
                        &add_monitors,
                        *monitor_limit,
                        monitor_target_limit,
                        &self.server,
                        self.monitored_users.len(),
                    )
                    .map(Into::into)
                    .collect::<Vec<message::Encoded>>();

                    let remove_monitors = remove_monitors
                        .into_iter()
                        .map(|user| user.as_str().to_owned())
                        .collect::<Vec<_>>();

                    messages.extend(
                        group_remove_monitors(
                            &remove_monitors,
                            monitor_target_limit,
                        )
                        .map(Into::into)
                        .collect::<Vec<message::Encoded>>(),
                    );

                    for message in messages {
                        self.send(None, message, TokenPriority::High);
                    }
                } else {
                    log::warn!(
                        "[{}] Monitor list configured for, but is not supported by the server",
                        self.server,
                    );
                }
            }

            if config.metadata != self.config.metadata {
                if self.capabilities.acknowledged(Capability::Metadata)
                    && !config
                        .do_not_request
                        .contains(&Capability::BouncerNetworks)
                {
                    self.send(
                        None,
                        command!(
                            "METADATA",
                            self.nickname().to_string(),
                            "CLEAR"
                        )
                        .into(),
                        TokenPriority::High,
                    );

                    for (key, value) in config.metadata.iter() {
                        self.send(
                            None,
                            command!(
                                "METADATA",
                                self.nickname().to_string(),
                                "SET",
                                key.to_str(),
                                value
                            )
                            .into(),
                            TokenPriority::High,
                        );
                    }
                } else {
                    log::warn!(
                        "[{}] Metadata configured for, but is not supported by the server",
                        self.server,
                    );
                }
            }
        }

        let mut events = config
            .queries
            .iter()
            .filter_map(|query| {
                target::Query::parse(
                    &query.name,
                    self.chantypes(),
                    self.statusmsg(),
                    self.casemapping(),
                )
                .ok()
                .map(|query| Event::ShowInSidebar(Target::Query(query)))
            })
            .collect::<Vec<_>>();

        if from_modal {
            return events;
        }

        if self.config.order_channels_by != config.order_channels_by
            || self.config.channels != config.channels
        {
            let casemapping = self.casemapping();
            let chantypes = self.chantypes().to_vec();
            self.chanmap.sort_by(|c1, _, c2, _| {
                compare_channels(
                    &config,
                    &chantypes,
                    casemapping,
                    c1.as_normalized_str(),
                    c2.as_normalized_str(),
                )
            });
        }

        if self.config.icon != config.icon {
            events.push(Event::UpdateIcon);
        }

        self.who_queue.update(
            &self.capabilities,
            &self.isupport,
            &config,
            self.chanmap.keys(),
        );

        self.config = config;

        events
    }

    pub fn registration_complete(&self) -> bool {
        matches!(self.registration_step, RegistrationStep::Complete)
    }

    fn quit(&mut self, reason: Option<String>) {
        self.who_queue.clear();

        if let Err(e) = if let Some(reason) = reason {
            self.handle.try_send(command!("QUIT", reason))
        } else {
            self.handle.try_send(command!("QUIT"))
        } {
            log::warn!("[{}] Error sending quit: {e}", self.server);
        }
    }

    fn join(&mut self, channels: &[target::Channel]) {
        let keys = HashMap::new();

        let messages = group_joins(
            channels,
            &keys,
            find_target_limit(&self.isupport, "JOIN"),
        )
        .map(Into::into)
        .collect::<Vec<message::Encoded>>();

        for message in messages {
            self.send(None, message, TokenPriority::High);
        }
    }

    fn track_pending_joins(&mut self, channels: &str) {
        for channel in channels.split(',') {
            if let Ok(channel) = target::Channel::parse(
                channel,
                self.chantypes(),
                self.statusmsg(),
                self.casemapping(),
            ) && !self.chanmap.contains_key(&channel)
            {
                self.pending_joins.insert(channel, Instant::now());
            }
        }
    }

    fn resolve_failed_join(&mut self, command: &Command) {
        let (code, args) = match command {
            Command::Numeric(numeric, args) => (*numeric as u16, args),
            Command::Unknown(tag, args) => {
                let Ok(code) = tag.parse::<u16>() else {
                    return;
                };

                (code, args)
            }
            Command::FAIL(command, _, context, _) if command == "JOIN" => {
                if let Some(channel) =
                    context.as_ref().and_then(|context| context.first())
                    && let Ok(channel) = target::Channel::parse(
                        channel,
                        self.chantypes(),
                        self.statusmsg(),
                        self.casemapping(),
                    )
                {
                    self.pending_joins.remove(&channel);
                }

                return;
            }
            _ => return,
        };

        // modern.ircdocs.horse lists 403, 405, 471 and 473-476 as numerics
        // returned for join, but they be refused by "other (depending on server
        // software)" reasons, so any error range counts as the join failed. if
        // this guess was wrong the timeout will eventually fix these, but
        // something to watch out for.
        if (400..600).contains(&code)
            && let Some(channel) = args.get(1)
            && let Ok(channel) = target::Channel::parse(
                channel,
                self.chantypes(),
                self.statusmsg(),
                self.casemapping(),
            )
        {
            self.pending_joins.remove(&channel);
        }
    }

    fn start_reroute(&self, command: &Command) -> bool {
        use Command::*;

        if let MODE(target, _, _) = command {
            !self.is_channel(target)
        } else {
            matches!(command, WHO(..) | WHOIS(..) | WHOWAS(..) | INVITE(..))
        }
    }

    fn stop_reroute(&self, message: &message::Encoded) -> bool {
        use command::Numeric::*;

        match &message.command {
            Command::INVITE(..) => message
                .user(self.casemapping())
                .is_some_and(|user| user.nickname() == self.nickname()),
            Command::Numeric(RPL_ENDOFWHO, args) => {
                let mask = args.get(1).cloned().unwrap_or_default();

                if let Ok(target_channel) = target::Channel::parse(
                    &mask,
                    self.chantypes(),
                    self.statusmsg(),
                    self.casemapping(),
                ) {
                    self.who_queue.is_user_who_request(&target_channel)
                } else if mask == "*" {
                    // Some servers respond with the mask * instead of the
                    // requested channel name when rate-limiting WHO requests.
                    // If there are any outstanding user WHO requests then
                    // rerouting should be stopped.
                    self.who_queue.any_user_who_request()
                } else {
                    let target_channel = target::Channel::from_str(
                        &mask,
                        self.chantypes(),
                        self.casemapping(),
                    );

                    self.who_queue.is_user_who_request(&target_channel)
                }
            }
            _ => matches!(
                &message.command,
                Command::Numeric(
                    RPL_ENDOFWHOIS
                        | RPL_ENDOFWHOWAS
                        | ERR_NOSUCHNICK
                        | ERR_NOSUCHSERVER
                        | ERR_NONICKNAMEGIVEN
                        | ERR_WASNOSUCHNICK
                        | ERR_NEEDMOREPARAMS
                        | ERR_USERSDONTMATCH
                        | RPL_UMODEIS
                        | ERR_UMODEUNKNOWNFLAG
                        | RPL_INVITING
                        | ERR_NOSUCHCHANNEL
                        | ERR_NOTONCHANNEL
                        | ERR_CHANOPRIVSNEEDED
                        | ERR_USERONCHANNEL,
                    _
                )
            ),
        }
    }

    fn set_labeled_response_context(
        &mut self,
        buffer: Option<&buffer::Upstream>,
        message: &mut message::Encoded,
    ) -> Option<LabeledResponseContext> {
        buffer.and_then(|buffer| {
            if self.capabilities.acknowledged(Capability::LabeledResponse) {
                let label = generate_label();

                let context = Context::new(
                    message,
                    buffer.clone(),
                    Some(&label),
                    self.server_time_tracking.as_mut(),
                );

                let labeled_response_context =
                    context.labeled_response_context().cloned();

                self.labels.insert(label.clone(), context);

                // IRC: Encode tags
                message.tags.insert("label".to_string(), label);

                labeled_response_context
            } else {
                self.reroute_responses_to = self
                    .start_reroute(&message.command)
                    .then(|| buffer.clone());

                None
            }
        })
    }

    fn send(
        &mut self,
        buffer: Option<&buffer::Upstream>,
        mut message: message::Encoded,
        priority: TokenPriority,
    ) -> Option<LabeledResponseContext> {
        let labeled_response_context =
            self.set_labeled_response_context(buffer, &mut message);

        let mut restore_automated_monitored_users: Vec<String> = vec![];

        if let Command::JOIN(channels, _) = &message.command {
            self.track_pending_joins(channels);
        }

        self.apply_mentions_policy(&mut message);

        if matches!(priority, TokenPriority::User) {
            match &message.command {
                Command::LIST(..) => {
                    self.channel_discovery_manager.status = Some(
                        channel_discovery::Status::Requested(Timestamp::now()),
                    );
                }
                Command::WHO(..) => {
                    let params = message.command.clone().parameters();

                    if let Some(mask) = params.first() {
                        let channel = if let Ok(channel) =
                            target::Channel::parse(
                                mask,
                                self.chantypes(),
                                self.statusmsg(),
                                self.casemapping(),
                            ) {
                            Some(channel)
                        } else if mask == "*" {
                            Some(target::Channel::from_str(
                                mask,
                                self.chantypes(),
                                self.casemapping(),
                            ))
                        } else {
                            None
                        };

                        if let Some(channel) = channel {
                            let token = params.get(2).and_then(|token| {
                                token.parse::<WhoToken>().ok()
                            });

                            self.who_queue
                                .user_requested_who_poll(channel, token);
                        }
                    }
                }
                Command::MONITOR(subcommand, targets) => {
                    match (targets, subcommand.as_str()) {
                        (Some(targets), "+") => {
                            let casemapping = self.casemapping();
                            let prefix =
                                isupport::get_prefix_or_default(&self.isupport);

                            for target in targets.split(",") {
                                self.monitored_users
                                    .entry(User::parse_or_force(
                                        target,
                                        casemapping,
                                        prefix,
                                    ))
                                    .and_modify(|monitored_user| {
                                        monitored_user.automated = false;
                                    })
                                    .or_insert_with(|| MonitoredUser {
                                        online: false,
                                        automated: false,
                                    });
                            }
                        }
                        (Some(targets), "-") => {
                            let casemapping = self.casemapping();
                            let prefix =
                                isupport::get_prefix_or_default(&self.isupport);

                            for target in
                                targets.split(',').filter(|s| !s.is_empty())
                            {
                                self.monitored_users.remove(
                                    &User::parse_or_force(
                                        target,
                                        casemapping,
                                        prefix,
                                    ),
                                );
                            }
                        }
                        (_, "C" | "c") => {
                            self.monitored_users.retain(
                                |user, monitored_user| {
                                    if monitored_user.automated {
                                        restore_automated_monitored_users.push(
                                            user.as_normalized_str().to_owned(),
                                        );
                                        true
                                    } else {
                                        false
                                    }
                                },
                            );
                        }
                        _ => (),
                    }
                }
                _ => (),
            }
        }

        if let Some(ref mut anti_flood) = self.anti_flood {
            anti_flood.add_token(message, priority);
        } else if let Err(e) = self.handle.try_send(message.into()) {
            log::warn!("[{}] Error sending message: {e}", self.server);
        }

        if !restore_automated_monitored_users.is_empty()
            && let Some(isupport::Parameter::MONITOR(monitor_limit)) =
                self.isupport.get(&isupport::Kind::MONITOR)
        {
            let messages = group_add_monitors(
                &restore_automated_monitored_users,
                *monitor_limit,
                find_target_limit(&self.isupport, "MONITOR"),
                &self.server,
                0,
            );
            for message in messages {
                if let Some(ref mut anti_flood) = self.anti_flood {
                    anti_flood.add_token(message.into(), TokenPriority::Low);
                } else if let Err(e) = self.handle.try_send(message) {
                    log::warn!("[{}] Error sending message: {e}", self.server);
                }
            }
        }

        labeled_response_context
    }

    fn send_from_buffer(
        &mut self,
        buffer: &buffer::Upstream,
        command: Irc,
        tags: message::ClientTags<'_>,
        reroute_rules: Option<&RerouteRules>,
        priority: TokenPriority,
    ) -> Vec<storage::Update> {
        let Ok(mut message_to_send) =
            message::Encoded::try_from(command.clone())
        else {
            log::warn!(
                "[{}] attempting to send IRC command that cannot be encoded: {command:?}",
                self.server
            );

            return vec![];
        };

        message_to_send.set_client_tags(tags);

        let labeled_response_context =
            self.send(Some(buffer), message_to_send, priority);

        match command {
            Irc::Msg(_, _) | Irc::Notice(_, _) | Irc::Me(_, _) => self
                .convert_command_to_messages(
                    buffer,
                    &command,
                    // render the same as the echo will be
                    self.can_send_mentions().then_some(tags.mentions),
                    reroute_rules,
                    labeled_response_context.as_ref(),
                )
                .into_iter()
                .map(|mut message| {
                    message.reply_to = tags.reply_to.cloned();
                    if self.can_send_mentions() {
                        message.mentions = tags.mentions.to_vec();
                    }

                    storage::Update::Message(
                        Some(self.server.clone()),
                        message::MessageWithContext {
                            inner: message,
                            highlight: None,
                            historical: false,
                            labeled_response_context: None,
                            notification_allowed: false,
                        }
                        .with_labeled_response_context(
                            labeled_response_context.clone(),
                        ),
                    )
                })
                .collect(),
            Irc::React { .. } | Irc::Unreact { .. } => {
                if !self.capabilities.acknowledged(Capability::EchoMessage)
                    && let Some(target) = buffer.target()
                    && let Some((reaction, msgid)) =
                        self.convert_command_to_reaction(command)
                {
                    vec![storage::Update::Reaction(
                        self.server.clone(),
                        reaction::ReactionWithContext {
                            inner: reaction,
                            target,
                            in_reply_to: msgid,
                            // TODO: Confirm delivery of reactions, and allow to
                            // re-send when failed (or simply remove?).  When
                            // complete, the Capability::EchoMessage check above
                            // can be removed.
                            direction: message::Direction::Sent {
                                command: None,
                                at: Some(Timestamp::now()),
                            },
                            labeled_response_context: None,
                            historical: false,
                            notification_allowed: false,
                        }
                        .with_labeled_response_context(
                            labeled_response_context,
                        ),
                    )]
                } else {
                    vec![]
                }
            }
            _ => vec![],
        }
    }

    fn send_multiline_batch_from_buffer(
        &mut self,
        buffer: &buffer::Upstream,
        commands: Vec<Irc>,
        tags: message::ClientTags<'_>,
        reroute_rules: &RerouteRules,
        priority: TokenPriority,
    ) -> Option<storage::Update> {
        let mut messages_to_send = commands
            .iter()
            .filter_map(|command| {
                message::Encoded::try_from(command.clone()).ok()
            })
            .collect::<Vec<_>>();

        if messages_to_send.is_empty() {
            log::warn!(
                "[{}] attempting to send IRC multiline message that cannot be encoded: {commands:?}",
                self.server
            );

            return None;
        }

        if self.multiline_limits().is_some()
            && let Some(batch_kind) =
                messages_to_send.first().and_then(|message| {
                    match message.command {
                        Command::PRIVMSG(_, _) => {
                            Some(MultilineBatchKind::PRIVMSG)
                        }
                        Command::NOTICE(_, _) => {
                            Some(MultilineBatchKind::NOTICE)
                        }
                        _ => None,
                    }
                })
            && let Some(target) = buffer.target().as_ref()
        {
            let reference_tag = generate_batch_reference_tag();

            let mut opening_batch: message::Encoded = command!(
                "BATCH",
                format!("+{reference_tag}"),
                "draft/multiline",
                target.as_str()
            )
            .into();

            opening_batch.set_client_tags(tags);
            self.apply_mentions_policy(&mut opening_batch);

            let labeled_response_context = self
                .set_labeled_response_context(Some(buffer), &mut opening_batch);

            // Overwrite any existing tags, since messages in the batch can only
            // have draft/multiline-concat and batch tags
            for message in messages_to_send.iter_mut() {
                message.tags = tags![ "batch" => reference_tag.clone() ];
            }

            let closing_batch: message::Encoded =
                command!("BATCH", format!("-{reference_tag}")).into();

            let multiline_concat_bytes = MultilineLimits::concat_bytes(
                self.relay_bytes(),
                batch_kind,
                target.as_str(),
            );

            let messages_to_send = iter::once(opening_batch)
                .chain(messages_to_send.into_iter().flat_map(|message| {
                    match &message.command {
                        Command::PRIVMSG(_, text)
                        | Command::NOTICE(_, text) => {
                            let lines = text
                                .lines()
                                .map(|line| {
                                    multiline_concat_lines(
                                        multiline_concat_bytes,
                                        line,
                                    )
                                })
                                .collect::<Vec<_>>();

                            if lines.iter().fold(
                                0,
                                |message_count, concat_lines| {
                                    message_count + concat_lines.len()
                                },
                            ) < 2
                            {
                                vec![message]
                            } else {
                                lines
                                    .into_iter()
                                    .flat_map(|line| {
                                        let mut concat_lines = line
                                            .into_iter()
                                            .map(|text| {
                                                multiline_encoded(
                                                    None,
                                                    batch_kind,
                                                    target,
                                                    text,
                                                    message.tags.clone(),
                                                )
                                            })
                                            .collect::<Vec<_>>();

                                        for concat_line in
                                            concat_lines.iter_mut().skip(1)
                                        {
                                            concat_line.tags.insert(
                                                "draft/multiline-concat"
                                                    .to_string(),
                                                String::new(),
                                            );
                                        }

                                        concat_lines
                                    })
                                    .collect()
                            }
                        }
                        _ => vec![],
                    }
                }))
                .chain(iter::once(closing_batch))
                .collect::<Vec<message::Encoded>>();

            if let Some(ref mut anti_flood) = self.anti_flood {
                for message in messages_to_send {
                    anti_flood.add_token(message, priority);
                }
            } else {
                for message in messages_to_send {
                    if let Err(e) = self.handle.try_send(message.into()) {
                        log::warn!(
                            "[{}] Error sending message: {e}",
                            self.server
                        );
                    }
                }
            }

            commands
                .iter()
                .flat_map(|command| {
                    self.convert_command_to_messages(
                        buffer,
                        command,
                        // render the same as the echo will be
                        self.can_send_mentions().then_some(tags.mentions),
                        Some(reroute_rules),
                        labeled_response_context.as_ref(),
                    )
                })
                .reduce(|mut batch_message, message| {
                    match (&mut batch_message.content, message.content) {
                        (
                            message::Content::Plain(batch_text),
                            message::Content::Plain(message_text),
                        ) => {
                            batch_text.push('\n');
                            batch_text.push_str(message_text.as_str());
                        }
                        (
                            message::Content::Plain(batch_text),
                            message::Content::Fragments(message_fragments),
                        ) => {
                            batch_text.push('\n');
                            let mut fragments = vec![message::Fragment::Text(
                                batch_text.to_string(),
                            )];
                            fragments.extend(message_fragments);

                            batch_message.content =
                                message::Content::Fragments(fragments);
                        }
                        (
                            message::Content::Fragments(batch_fragments),
                            message::Content::Plain(message_text),
                        ) => {
                            batch_fragments.push(message::Fragment::Text(
                                format!("\n{message_text}"),
                            ));
                        }
                        (
                            message::Content::Fragments(batch_fragments),
                            message::Content::Fragments(message_fragments),
                        ) => {
                            batch_fragments.push(message::Fragment::Text(
                                "\n".to_string(),
                            ));
                            batch_fragments.extend(message_fragments);
                        }
                        (message::Content::Log(_), _)
                        | (_, message::Content::Log(_)) => (),
                    }

                    match (
                        batch_message.as_command_mut(),
                        message.direction.as_command(),
                    ) {
                        (
                            Some(Irc::Msg(_, batch_text)),
                            Some(Irc::Msg(_, text)),
                        )
                        | (
                            Some(Irc::Notice(_, batch_text)),
                            Some(Irc::Notice(_, text)),
                        ) => {
                            batch_text.push('\n');
                            batch_text.push_str(text.as_str());
                        }
                        _ => (),
                    }

                    batch_message
                })
                .map(|mut message| {
                    message.reply_to = tags.reply_to.cloned();
                    if self.can_send_mentions() {
                        message.mentions = tags.mentions.to_vec();
                    }

                    storage::Update::Message(
                        Some(self.server.clone()),
                        message::MessageWithContext {
                            inner: message,
                            highlight: None,
                            historical: false,
                            labeled_response_context: None,
                            notification_allowed: false,
                        }
                        .with_labeled_response_context(
                            labeled_response_context,
                        ),
                    )
                })
        } else {
            log::warn!(
                "[{}] unable to send messages as IRCv3 draft/multiline batch; capability not supported: {messages_to_send:?}",
                self.server
            );

            None
        }
    }

    fn begin_resend_lookup(
        &mut self,
        buffer: buffer::Upstream,
        history_id: history::Id,
        time: message::Time,
    ) -> Option<ResendLookup> {
        let key = (history::Kind::from(buffer.clone()), history_id);
        let hashbrown::hash_map::Entry::Vacant(entry) =
            self.resend_lookups.entry(key)
        else {
            return None;
        };
        let token = Arc::new(());
        entry.insert(token.clone());
        Some(ResendLookup {
            buffer,
            history_id,
            time,
            token,
        })
    }

    fn resend_message_ready(
        &mut self,
        lookup: ResendLookup,
        message: Option<message::Message>,
        reroute_rules: &RerouteRules,
    ) -> Vec<storage::Update> {
        let kind = history::Kind::from(lookup.buffer.clone());
        let key = (kind.clone(), lookup.history_id);
        if !self
            .resend_lookups
            .get(&key)
            .is_some_and(|token| Arc::ptr_eq(token, &lookup.token))
        {
            return vec![];
        }
        self.resend_lookups.remove(&key);
        let Some(message) = message else {
            return vec![];
        };
        if message.history_id != lookup.history_id
            || message.time != lookup.time
        {
            return vec![];
        }
        let Some(storage_update) = self.resend_privmsg_or_notice(
            &lookup.buffer,
            &message,
            reroute_rules,
            TokenPriority::User,
        ) else {
            return vec![];
        };
        vec![
            storage::Update::Remove(kind, lookup.history_id, lookup.time),
            storage_update,
        ]
    }

    fn resend_privmsg_or_notice(
        &mut self,
        buffer: &buffer::Upstream,
        message: &message::Message,
        reroute_rules: &RerouteRules,
        priority: TokenPriority,
    ) -> Option<storage::Update> {
        message.as_command().and_then(|command| {
            let multiline = if let Some((target, text, batch_kind)) =
                match &command {
                    Irc::Msg(target, text) => {
                        Some((target, text, MultilineBatchKind::PRIVMSG))
                    }
                    Irc::Notice(target, text) => {
                        Some((target, text, MultilineBatchKind::NOTICE))
                    }
                    _ => None,
                } {
                if text.lines().count() > 1 {
                    true
                } else if self.multiline_limits().is_some() {
                    let multiline_concat_bytes = MultilineLimits::concat_bytes(
                        self.relay_bytes(),
                        batch_kind,
                        target,
                    );

                    multiline_concat_lines(multiline_concat_bytes, text).len()
                        > 1
                } else {
                    false
                }
            } else {
                false
            };

            let tags = message::ClientTags {
                reply_to: message.reply_to.as_ref(),
                mentions: &message.mentions,
            };

            if multiline {
                self.send_multiline_batch_from_buffer(
                    buffer,
                    vec![command.clone()],
                    tags,
                    reroute_rules,
                    priority,
                )
            } else {
                // The command stored with each sent message is expected to
                // correspond to a single message (i.e. it is not a multi-target
                // command; if the original command was multi-target, then it
                // was split into single-target commands).
                self.send_from_buffer(
                    buffer,
                    command.clone(),
                    tags,
                    Some(reroute_rules),
                    priority,
                )
                .into_iter()
                .next()
            }
        })
    }

    fn convert_command_to_messages(
        &mut self,
        buffer: &buffer::Upstream,
        command: &Irc,
        mentions: Option<&[Nick]>,
        reroute_rules: Option<&RerouteRules>,
        labeled_response_context: Option<&LabeledResponseContext>,
    ) -> Vec<message::Message> {
        let mut user = self.nickname().to_owned().into();

        let channel_users = match buffer {
            buffer::Upstream::Channel(_, channel) => {
                self.chanmap.get(channel).map(|chanimpl| &chanimpl.users)
            }
            _ => None,
        };

        if let Some(channel_users) = channel_users {
            user = channel_users.resolve(&user).cloned().unwrap_or(user);
        }

        if reroute_rules.is_none() {
            log::warn!(
                "[{}] Missing reroute rules when converting IRC command to messages",
                self.server
            );
        }

        let reroute_rules = reroute_rules.unwrap_or(&EMPTY_REROUTE_RULES);

        let time = labeled_response_context.map_or_else(
            || {
                message::Time::client(estimate_server_time(
                    self.server_time_tracking.as_mut(),
                ))
            },
            |labeled_response_context| labeled_response_context.time,
        );

        command
            .messages(
                &user,
                channel_users,
                mentions,
                &self.server,
                self.chantypes(),
                self.statusmsg(),
                self.casemapping(),
                self.capabilities.acknowledged(Capability::EchoMessage),
                reroute_rules,
                Some(buffer),
                time,
            )
            .unwrap_or_default()
    }

    fn convert_command_to_reaction(
        &mut self,
        command: Irc,
    ) -> Option<(reaction::Reaction, Arc<str>)> {
        let time = message::Time::client(estimate_server_time(
            self.server_time_tracking.as_mut(),
        ));

        match command {
            Irc::React { text, msgid, .. } => Some((
                reaction::Reaction {
                    sender: self.nickname().to_owned(),
                    text: text.into_owned(),
                    unreact: false,
                    id: None,
                    time,
                },
                msgid,
            )),
            Irc::Unreact { text, msgid, .. } => Some((
                reaction::Reaction {
                    sender: self.nickname().to_owned(),
                    text: text.into_owned(),
                    unreact: true,
                    id: None,
                    time,
                },
                msgid,
            )),
            _ => None,
        }
    }

    fn receive(
        &mut self,
        message: message::Encoded,
        storage: &mut storage::Manager,
        buffers_context: &dyn BuffersContext,
        config: &config::Config,
    ) -> Result<Vec<Event>> {
        log::trace!("[{}] Message received => {:?}", self.server, *message);

        let stop_reroute = self.stop_reroute(&message);

        let events =
            self.handle(message, None, storage, buffers_context, config)?;

        for event in events.iter() {
            let server_time = match event {
                Event::Message(message) if !message.historical => {
                    message.server_time()
                }
                Event::Reaction(reaction) if !reaction.historical => {
                    reaction.server_time()
                }
                Event::Redaction(redaction) if !redaction.historical => {
                    redaction.server_time()
                }
                Event::Broadcast(broadcast) => broadcast.server_time(),
                _ => None,
            };

            if let Some(server_time) = server_time {
                if let Some(server_time_tracking) =
                    self.server_time_tracking.as_mut()
                {
                    server_time_tracking.update(server_time);
                } else {
                    self.server_time_tracking =
                        Some(ServerTimeTracking::new(server_time));
                }
            }
        }

        if stop_reroute {
            self.reroute_responses_to = None;
        }

        Ok(events)
    }

    fn handle(
        &mut self,
        mut message: message::Encoded,
        parent_context: Option<Context>,
        storage: &mut storage::Manager,
        buffers_context: &dyn BuffersContext,
        config: &config::Config,
    ) -> Result<Vec<Event>> {
        use irc::proto::command::Numeric::*;

        let label_tag = message.tags.remove("label");

        let batch_tag = message.tags.remove("batch");

        let context = parent_context.or_else(|| {
            label_tag
                .as_ref()
                // Remove context associated to label if we get resp for it
                .and_then(|label| self.labels.remove(label))
                // Otherwise if we're in a batch, get its context
                .or_else(|| {
                    batch_tag.as_ref().and_then(|batch| {
                        self.batches
                            .get(batch)
                            .and_then(|batch| batch.context.clone())
                    })
                })
        });

        macro_rules! ok {
            ($option:expr) => {
                $option.ok_or_else(|| {
                    anyhow!(
                        "[{}] Malformed command: {:?}",
                        self.server,
                        message.command
                    )
                })?
            };
        }

        macro_rules! context {
            ($result:expr) => {
                $result.with_context(|| {
                    anyhow!(
                        "[{}] Malformed command: {:?}",
                        self.server,
                        message.command
                    )
                })?
            };
        }

        if !self.pending_joins.is_empty() {
            self.resolve_failed_join(&message.command);
        }

        match &message.command {
            Command::BATCH(batch, params) => {
                let mut chars = batch.chars();
                let symbol = ok!(chars.next());
                let reference = chars.collect::<String>();

                let events = match symbol {
                    '+' => self.handle_batch_start(
                        &message,
                        batch_tag,
                        label_tag,
                        reference,
                        params,
                        context,
                        storage,
                        buffers_context,
                        config,
                    ),
                    '-' => self.handle_batch_end(
                        batch_tag.as_deref(),
                        &reference,
                        storage,
                        buffers_context,
                        config,
                    ),
                    _ => {
                        log::debug!(
                            "[{}] unrecognized BATCH reference-tag prefix {symbol}",
                            self.server
                        );

                        Ok(vec![])
                    }
                };

                return events;
            }
            _ if batch_tag.is_some() => {
                if let Some(batch_tag) = batch_tag.as_ref() {
                    let is_chathistory_context =
                        message.tags.contains_key("draft/chathistory-context");

                    let events = match self
                        .batches
                        .get(batch_tag)
                        .and_then(|batch| batch.kind.as_ref())
                    {
                        Some(BatchKind::ChathistoryTarget(target)) => self
                            .handle_chathistory(
                                message,
                                target.clone(),
                                storage,
                                buffers_context,
                                config,
                            ),
                        Some(BatchKind::Multiline(_, _, _, _, _)) => {
                            self.handle_multiline(message, batch_tag);
                            vec![]
                        }
                        Some(BatchKind::ChathistoryTargets)
                        | Some(BatchKind::LabeledResponse)
                        | Some(BatchKind::BouncerNetworks)
                        | None => self.handle(
                            message,
                            context,
                            storage,
                            buffers_context,
                            config,
                        )?,
                        Some(BatchKind::ZncPlayback(target)) => self
                            .handle_znc_playback(
                                message,
                                target.clone(),
                                storage,
                                buffers_context,
                                config,
                            ),
                    };

                    if let Some(batch) = self.batches.get_mut(batch_tag) {
                        batch.last_updated_at = Instant::now();

                        if !is_chathistory_context {
                            batch.size += 1;
                        }

                        batch.events.extend(events);

                        return Ok(vec![]);
                    } else {
                        return Ok(events);
                    }
                }
            }
            _ if is_reaction(&message) => {
                return Ok(self
                    .process_reaction(message, config)
                    .map(|reaction_with_context| {
                        reaction_with_context.with_labeled_response_context(
                            context.and_then(Into::into),
                        )
                    })
                    .into_iter()
                    .map(Event::Reaction)
                    .collect());
            }
            _ if matches!(message.command, Command::REDACT(_, _, _)) => {
                return Ok(self
                    .process_redaction(message)
                    .into_iter()
                    .map(Event::Redaction)
                    .collect());
            }
            // Reroute whois, whowas, mode, and invite responses
            Command::Numeric(
                RPL_WHOISCERTFP | RPL_WHOISREGNICK | RPL_WHOISUSER
                | RPL_WHOISSERVER | RPL_WHOISOPERATOR | RPL_WHOISIDLE
                | RPL_WHOISCHANNELS | RPL_WHOISSPECIAL | RPL_WHOISACCOUNT
                | RPL_WHOISACTUALLY | RPL_WHOISHOST | RPL_WHOISMODES
                | RPL_WHOISSECURE | RPL_WHOISBOT | RPL_AWAY | RPL_ENDOFWHOIS
                | RPL_WHOWASUSER | RPL_ENDOFWHOWAS | RPL_UMODEIS
                | ERR_NOSUCHNICK | ERR_NOSUCHSERVER | ERR_NONICKNAMEGIVEN
                | ERR_WASNOSUCHNICK | ERR_NEEDMOREPARAMS | ERR_USERSDONTMATCH
                | ERR_UMODEUNKNOWNFLAG | RPL_INVITING | ERR_NOSUCHCHANNEL
                | ERR_NOTONCHANNEL | ERR_CHANOPRIVSNEEDED | ERR_USERONCHANNEL,
                _,
            ) if self.reroute_responses_to.is_some() => {
                if let Some(target) =
                    self.reroute_responses_to.as_ref().map(Destination::from)
                {
                    return Ok(self
                        .process_message(
                            message,
                            storage,
                            buffers_context,
                            config,
                        )
                        .map(|message_with_context| {
                            message_with_context.with_target(target)
                        })
                        .into_iter()
                        .map(Event::Message)
                        .collect());
                }
            }
            Command::BOUNCER(subcommand, params) if subcommand == "NETWORK" => {
                // listing is incomplete if a network gets skipped, only put it back after this one
                let listing = self.bouncer_network_listing.take();

                // Only the bouncer control connection discovers networks.
                if self.connection_role() != ConnectionRole::BouncerControl {
                    return Ok(vec![]);
                }
                let [netid, network] = params.as_slice() else {
                    bail!(
                        "[{}] Invalid BOUNCER NETWORKS message {:?}",
                        self.server,
                        message.command,
                    );
                };

                if !self.sasl_succeeded {
                    // our connection isn't currently SASL. We have to assume that SASL won't
                    // succeed for any other bouncer networks, which means they won't be able to
                    // connect. Don't add them.
                    log::warn!(
                        "[{}] We are able to add bouncer networks, but cannot because the connection is not SASL",
                        self.server,
                    );
                    return Ok(vec![]);
                }

                let network = BouncerNetwork::parse(netid, network)?;
                let network_config =
                    self.config.bouncer_network_config(&network);
                let server = Server {
                    network: Some(network.into()),
                    ..self.server.clone()
                };

                self.bouncer_network_listing = listing.map(|mut listed| {
                    listed.push(server.clone());
                    listed
                });

                let Some(network_config) = network_config else {
                    return Ok(vec![]);
                };
                return Ok(vec![Event::BouncerNetwork(server, network_config)]);
            }
            Command::CAP(_, sub, a, b) if sub == "LS" => {
                let (caps, asterisk) = match (a, b) {
                    (Some(caps), None) => (caps, None),
                    (Some(asterisk), Some(caps)) => (caps, Some(asterisk)),
                    // Unreachable
                    (None, None) | (None, Some(_)) => return Ok(vec![]),
                };

                self.capabilities.extend_list(caps.split(' '));

                // Finished
                if asterisk.is_none() {
                    let requested =
                        self.capabilities.create_new_requested(&self.config);

                    if !requested.is_empty() {
                        // Request
                        self.registration_step = RegistrationStep::Req;

                        for message in group_capability_requests(&requested) {
                            self.handle.try_send(message)?;
                        }
                    } else {
                        // If none requested, end negotiation
                        self.registration_step = RegistrationStep::End;
                        self.handle.try_send(command!("CAP", "END"))?;
                    }
                }
            }
            Command::CAP(_, sub, a, b) if sub == "ACK" => {
                // TODO this code is duplicated several times. Fix in `Command`.
                let caps = ok!(b.as_ref().or(a.as_ref()));

                log::info!(
                    "[{}] capabilities acknowledged: {caps}",
                    self.server
                );

                self.capabilities
                    .acknowledge(caps.split(' ').map(String::from));

                if self.registration_step == RegistrationStep::Req {
                    if let Some(sasl) = self.config.sasl.as_ref().filter(|_| {
                        self.capabilities.acknowledged(Capability::Sasl)
                    }) {
                        self.registration_step = RegistrationStep::Sasl;
                        self.handle.try_send(command!(
                            "AUTHENTICATE",
                            sasl.command()
                        ))?;
                    } else {
                        self.registration_step = RegistrationStep::End;
                        self.handle.try_send(command!("CAP", "END"))?;
                    }
                }

                self.who_queue.update(
                    &self.capabilities,
                    &self.isupport,
                    &self.config,
                    self.chanmap.keys(),
                );
            }
            Command::CAP(_, sub, a, b) if sub == "NAK" => {
                let caps = ok!(b.as_ref().or(a.as_ref()));

                log::warn!(
                    "[{}] capabilities not acknowledged: {caps}",
                    self.server
                );

                // End if we didn't move to sasl or already ended
                if self.registration_step < RegistrationStep::Sasl {
                    self.registration_step = RegistrationStep::End;
                    self.handle.try_send(command!("CAP", "END"))?;
                }

                self.who_queue.update(
                    &self.capabilities,
                    &self.isupport,
                    &self.config,
                    self.chanmap.keys(),
                );
            }
            Command::CAP(_, sub, a, b) if sub == "NEW" => {
                let caps = ok!(b.as_ref().or(a.as_ref()));

                self.capabilities.extend_list(caps.split(' '));

                let requested =
                    self.capabilities.create_new_requested(&self.config);

                if !requested.is_empty() {
                    for message in group_capability_requests(&requested) {
                        self.handle.try_send(message)?;
                    }
                }
            }
            Command::CAP(_, sub, a, b) if sub == "DEL" => {
                let caps = ok!(b.as_ref().or(a.as_ref()));

                log::info!(
                    "[{}] capabilities no longer supported: {caps}",
                    self.server
                );

                self.capabilities.delete(caps.split(' ').map(String::from));
            }
            Command::AUTHENTICATE(param) if param == "+" => {
                if let Some(sasl) = self.config.sasl.as_ref() {
                    log::info!(
                        "[{}] sasl auth: {}",
                        self.server,
                        sasl.command()
                    );

                    for param in sasl.params(&self.config.nickname) {
                        self.handle
                            .try_send(command!("AUTHENTICATE", param))?;
                    }
                    // now that we are authenticated, we can connect to our desired network
                    if let Some(id) = self.server.bouncer_netid() {
                        self.handle
                            .try_send(command!("BOUNCER", "BIND", id))?;
                    }
                }
            }
            Command::Numeric(RPL_LISTSTART, _) => {
                self.channel_discovery_manager.status = Some(
                    channel_discovery::Status::Receiving(Timestamp::now()),
                );
                return Ok(vec![]);
            }
            Command::Numeric(RPL_LIST, args) => {
                let channel = ok!(args.get(1)).clone();
                let user_count = ok!(args.get(2)).clone();
                let topic = ok!(args.get(3)).clone();

                self.channel_discovery_manager
                    .push(channel, topic, user_count);

                self.channel_discovery_manager.status = Some(
                    channel_discovery::Status::Receiving(Timestamp::now()),
                );
                return Ok(vec![]);
            }
            Command::Numeric(RPL_LISTEND, _) => {
                self.channel_discovery_manager.status =
                    Some(channel_discovery::Status::Updated(Timestamp::now()));
                return Ok(vec![]);
            }
            Command::Numeric(RPL_LOGGEDIN, args) => {
                log::info!("[{}] logged in", self.server);

                self.logged_in = true;

                if !self.registration_required_channels.is_empty() {
                    let messages = group_joins(
                        &self.registration_required_channels,
                        &self.config.channel_keys,
                        find_target_limit(&self.isupport, "JOIN"),
                    )
                    .map(Into::into)
                    .collect::<Vec<message::Encoded>>();

                    for message in messages {
                        self.send(None, message, TokenPriority::High);
                    }

                    self.registration_required_channels.clear();
                }

                if !self.capabilities.acknowledged(Capability::AccountNotify) {
                    let accountname = ok!(args.get(2));

                    let old_user = User::from(self.nickname().to_owned());

                    self.chanmap.values_mut().for_each(|channel| {
                        if let Some(user) = channel.users.take(&old_user) {
                            channel
                                .users
                                .insert(user.with_accountname(accountname));
                        }
                    });
                }
            }
            Command::Numeric(RPL_LOGGEDOUT, _) => {
                log::info!("[{}] logged out", self.server);

                self.logged_in = false;

                if !self.capabilities.acknowledged(Capability::AccountNotify) {
                    let old_user = User::from(self.nickname().to_owned());

                    self.chanmap.values_mut().for_each(|channel| {
                        if let Some(user) = channel.users.take(&old_user) {
                            channel.users.insert(user.with_accountname("*"));
                        }
                    });
                }
            }
            Command::PRIVMSG(_, text) | Command::NOTICE(_, text) => {
                if let Some(user) = message.user(self.casemapping()) {
                    let is_echo = user.nickname() == self.nickname();

                    if is_echo
                        && self
                            .capabilities
                            .acknowledged(Capability::EchoMessage)
                    {
                        if let Some(username) = user.username() {
                            self.resolved_user = Some(username.to_string());
                        }
                        if let Some(hostname) = user.hostname() {
                            self.resolved_host = Some(hostname.to_string());
                        }
                    }

                    let dcc_command = dcc::decode(text);
                    let ctcp_query = ctcp::parse_query(text);

                    // DCC Handling
                    if let Some(command) = dcc_command {
                        // Ignore echoed DCC messages
                        if is_echo {
                            return Ok(vec![]);
                        }

                        match command {
                            dcc::Command::Send(request) => {
                                log::trace!(
                                    "[{}] DCC Send => {request:?}",
                                    self.server
                                );
                                return Ok(vec![Event::FileTransferRequest(
                                    file_transfer::ReceiveRequest {
                                        from: user,
                                        dcc_send: request,
                                        server: self.server.clone(),
                                        server_handle: self.handle.clone(),
                                    },
                                )]);
                            }
                            dcc::Command::Unsupported(command) => {
                                bail!("Unsupported DCC command: {command}",);
                            }
                        }
                    };

                    // CTCP Handling
                    if let Some(query) = ctcp_query {
                        let is_action = message::is_action(text);

                        // Ignore CTCP Action queries.
                        if !is_action && !is_echo {
                            // Response to us sending a CTCP request to another client
                            if matches!(&message.command, Command::NOTICE(_, _))
                            {
                                return Ok(self
                                    .process_message(
                                        message,
                                        storage,
                                        buffers_context,
                                        config,
                                    )
                                    .into_iter()
                                    .map(Event::Message)
                                    .collect());
                            }

                            // Response to a client sending us a CTCP request
                            if matches!(
                                &message.command,
                                Command::PRIVMSG(_, _)
                            ) {
                                match query.command {
                                    ctcp::Command::Action => (),
                                    ctcp::Command::ClientInfo => {
                                        self.send(
                                            None,
                                            ctcp::response_message(
                                                &query.command,
                                                user.nickname().to_string(),
                                                Some(config.ctcp.client_info()),
                                            )
                                            .into(),
                                            TokenPriority::High,
                                        );
                                    }
                                    ctcp::Command::UserInfo => {
                                        if config.ctcp.userinfo.is_some() {
                                            self.send(
                                                None,
                                                ctcp::response_message(
                                                    &query.command,
                                                    user.nickname().to_string(),
                                                    config
                                                        .ctcp
                                                        .userinfo
                                                        .clone(),
                                                )
                                                .into(),
                                                TokenPriority::High,
                                            );
                                        }
                                    }
                                    ctcp::Command::DCC => (),
                                    ctcp::Command::Ping => {
                                        if config.ctcp.ping {
                                            self.send(
                                                None,
                                                ctcp::response_message(
                                                    &query.command,
                                                    user.nickname().to_string(),
                                                    query.params,
                                                )
                                                .into(),
                                                TokenPriority::High,
                                            );
                                        }
                                    }
                                    ctcp::Command::Source => {
                                        if config.ctcp.source {
                                            self.send(
                                                None,
                                                ctcp::response_message(
                                                    &query.command,
                                                    user.nickname().to_string(),
                                                    Some(SOURCE_WEBSITE),
                                                )
                                                .into(),
                                                TokenPriority::High,
                                            );
                                        }
                                    }
                                    ctcp::Command::Version => {
                                        if config.ctcp.version {
                                            self.send(
                                                None,
                                                ctcp::response_message(
                                                    &query.command,
                                                    user.nickname().to_string(),
                                                    Some(format!(
                                                        "Halloy {VERSION}"
                                                    )),
                                                )
                                                .into(),
                                                TokenPriority::High,
                                            );
                                        }
                                    }
                                    ctcp::Command::Time => {
                                        if config.ctcp.time {
                                            let time = Timestamp::strftime(
                                                &Timestamp::now(),
                                                RFC3339_WITH_MILLIS,
                                            )
                                            .to_string();

                                            self.send(
                                                None,
                                                ctcp::response_message(
                                                    &query.command,
                                                    user.nickname().to_string(),
                                                    Some(time),
                                                )
                                                .into(),
                                                TokenPriority::High,
                                            );
                                        }
                                    }
                                    ctcp::Command::Unknown(command) => {
                                        log::debug!(
                                            "[{}] Ignoring CTCP command {command}: Unknown command",
                                            self.server
                                        );
                                    }
                                }
                            }

                            return Ok(vec![]);
                        }
                    }

                    if self.isupport.contains_key(&isupport::Kind::BOT)
                        && let Some(channel) =
                            self.message_channel_target(&message.command)
                        && let Some(ch) = self.chanmap.get_mut(&channel)
                    {
                        ch.users.update_user(
                            &user,
                            None,
                            Some(message.tags.contains_key("bot")),
                        );
                    }

                    let user_query = target::Query::from(&user);
                    let direct_message = self
                        .message_query_target(&message.command)
                        .as_ref()
                        .is_some_and(|query| {
                            query.as_normalized_str()
                                == self.nickname().as_normalized_str()
                        });

                    if let Some(channel) =
                        self.message_channel_target(&message.command)
                    {
                        self.clear_channel_typing(&channel, user.nickname());
                    } else if direct_message {
                        self.clear_query_typing(&user_query);
                    }

                    if direct_message {
                        self.record_query(&user_query);
                    }

                    return Ok(self
                        .process_message(
                            message,
                            storage,
                            buffers_context,
                            config,
                        )
                        .map(|message_with_context| {
                            message_with_context.with_labeled_response_context(
                                context.and_then(Into::into),
                            )
                        })
                        .into_iter()
                        .map(Event::Message)
                        .collect());
                }
            }
            Command::INVITE(invitee, _) => {
                let inviter = ok!(message.user(self.casemapping()));

                if inviter.nickname() == self.nickname() {
                    // Ignore since we should receive a RPL_INVITING for
                    // invites sent by the user
                    return Ok(vec![]);
                }

                // TODO: Create an invite notification that allows joining the
                // channel as an action
                let _invitee = Nick::from_str(invitee, self.casemapping());

                return Ok(self
                    .process_message(message, storage, buffers_context, config)
                    .into_iter()
                    .map(Event::Message)
                    .collect());
            }
            Command::NICK(nick) => {
                let old_user = ok!(message.user(self.casemapping()));
                let ourself = self.nickname() == old_user.nickname();

                if ourself {
                    self.resolved_nick = Some(Nick::from_string(
                        nick.to_string(),
                        self.casemapping(),
                    ));
                }

                let new_nick =
                    Nick::from_str(nick.as_str(), self.casemapping());

                let channels = self.user_channels(old_user.nickname());

                self.chanmap.values_mut().for_each(|channel| {
                    if let Some(user) = channel.users.take(&old_user) {
                        channel
                            .users
                            .insert(user.with_nickname(new_nick.clone()));
                    }
                });

                return Ok(vec![Event::Broadcast(
                    broadcast::BroadcastWithContext {
                        in_channels: broadcast::Channels::Vec(channels),
                        in_server: ourself,
                        in_queries: if ourself {
                            broadcast::Queries::All
                        } else {
                            broadcast::Queries::WithNick(
                                old_user.nickname().clone(),
                            )
                        },
                        inner: broadcast::Broadcast::ChangeNickname {
                            old_nick: old_user.into(),
                            new_nick,
                            ourself,
                        },
                        time: message.time(),
                    },
                )]);
            }
            Command::Numeric(ERR_NICKNAMEINUSE | ERR_ERRONEUSNICKNAME, _)
                if self.resolved_nick.is_none() =>
            {
                // Try alt nicks
                match &mut self.alt_nick {
                    Some(index) => {
                        if *index == self.config.alt_nicks.len() - 1 {
                            self.alt_nick = None;
                        } else {
                            *index += 1;
                        }
                    }
                    None if !self.config.alt_nicks.is_empty() => {
                        self.alt_nick = Some(0);
                    }
                    None => {}
                }

                if let Some(nick) =
                    self.alt_nick.and_then(|i| self.config.alt_nicks.get(i))
                {
                    self.handle.try_send(command!("NICK", nick))?;
                }
            }
            Command::Numeric(RPL_WELCOME, args) => {
                // Updated actual nick
                let nick = ok!(args.first());
                self.resolved_nick = Some(Nick::from_string(
                    nick.to_string(),
                    self.casemapping(),
                ));
            }
            Command::Numeric(RPL_MYINFO, args) => {
                let server_version = ok!(args.get(2));

                self.features.enable_supported(server_version);
            }
            // QUIT
            Command::QUIT(comment) => {
                let user = ok!(message.user(self.casemapping()));

                let broadcast =
                    Event::Broadcast(broadcast::BroadcastWithContext {
                        in_channels: broadcast::Channels::Vec(
                            self.user_channels(user.nickname()),
                        ),
                        in_server: false,
                        in_queries: broadcast::Queries::WithNick(
                            user.nickname().clone(),
                        ),
                        inner: broadcast::Broadcast::Quit {
                            user: user.clone(),
                            comment: comment.clone(),
                        },
                        time: message.time(),
                    });

                self.chanmap.values_mut().for_each(|channel| {
                    channel.users.remove(&user);
                });

                return Ok(vec![broadcast]);
            }
            Command::PART(channel, _) => {
                let casemapping = self.casemapping();
                let user = ok!(message.user(casemapping));

                if user.nickname() == self.nickname() {
                    let target_channel = context!(target::Channel::parse(
                        channel,
                        self.chantypes(),
                        self.statusmsg(),
                        self.casemapping(),
                    ));

                    self.chanmap.shift_remove(&target_channel);

                    self.who_queue.parted_channel(&target_channel);
                } else if let Some(channel) =
                    self.chanmap.get_mut(&context!(target::Channel::parse(
                        channel,
                        self.chantypes(),
                        self.statusmsg(),
                        self.casemapping(),
                    )))
                {
                    channel.users.remove(&user);
                }
            }
            Command::JOIN(channel, accountname) => {
                let casemapping = self.casemapping();

                let user = ok!(message.user(casemapping));

                let target_channel = context!(target::Channel::parse(
                    channel,
                    self.chantypes(),
                    self.statusmsg(),
                    casemapping,
                ));

                if user.nickname() == self.nickname() {
                    self.pending_joins.remove(&target_channel);

                    let casemapping = self.casemapping();
                    let chantypes = self.chantypes().to_vec();
                    let _ = self.chanmap.insert_sorted_by(
                        target_channel.clone(),
                        Channel::default(),
                        |c1, _, c2, _| {
                            compare_channels(
                                &self.config,
                                &chantypes,
                                casemapping,
                                c1.as_normalized_str(),
                                c2.as_normalized_str(),
                            )
                        },
                    );

                    // Add channel to WHO poll queue
                    self.who_queue.queue_join_who_request(
                        &self.capabilities,
                        &target_channel,
                    );

                    if !self.mode_requests.iter().any(|mode_request| {
                        mode_request.channel == target_channel
                    }) {
                        self.mode_requests.push(ModeRequest {
                            channel: target_channel.clone(),
                            status: ModeStatus::Joined(Instant::now()),
                        });
                    }

                    let target = target_channel.clone().into_target();

                    let kind = history::Kind::from_target(
                        self.server.clone(),
                        target.clone(),
                    );

                    if buffers_context.is_open(&kind) {
                        self.who_queue
                            .prioritize_who_poll(&self.server, &target_channel);
                    }

                    // This will be stopped in send_chathistory_request if
                    // automated_chathistory is disabled
                    if self.capabilities.acknowledged(Capability::Chathistory) {
                        self.request_chathistory_reference(
                            target_channel.clone().into_target(),
                            storage::ReferenceQuery::Before(
                                chathistory_entry_server_time(&message),
                            ),
                            TokenPriority::High,
                            storage,
                        );
                    }

                    let mut events = vec![Event::ShowInSidebar(target)];

                    // bouncers replay self-joins on connect, but this isn't
                    // technically joining since the connection is bounced. the
                    // real joins are stored in chathistory and should be displayed.
                    if self.connection_role() == ConnectionRole::Regular
                        && let Some(message_with_context) = self
                            .process_message(
                                message,
                                storage,
                                buffers_context,
                                config,
                            )
                    {
                        events.push(Event::Message(message_with_context));
                    }

                    return Ok(events);
                } else if let Some(channel) =
                    self.chanmap.get_mut(&target_channel)
                {
                    let mut user = if self
                        .capabilities
                        .acknowledged(Capability::ExtendedJoin)
                    {
                        if let Some(accountname) = &accountname {
                            user.with_accountname(accountname)
                        } else {
                            user
                        }
                    } else {
                        user
                    };

                    if message.tags.contains_key("bot") {
                        user.update_bot(true);
                    }

                    channel.users.insert(user);
                }
            }
            Command::KICK(channel, victim, reason) => {
                let casemapping = self.casemapping();

                if let Ok(channel) = target::Channel::parse(
                    channel,
                    self.chantypes(),
                    self.statusmsg(),
                    casemapping,
                ) {
                    if casemapping.normalize(victim)
                        == self.nickname().as_normalized_str()
                    {
                        self.chanmap.shift_remove(&channel);

                        let kicker = ok!(message.user(casemapping));

                        return Ok(vec![Event::Broadcast(
                            broadcast::BroadcastWithContext {
                                in_channels: broadcast::Channels::Vec(vec![
                                    channel,
                                ]),
                                in_server: true,
                                in_queries: broadcast::Queries::None,
                                inner: broadcast::Broadcast::Kick {
                                    kicker,
                                    victim: User::from(self.nickname().clone()),
                                    reason: reason.clone(),
                                },
                                time: message.time(),
                            },
                        )]);
                    } else if let Some(channel) = self.chanmap.get_mut(&channel)
                    {
                        channel.users.remove(&User::from(Nick::from_str(
                            victim.as_str(),
                            casemapping,
                        )));
                    }
                }
            }
            Command::Numeric(RPL_WHOREPLY, args) => {
                let channel = ok!(args.get(1));

                let casemapping = self.casemapping();

                if let Ok(target_channel) = target::Channel::parse(
                    channel,
                    self.chantypes(),
                    self.statusmsg(),
                    casemapping,
                ) {
                    if let Some(client_channel) =
                        self.chanmap.get_mut(&target_channel)
                    {
                        self.who_queue.handle_who_reply(
                            &self.server,
                            &self.isupport,
                            &target_channel,
                            client_channel,
                            args,
                        )?;
                    }

                    if !self.who_queue.is_user_who_request(&target_channel) {
                        // User did not request, don't save to history
                        return Ok(vec![]);
                    // Reroute who responses
                    } else if let Some(target) = self
                        .reroute_responses_to
                        .as_ref()
                        .map(Destination::from)
                    {
                        return Ok(self
                            .process_message(
                                message,
                                storage,
                                buffers_context,
                                config,
                            )
                            .map(|message_with_context| {
                                message_with_context.with_target(target)
                            })
                            .into_iter()
                            .map(Event::Message)
                            .collect());
                    }
                }
            }
            Command::Numeric(RPL_WHOSPCRPL, args) => {
                let channel = ok!(args.get(2));

                let casemapping = self.casemapping();

                if let Ok(target_channel) = target::Channel::parse(
                    channel,
                    self.chantypes(),
                    self.statusmsg(),
                    casemapping,
                ) {
                    if let Some(client_channel) =
                        self.chanmap.get_mut(&target_channel)
                    {
                        self.who_queue.handle_whox_reply(
                            &self.server,
                            &self.isupport,
                            &target_channel,
                            client_channel,
                            args,
                        )?;
                    }

                    // User did not request, don't save to history
                    if !self.who_queue.is_user_who_request(&target_channel) {
                        return Ok(vec![]);
                    // Reroute who responses
                    } else if let Some(target) = self
                        .reroute_responses_to
                        .as_ref()
                        .map(Destination::from)
                    {
                        return Ok(self
                            .process_message(
                                message,
                                storage,
                                buffers_context,
                                config,
                            )
                            .map(|message_with_context| {
                                message_with_context.with_target(target)
                            })
                            .into_iter()
                            .map(Event::Message)
                            .collect());
                    }
                }
            }
            Command::Numeric(RPL_ENDOFWHO, args) => {
                let mask = ok!(args.get(1));

                if let Ok(target_channel) = target::Channel::parse(
                    mask,
                    self.chantypes(),
                    self.statusmsg(),
                    self.casemapping(),
                ) {
                    let user_request =
                        self.who_queue.is_user_who_request(&target_channel);

                    self.who_queue.handle_end_who_reply(
                        &target_channel,
                        self.chanmap.contains_key(&target_channel),
                        &self.capabilities,
                        &self.config,
                    );

                    log::trace!("[{}] {mask} - WHO done", self.server);

                    // User did not request, don't save to history
                    if !user_request {
                        self.channel_users_received(target_channel);

                        return Ok(vec![]);
                    // Reroute who responses for user requests
                    } else if let Some(target) = self
                        .reroute_responses_to
                        .as_ref()
                        .map(Destination::from)
                    {
                        return Ok(self
                            .process_message(
                                message,
                                storage,
                                buffers_context,
                                config,
                            )
                            .map(|message_with_context| {
                                message_with_context.with_target(target)
                            })
                            .into_iter()
                            .map(Event::Message)
                            .collect());
                    }
                } else if mask == "*" {
                    // Some servers respond with the mask * instead of the
                    // requested channel name when rate-limiting WHO requests.
                    // The rate limiting is handled by RPL_TRYAGAIN, so we can
                    // ignore it here.
                    return Ok(vec![]);
                }
            }
            Command::AWAY(args) => {
                let away = args.is_some();
                let user = ok!(message.user(self.casemapping()));
                let is_self = user.nickname() == self.nickname();

                if is_self {
                    self.away = away;
                }

                for channel in self.chanmap.values_mut() {
                    if let Some(mut user) = channel.users.take(&user) {
                        user.update_away(away);
                        channel.users.insert(user);
                    }
                }
            }
            // RPL_UNAWAY is a reply to "/AWAY" from the server
            // for the client/user itself.
            Command::Numeric(RPL_UNAWAY, _) => {
                self.away = false;

                let user = User::from(self.nickname().to_owned());

                for channel in self.chanmap.values_mut() {
                    if let Some(mut user) = channel.users.take(&user) {
                        user.update_away(false);
                        channel.users.insert(user);
                    }
                }
            }
            // RPL_UNAWAY is a reply to "/AWAY <msg>" from the server
            // for the client/user itself.
            Command::Numeric(RPL_NOWAWAY, _) => {
                self.away = true;

                let user = User::from(self.nickname().to_owned());

                for channel in self.chanmap.values_mut() {
                    if let Some(mut user) = channel.users.take(&user) {
                        user.update_away(true);
                        channel.users.insert(user);
                    }
                }
            }
            Command::MODE(target, Some(modes), Some(args)) => {
                let casemapping = self.casemapping();

                if let Ok(channel) = target::Channel::parse(
                    target,
                    self.chantypes(),
                    self.statusmsg(),
                    casemapping,
                ) {
                    let modes = mode::parse::<mode::Channel>(
                        modes,
                        args,
                        self.chanmodes(),
                        self.prefix(),
                        isupport::get_bot_mode_char(&self.isupport),
                        isupport::get_deaf_mode_char(&self.isupport),
                        isupport::get_invex_mode_char(&self.isupport),
                    );
                    let target_channel = channel.clone();

                    if let Some(channel) = self.chanmap.get_mut(&channel) {
                        let mut channel_mode_changed = false;

                        for mode in modes {
                            if let Some((op, lookup)) =
                                mode.operation().zip(mode.arg().map(|nick| {
                                    User::from(Nick::from_str(
                                        nick,
                                        casemapping,
                                    ))
                                }))
                                && let Some(mut user) =
                                    channel.users.take(&lookup)
                            {
                                if let mode::Channel::AccessLevel(
                                    access_level,
                                ) = mode.value()
                                {
                                    user.update_access_level(op, *access_level);
                                    channel.users.insert(user);
                                }
                            } else {
                                channel_mode_changed = true;
                            }
                        }

                        // Request MODE to update the channel.
                        if channel_mode_changed {
                            self.send(
                                None,
                                command!("MODE", target_channel.to_string())
                                    .into(),
                                TokenPriority::Low,
                            );
                        }
                    }
                } else {
                    let modes = mode::parse::<mode::User>(
                        modes,
                        args,
                        self.chanmodes(),
                        self.prefix(),
                        isupport::get_bot_mode_char(&self.isupport),
                        isupport::get_deaf_mode_char(&self.isupport),
                        isupport::get_invex_mode_char(&self.isupport),
                    );

                    let bot_change = modes.iter().find_map(|mode| match mode {
                        mode::Mode::Add(mode::User::Bot, _) => Some(true),
                        mode::Mode::Remove(mode::User::Bot, _) => Some(false),
                        _ => None,
                    });

                    if let Some(is_bot) = bot_change {
                        let lookup =
                            User::from(Nick::from_str(target, casemapping));
                        self.chanmap.values_mut().for_each(|channel| {
                            if let Some(mut user) = channel.users.take(&lookup)
                            {
                                user.update_bot(is_bot);
                                channel.users.insert(user);
                            }
                        });
                    }

                    // Only check for being logged in via mode if account-notify is not available,
                    // since it is not standardized across networks.

                    if casemapping.normalize(target)
                        == self.nickname().as_normalized_str()
                        && !self
                            .capabilities
                            .acknowledged(Capability::AccountNotify)
                        && !self.registration_required_channels.is_empty()
                        && modes.into_iter().any(|mode| {
                            matches!(
                                mode,
                                mode::Mode::Add(mode::User::Registered, None)
                            )
                        })
                    {
                        let messages = group_joins(
                            &self.registration_required_channels,
                            &self.config.channel_keys,
                            find_target_limit(&self.isupport, "JOIN"),
                        )
                        .map(Into::into)
                        .collect::<Vec<message::Encoded>>();

                        for message in messages {
                            self.send(None, message, TokenPriority::High);
                        }

                        self.registration_required_channels.clear();
                    }
                }
            }
            Command::Numeric(RPL_NAMREPLY, args) if args.len() > 3 => {
                let channel = ok!(args.get(2));

                let our_nick = self.nickname().to_owned();
                let our_away = self.away;

                let casemapping = self.casemapping();

                if let Some(channel) =
                    self.chanmap.get_mut(&context!(target::Channel::parse(
                        channel,
                        self.chantypes(),
                        self.statusmsg(),
                        casemapping,
                    )))
                {
                    let mut our_user = None;
                    let mut our_host = None;

                    let prefix =
                        isupport::get_prefix_or_default(&self.isupport);

                    for user in args[3].split(' ') {
                        if let Ok(mut user) =
                            User::parse(user, casemapping, prefix)
                        {
                            if *user.nickname() == our_nick {
                                user.update_away(our_away);

                                if self
                                    .capabilities
                                    .acknowledged(Capability::UserhostInNames)
                                {
                                    if let Some(username) = user.username() {
                                        our_user = Some(username.to_string());
                                    }
                                    if let Some(hostname) = user.hostname() {
                                        our_host = Some(hostname.to_string());
                                    }
                                }
                            }

                            channel.users.insert(user);
                        }
                    }

                    if our_user.is_some() {
                        self.resolved_user = our_user;
                    }
                    if our_host.is_some() {
                        self.resolved_host = our_host;
                    }

                    // Don't save to history if names list was triggered by JOIN
                    if !channel.users_init {
                        return Ok(vec![]);
                    }
                }
            }
            Command::Numeric(RPL_ENDOFNAMES, args) => {
                let target = ok!(args.get(1));

                let target = context!(target::Channel::parse(
                    target,
                    self.chantypes(),
                    self.statusmsg(),
                    self.casemapping(),
                ));

                if self
                    .chanmap
                    .get(&target)
                    .is_some_and(|channel| !channel.users_init)
                {
                    self.channel_users_received(target);

                    return Ok(vec![]);
                }
            }
            Command::TOPIC(channel, topic) => {
                let casemapping = self.casemapping();

                if let Some(channel) =
                    self.chanmap.get_mut(&context!(target::Channel::parse(
                        channel,
                        self.chantypes(),
                        self.statusmsg(),
                        casemapping,
                    )))
                {
                    if let Some(text) = topic
                        && !text.is_empty()
                    {
                        channel.topic.content =
                            Some(message::parse_fragments(text.clone()));
                        channel.topic.raw = Some(text.clone());
                        channel.topic.who = message.user(casemapping);
                        channel.topic.time = Some(message.time().utc);
                    } else {
                        channel.topic = Topic::default();
                    }
                }
            }
            Command::Numeric(RPL_TOPIC, args) => {
                let channel = ok!(args.get(1));

                if let Some(channel) =
                    self.chanmap.get_mut(&context!(target::Channel::parse(
                        channel,
                        self.chantypes(),
                        self.statusmsg(),
                        self.casemapping(),
                    )))
                {
                    let is_join_topic = channel.topic.content.is_none();

                    let raw = ok!(args.get(2));

                    channel.topic.content =
                        Some(message::parse_fragments(raw.to_owned()));
                    channel.topic.raw = Some(raw.to_owned());

                    if is_join_topic {
                        if config
                            .buffer
                            .server_messages
                            .should_drop(Some(source::server::Kind::JoinTopic))
                        {
                            return Ok(vec![]);
                        } else {
                            // Prefix ':' to ensure it cannot match any valid
                            // message tag
                            message.tags.insert(
                                ":join_topic".to_string(),
                                String::new(),
                            );
                        }
                    }
                }
            }
            Command::Numeric(RPL_TOPICWHOTIME, args) => {
                let channel = ok!(args.get(1));

                let casemapping = self.casemapping();
                let prefix = isupport::get_prefix_or_default(&self.isupport);

                if let Some(channel) =
                    self.chanmap.get_mut(&context!(target::Channel::parse(
                        channel,
                        self.chantypes(),
                        self.statusmsg(),
                        casemapping,
                    )))
                {
                    let is_join_topic = channel.topic.who.is_none()
                        || channel.topic.time.is_none();

                    channel.topic.who = Some(context!(User::parse(
                        ok!(args.get(2)),
                        casemapping,
                        prefix,
                    )));

                    let seconds = ok!(args.get(3)).parse::<i64>()?;
                    let timestamp = context!(Timestamp::from_second(seconds));

                    channel.topic.time = Some(timestamp);

                    if is_join_topic {
                        if config
                            .buffer
                            .server_messages
                            .should_drop(Some(source::server::Kind::JoinTopic))
                        {
                            return Ok(vec![]);
                        } else {
                            // Prefix ':' to ensure it cannot match any valid
                            // message tag
                            message.tags.insert(
                                ":join_topic".to_string(),
                                String::new(),
                            );
                        }
                    }
                }
            }
            Command::Numeric(RPL_NOTOPIC, args) => {
                let channel = ok!(args.get(1));

                if let Some(channel) =
                    self.chanmap.get_mut(&context!(target::Channel::parse(
                        channel,
                        self.chantypes(),
                        self.statusmsg(),
                        self.casemapping(),
                    )))
                {
                    channel.topic = Topic::default();
                }
            }
            Command::Numeric(RPL_CHANNELMODEIS, args) => {
                let channel = ok!(args.get(1));

                if let Ok(target_channel) = target::Channel::parse(
                    channel,
                    self.chantypes(),
                    self.statusmsg(),
                    self.casemapping(),
                ) && let Some(channel) =
                    self.chanmap.get_mut(&target_channel)
                {
                    let mode_request_response =
                        if let Some((instant, mode_request)) = self
                            .mode_requests
                            .iter_mut()
                            .find_map(|mode_request| {
                                if mode_request.channel == target_channel
                                    && let ModeStatus::Joined(instant)
                                    | ModeStatus::Requested(instant) =
                                        mode_request.status
                                {
                                    Some((instant, mode_request))
                                } else {
                                    None
                                }
                            })
                        {
                            mode_request.status = ModeStatus::Received(instant);
                            true
                        } else {
                            false
                        };

                    channel.mode = args.get(2).cloned();

                    if mode_request_response {
                        return Ok(vec![]);
                    }
                }
            }
            Command::Numeric(RPL_CREATIONTIME, args) => {
                let channel = ok!(args.get(1));

                if let Ok(target_channel) = target::Channel::parse(
                    channel,
                    self.chantypes(),
                    self.statusmsg(),
                    self.casemapping(),
                ) && let Some(position) =
                    self.mode_requests.iter().position(|mode_request| {
                        mode_request.channel == target_channel
                            && matches!(
                                mode_request.status,
                                ModeStatus::Received(_)
                            )
                    })
                {
                    self.mode_requests.swap_remove(position);
                }

                // Do not save to buffer as the message is not readily
                // human-readable and comes bundled with any channel
                // mode change.
                return Ok(vec![]);
            }
            Command::Numeric(ERR_NOCHANMODES, args) => {
                let channel = context!(target::Channel::parse(
                    ok!(args.get(1)),
                    self.chantypes(),
                    self.statusmsg(),
                    self.casemapping(),
                ));

                // If the channel has not been joined but is in the configured channels,
                // then interpret this numeric as ERR_NEEDREGGEDNICK (which has the
                // same number as ERR_NOCHANMODES)
                if !self.chanmap.contains_key(&channel)
                    && self.config.channels.iter().any(|config_channel| {
                        config_channel.name == channel.as_str()
                    })
                {
                    self.registration_required_channels.push(channel.clone());
                }
            }
            Command::Numeric(RPL_ISUPPORT, args) => {
                let args_len = args.len();
                let mut events: Vec<Event> = Vec::new();
                for (index, arg) in args.iter().enumerate().skip(1) {
                    let operation = arg.parse::<isupport::Operation>();

                    match operation {
                        Ok(operation) => {
                            match operation {
                                isupport::Operation::Add(parameter) => {
                                    if let Some(kind) = parameter.kind() {
                                        log::info!(
                                            "[{}] adding ISUPPORT parameter: {:?}",
                                            self.server,
                                            parameter
                                        );

                                        self.isupport.insert(
                                            kind.clone(),
                                            parameter.clone(),
                                        );

                                        match parameter {
                                            isupport::Parameter::CASEMAPPING(casemapping) => {
                                                if let Some(resolved_nick) = self.resolved_nick.as_mut() {
                                                    resolved_nick.renormalize(casemapping);
                                                }
                                                self.configured_nick.renormalize(casemapping);

                                                // TODO: When casemapping
                                                // changes, ChannelUsers, etc should be
                                                // renormalized and resorted

                                                let chantypes = self.chantypes().to_vec();
                                                self.chanmap = take(&mut self.chanmap)
                                                    .into_iter()
                                                    .map(|(mut channel, data)| {
                                                        channel.renormalize(casemapping);
                                                        (channel, data)
                                                    })
                                                    .sorted_by(|(c1, _), (c2, _)| {
                                                        compare_channels(
                                                            &self.config,
                                                            &chantypes,
                                                            casemapping,
                                                            c1.as_normalized_str(),
                                                            c2.as_normalized_str(),
                                                        )
                                                    })
                                                    .collect();

                                                self.querymap = take(&mut self.querymap)
                                                    .into_iter()
                                                    .map(|(mut query, state)| {
                                                        query.renormalize(casemapping);
                                                        (query, state)
                                                    })
                                                    .collect();
                                            }
                                            isupport::Parameter::SAFERATE => {
                                                if let Some(ref mut anti_flood) = self.anti_flood {
                                                    for message in anti_flood.drain_tokens() {
                                                        if let Err(e) = self.handle.try_send(message.into()) {
                                                            log::warn!("[{}] Error sending message: {e}", self.server);
                                                        }
                                                    }
                                                }

                                                self.anti_flood = None;

                                                self.who_queue.update(
                                                    &self.capabilities,
                                                    &self.isupport,
                                                    &self.config,
                                                    self.chanmap.keys(),
                                                );
                                            }
                                            isupport::Parameter::BOUNCER_NETID(ref id) => {
                                                match self.server.bouncer_netid() {
                                                    Some(requested_id) if id != requested_id => {
                                                        log::warn!(
                                                            "[{}] Requested bouncer id `{requested_id}`, but was connected to bouncer `{id}`",
                                                            self.server,
                                                        );
                                                        // quit on fatal error?
                                                        self.quit(None);
                                                    },
                                                    _ => (),
                                                }
                                                self.resolved_netid = Some(id.clone());
                                            }
                                            _ => (),
                                        }
                                        events.push(Event::AddedIsupportParam(
                                            parameter,
                                        ));
                                    } else {
                                        log::info!(
                                            "[{}] ignoring ISUPPORT parameter: {:?}",
                                            self.server,
                                            parameter
                                        );
                                    }
                                }
                                isupport::Operation::Remove(_) => {
                                    if let Some(kind) = operation.kind() {
                                        log::info!(
                                            "[{}] removing ISUPPORT parameter: {:?}",
                                            self.server,
                                            kind
                                        );
                                        self.isupport.remove(&kind);
                                    }
                                }
                            };
                        }
                        Err(error) => {
                            // Last argument is :are supported by this server
                            if index != args_len - 1 {
                                if error == isupport::UNKNOWN_ISUPPORT_PARAMETER
                                {
                                    log::info!(
                                        "[{}] unable to parse ISUPPORT parameter: {} ({})",
                                        self.server,
                                        arg,
                                        error
                                    );
                                } else {
                                    log::warn!(
                                        "[{}] unable to parse ISUPPORT parameter: {} ({})",
                                        self.server,
                                        arg,
                                        error
                                    );
                                }
                            }
                        }
                    }
                }

                return Ok(events);
            }
            Command::TAGMSG(_) => {
                if let Some(sender) = message.user(self.casemapping()) {
                    if sender.nickname() == self.nickname() {
                        return Ok(vec![]);
                    }

                    let typing =
                        message.tags.get("+typing").map(String::as_str);

                    if let Some(channel) =
                        self.message_channel_target(&message.command)
                    {
                        self.handle_channel_typing_tagmsg(
                            &channel,
                            sender.nickname(),
                            typing,
                        );
                    } else if self
                        .message_query_target(&message.command)
                        .as_ref()
                        .is_some_and(|query| {
                            query.as_normalized_str()
                                == self.nickname().as_normalized_str()
                        })
                    {
                        self.handle_query_typing_tagmsg(
                            &target::Query::from(&sender),
                            typing,
                        );
                    }
                }

                return Ok(vec![]);
            }
            Command::ACCOUNT(accountname) => {
                let old_user = ok!(message.user(self.casemapping()));

                self.chanmap.values_mut().for_each(|channel| {
                    if let Some(user) = channel.users.take(&old_user) {
                        channel
                            .users
                            .insert(user.with_accountname(accountname));
                    }
                });

                if old_user.nickname() == self.nickname()
                    && accountname != "*"
                    && !self.registration_required_channels.is_empty()
                {
                    let messages = group_joins(
                        &self.registration_required_channels,
                        &self.config.channel_keys,
                        find_target_limit(&self.isupport, "JOIN"),
                    )
                    .map(Into::into)
                    .collect::<Vec<message::Encoded>>();

                    for message in messages {
                        self.send(None, message, TokenPriority::High);
                    }

                    self.registration_required_channels.clear();
                }
            }
            Command::CHGHOST(new_username, new_hostname) => {
                let old_user = ok!(message.user(self.casemapping()));

                let ourself = old_user.nickname() == self.nickname();

                if ourself {
                    self.resolved_user = Some(new_username.to_string());
                    self.resolved_host = Some(new_hostname.to_string());
                }

                self.chanmap.values_mut().for_each(|channel| {
                    if let Some(user) = channel.users.take(&old_user) {
                        channel.users.insert(user.with_username_and_hostname(
                            new_username.clone(),
                            new_hostname.clone(),
                        ));
                    }
                });

                return Ok(vec![Event::Broadcast(
                    broadcast::BroadcastWithContext {
                        in_channels: broadcast::Channels::Vec(
                            self.user_channels(old_user.nickname()),
                        ),
                        in_server: ourself,
                        in_queries: if ourself {
                            broadcast::Queries::All
                        } else {
                            broadcast::Queries::WithNick(
                                old_user.nickname().clone(),
                            )
                        },
                        inner: broadcast::Broadcast::ChangeHost {
                            old_user,
                            new_username: new_username.clone(),
                            new_hostname: new_hostname.clone(),
                            ourself,
                            logged_in: self.logged_in,
                        },
                        time: message.time(),
                    },
                )]);
            }
            Command::Numeric(RPL_VISIBLEHOST, args) => {
                let hostname = ok!(args.get(1));

                if let Some((username, hostname)) = hostname.split_once('@') {
                    self.resolved_user = Some(username.to_string());
                    self.resolved_host = Some(hostname.to_string());
                } else {
                    self.resolved_host = Some(hostname.to_string());
                }
            }
            Command::SETNAME(_realname) => {
                // Real names are not currently stored anywhere, but
                // SETNAME provides an opportunity to update resolved_user
                // and resolved_host.
                let user = ok!(message.user(self.casemapping()));

                let ourself = user.nickname() == self.nickname();

                if ourself {
                    if let Some(username) = user.username() {
                        self.resolved_user = Some(username.to_string());
                    }

                    if let Some(hostname) = user.hostname() {
                        self.resolved_host = Some(hostname.to_string());
                    }
                }
            }
            Command::Numeric(RPL_MONONLINE, args) => {
                let casemapping = self.casemapping();
                let prefix = isupport::get_prefix_or_default(&self.isupport);

                let targets = ok!(args.get(1))
                    .split(',')
                    .filter_map(|target| {
                        let user =
                            User::parse_or_force(target, casemapping, prefix);
                        let entry = self
                            .monitored_users
                            .entry(user.clone())
                            .and_modify(|monitored_user| {
                                monitored_user.online = true;
                            })
                            .or_insert_with(|| MonitoredUser {
                                online: true,
                                automated: false,
                            });
                        (!entry.automated).then_some(user)
                    })
                    .collect::<Vec<_>>();

                let mut events = vec![];

                if !targets.is_empty() {
                    events.push(Event::MonitoredOnline(targets));

                    if let Some(message_with_context) = self.process_message(
                        message,
                        storage,
                        buffers_context,
                        config,
                    ) {
                        events.push(Event::Message(message_with_context));
                    }
                }

                return Ok(events);
            }
            Command::Numeric(RPL_MONOFFLINE, args) => {
                let casemapping = self.casemapping();
                let prefix = isupport::get_prefix_or_default(&self.isupport);

                let targets = ok!(args.get(1))
                    .split(',')
                    .filter_map(|target| {
                        let nick = Nick::from_str(target, casemapping);
                        let entry = self
                            .monitored_users
                            .entry(User::parse_or_force(
                                target,
                                casemapping,
                                prefix,
                            ))
                            .and_modify(|monitored_user| {
                                monitored_user.online = false;
                            })
                            .or_insert_with(|| MonitoredUser {
                                online: false,
                                automated: false,
                            });
                        (!entry.automated).then_some(nick)
                    })
                    .collect::<Vec<_>>();

                let mut events = vec![];

                if !targets.is_empty() {
                    events.push(Event::MonitoredOffline(targets));

                    if let Some(message_with_context) = self.process_message(
                        message,
                        storage,
                        buffers_context,
                        config,
                    ) {
                        events.push(Event::Message(message_with_context));
                    }
                }

                return Ok(events);
            }
            Command::MARKREAD(target, Some(timestamp)) => {
                if let Some(read_marker) = timestamp
                    .strip_prefix("timestamp=")
                    .and_then(|timestamp| timestamp.parse::<ReadMarker>().ok())
                {
                    return Ok(vec![Event::UpdateReadMarker(
                        Target::parse(
                            target,
                            self.chantypes(),
                            self.statusmsg(),
                            self.casemapping(),
                        ),
                        read_marker,
                    )]);
                }
            }
            Command::CHATHISTORY(sub, args) => {
                let mut events = vec![];

                if sub == "TARGETS" {
                    let target = Target::parse(
                        ok!(args.first()),
                        self.chantypes(),
                        self.statusmsg(),
                        self.casemapping(),
                    );

                    let timestamp = ok!(args.get(1));

                    if let Ok(server_time) = timestamp.parse() {
                        // Chathistory is automatically requested when JOIN is
                        // received, so we can filter out unprefixed channels.
                        if match &target {
                            Target::Channel(channel) => {
                                !channel.prefixes().is_empty()
                                    && self.chanmap.contains_key(channel)
                            }
                            Target::Query(_) => true,
                        } {
                            self.request_chathistory_reference(
                                target,
                                storage::ReferenceQuery::Before(server_time),
                                TokenPriority::High,
                                storage,
                            );
                        }

                        if let Some(ChathistoryRequest {
                            subcommand: ChathistorySubcommand::Targets(_, _, _),
                            continuation_message_reference,
                            ..
                        }) = self.chathistory_targets_request.as_mut()
                            && continuation_message_reference
                                .as_ref()
                                .is_none_or(|continuation_message_reference| {
                                    if let MessageReference::Timestamp(
                                        continuation_server_time,
                                    ) = continuation_message_reference
                                    {
                                        server_time > *continuation_server_time
                                    } else {
                                        true
                                    }
                                })
                        {
                            *continuation_message_reference =
                                Some(MessageReference::Timestamp(server_time));
                        }
                    }

                    if self.chathistory_targets_request.is_none()
                        && let Some(message_with_context) = self
                            .process_message(
                                message,
                                storage,
                                buffers_context,
                                config,
                            )
                    {
                        // User requested, save to history
                        events.push(Event::Message(message_with_context));
                    }
                }

                return Ok(events);
            }
            Command::Numeric(RPL_SASLSUCCESS, _) => {
                self.sasl_succeeded = true;
                self.registration_step = RegistrationStep::End;
                self.handle.try_send(command!("CAP", "END"))?;
            }
            Command::Numeric(ERR_SASLFAIL | ERR_SASLTOOLONG, _) => {
                log::warn!("[{}] SASL authentication failed", self.server);

                if self
                    .config
                    .sasl
                    .as_ref()
                    .is_some_and(config::server::Sasl::disconnect_on_failure)
                {
                    log::warn!(
                        "[{}] disconnected in order to protect identity from SASL authentication failure",
                        self.server
                    );

                    return Ok(vec![Event::AuthenticationFailed(Some(
                        "SASL authentication failure".to_string(),
                    ))]);
                }

                self.registration_step = RegistrationStep::End;
                self.handle.try_send(command!("CAP", "END"))?;
            }
            Command::Numeric(RPL_TRYAGAIN, args) => {
                let command = ok!(args.get(1));

                if command == "WHO" {
                    self.who_queue.handle_who_rate_limited(&self.server);

                    if !self.who_queue.any_user_who_request() {
                        // No user request, rate-limited due to WHO polling
                        return Ok(vec![]);
                    }
                }
            }
            Command::Numeric(RPL_ENDOFMOTD | ERR_NOMOTD, _)
                if self.registration_step != RegistrationStep::Complete =>
            {
                // RPL_ENDOFMOTD (or ERR_NOMOTD) is the last required message in
                // the numerics sent on successfully completing the registration
                // process (after RPL_ISUPPORT message(s) are sent).
                // https://modern.ircdocs.horse/#connection-registration
                if self.registration_step != RegistrationStep::End {
                    log::warn!(
                        "[{}] Registration completed while in mode: {:?}",
                        self.server,
                        self.registration_step
                    );
                }

                self.registration_step = RegistrationStep::Complete;

                if let Some(id) = self.server.bouncer_netid()
                    && self.resolved_netid.is_none()
                {
                    // we want to be a bouncer network, but we never connected to one.
                    bail!("Requested bouncer id {id}, but was not connected.");
                }

                // Send nick password & ghost
                if let Some(nick_pass) = self.config.nick_password.clone() {
                    // Try ghost recovery if we couldn't claim our nick
                    if self.config.should_ghost
                        && self.resolved_nick.as_ref().is_some_and(
                            |resolved_nick| {
                                *resolved_nick == self.configured_nick
                            },
                        )
                    {
                        let messages = self
                            .config
                            .ghost_sequence
                            .iter()
                            .map(|sequence| {
                                command!(
                                    "PRIVMSG",
                                    "NickServ",
                                    format!(
                                        "{sequence} {} {nick_pass}",
                                        &self.config.nickname
                                    )
                                )
                            })
                            .map(Into::into)
                            .collect::<Vec<message::Encoded>>();

                        for message in messages {
                            self.send(None, message, TokenPriority::High);
                        }
                    }

                    if let Some(identify_syntax) =
                        &self.config.nick_identify_syntax
                    {
                        match identify_syntax {
                            config::server::IdentifySyntax::PasswordNick => {
                                self.send(
                                    None,
                                    command!(
                                        "PRIVMSG",
                                        "NickServ",
                                        format!(
                                            "IDENTIFY {nick_pass} {}",
                                            &self.config.nickname
                                        )
                                    )
                                    .into(),
                                    TokenPriority::High,
                                );
                            }
                            config::server::IdentifySyntax::NickPassword => {
                                self.send(
                                    None,
                                    command!(
                                        "PRIVMSG",
                                        "NickServ",
                                        format!(
                                            "IDENTIFY {} {nick_pass}",
                                            &self.config.nickname
                                        )
                                    )
                                    .into(),
                                    TokenPriority::High,
                                );
                            }
                        }
                    } else if self.resolved_nick.as_ref().is_some_and(
                        |resolved_nick| *resolved_nick == self.configured_nick,
                    ) {
                        // Use nickname-less identification if possible, since it has
                        // no possible argument order issues.
                        self.send(
                            None,
                            command!(
                                "PRIVMSG",
                                "NickServ",
                                format!("IDENTIFY {nick_pass}")
                            )
                            .into(),
                            TokenPriority::High,
                        );
                    } else {
                        // Default to most common syntax if unknown
                        self.send(
                            None,
                            command!(
                                "PRIVMSG",
                                "NickServ",
                                format!(
                                    "IDENTIFY {} {nick_pass}",
                                    &self.config.nickname
                                )
                            )
                            .into(),
                            TokenPriority::High,
                        );
                    }
                }

                // Send user modestring
                if let (Some(nick), Some(modestring)) =
                    (self.resolved_nick.clone(), self.config.umodes.as_ref())
                {
                    self.send(
                        None,
                        command!("MODE", nick.to_string(), modestring).into(),
                        TokenPriority::High,
                    );
                }

                // Request bouncer networks
                // TODO(pounce) replace this with "bouncer-networks-notify" after the cap handling
                // is cleaned up.
                if self.connection_role() == ConnectionRole::BouncerControl {
                    self.handle
                        .try_send(command!("BOUNCER", "LISTNETWORKS"))?;
                }

                // request metadata
                if self.capabilities.acknowledged(Capability::Metadata) {
                    let mut requested = config
                        .metadata
                        .preferred_key_strs()
                        .map(ToString::to_string)
                        .collect::<Vec<String>>();

                    if let Some(max_subs) =
                        self.capabilities.metadata_max_subs()
                    {
                        requested.truncate(max_subs);
                    }

                    log::debug!(
                        "[{}] Requesting subs: {requested:?}",
                        self.server
                    );

                    if !requested.is_empty() {
                        for key in &requested {
                            self.metadata_sub_requests.insert(key.to_string());
                        }

                        let mut args = vec!["*".to_string(), "SUB".to_string()];
                        args.extend(requested);

                        self.send(
                            None,
                            command("METADATA", args).into(),
                            TokenPriority::High,
                        );
                    }
                }

                let channels = self
                    .config
                    .channels
                    .iter()
                    .filter_map(|channel| {
                        target::Channel::parse(
                            &channel.name,
                            self.chantypes(),
                            self.statusmsg(),
                            self.casemapping(),
                        )
                        .ok()
                    })
                    .collect::<Vec<_>>();

                // The bouncer keeps the upstream channel state.
                if !self.capabilities.acknowledged(Capability::BouncerNetworks)
                {
                    let messages = group_joins(
                        &channels,
                        &self.config.channel_keys,
                        find_target_limit(&self.isupport, "JOIN"),
                    )
                    .map(Into::into)
                    .collect::<Vec<message::Encoded>>();

                    for message in messages {
                        self.send(None, message, TokenPriority::High);
                    }
                }

                if !self.config.monitor.is_empty() {
                    if let Some(isupport::Parameter::MONITOR(monitor_limit)) =
                        self.isupport.get(&isupport::Kind::MONITOR)
                    {
                        let messages = group_add_monitors(
                            &self.config.monitor,
                            *monitor_limit,
                            find_target_limit(&self.isupport, "MONITOR"),
                            &self.server,
                            0,
                        )
                        .map(Into::into)
                        .collect::<Vec<message::Encoded>>();

                        for message in messages {
                            self.send(None, message, TokenPriority::High);
                        }
                    } else {
                        log::warn!(
                            "[{}] Monitor list configured for, but is not supported by the server",
                            self.server,
                        );
                    }
                }

                let events = self
                    .config
                    .queries
                    .iter()
                    .filter_map(|query| {
                        target::Query::parse(
                            &query.name,
                            self.chantypes(),
                            self.statusmsg(),
                            self.casemapping(),
                        )
                        .ok()
                        .map(|query| Event::ShowInSidebar(Target::Query(query)))
                    })
                    .chain(iter::once(Event::OnConnect(on_connect(
                        self.config.clone(),
                        self.nickname(),
                        &self.isupport,
                        &self.capabilities,
                        &self.features,
                        self.filehost(),
                        config,
                    ))))
                    .collect::<Vec<_>>();

                if self.connection_role() != ConnectionRole::BouncerControl
                    && matches!(
                        self.features.version_request,
                        VersionRequest::Need(true)
                    )
                {
                    self.features.version_request = VersionRequest::Sent;

                    self.send(
                        None,
                        command!("VERSION").into(),
                        TokenPriority::Low,
                    );
                }

                if !self.config.metadata.is_empty() {
                    if self.capabilities.acknowledged(Capability::Metadata) {
                        for (key, value) in
                            self.config.metadata.clone().into_iter()
                        {
                            self.send(
                                None,
                                command!(
                                    "METADATA",
                                    self.nickname().to_string(),
                                    "SET",
                                    key.to_str(),
                                    value
                                )
                                .into(),
                                TokenPriority::High,
                            );
                        }
                    } else {
                        log::warn!(
                            "[{}] Metadata configured for, but is not supported by the server",
                            self.server,
                        );
                    }
                }

                if self.capabilities.acknowledged(Capability::Chathistory) {
                    let last_received_at = storage
                        .last_received_chathistory_targets(&self.server)
                        .unwrap_or(Timestamp::UNIX_EPOCH);

                    let subcommand = ChathistorySubcommand::Targets(
                        last_received_at,
                        chathistory_entry_server_time(&message),
                        self.chathistory_limit(),
                    );

                    self.send_chathistory_request(
                        subcommand,
                        TokenPriority::High,
                    );
                }

                return Ok(events);
            }
            Command::Numeric(RPL_VERSION, args) => {
                if matches!(self.features.version_request, VersionRequest::Sent)
                {
                    self.features.version_request = VersionRequest::Need(false);

                    let server_version = ok!(args.get(1));

                    self.features.enable_supported(server_version);

                    return Ok(vec![]);
                }
            }
            Command::METADATA(target, args) => {
                if let [key, _visibility, value] = &args[..] {
                    log::debug!(
                        "[{}] Received metadata [{target}]: {key}={value}",
                        self.server
                    );
                    self.registry.insert(
                        Target::parse(
                            target,
                            self.chantypes(),
                            self.statusmsg(),
                            self.casemapping(),
                        ),
                        key.clone(),
                        value.clone(),
                    );
                }
            }
            Command::Numeric(RPL_KEYVALUE, args) => {
                if let [_, target, key, _visibility, value] = &args[..] {
                    log::debug!(
                        "[{}] Received metadata [{target}]: {key}={value}",
                        self.server
                    );
                    self.registry.insert(
                        Target::parse(
                            target,
                            self.chantypes(),
                            self.statusmsg(),
                            self.casemapping(),
                        ),
                        key.clone(),
                        value.clone(),
                    );
                    return Ok(vec![]);
                }
            }
            Command::FAIL(command, code, context, _) => {
                // a refused request never sends its batch, so clear it here
                if command == "CHATHISTORY"
                    && let Some(context) = context.as_ref()
                {
                    if context
                        .first()
                        .is_some_and(|sub| sub.eq_ignore_ascii_case("TARGETS"))
                    {
                        self.clear_chathistory_request(None);
                    } else if let Some(target) = context.get(1) {
                        let target = Target::parse(
                            target,
                            self.chantypes(),
                            self.statusmsg(),
                            self.casemapping(),
                        );

                        self.clear_chathistory_request(Some(&target));
                    }
                }

                if command == "METADATA"
                    && code == "KEY_INVALID"
                    && let Some(key) =
                        context.as_ref().and_then(|context| context.first())
                    && self.metadata_sub_requests.take(key).is_some()
                {
                    log::info!(
                        "[{}] Metadata {key} not supported by the server",
                        self.server
                    );

                    // Expected as part of requesting keys via METADATA SUB,
                    // hide from the user.
                    return Ok(vec![]);
                }
            }
            Command::Numeric(RPL_METADATASUBOK, args) => {
                for key in args.iter().skip(1) {
                    log::info!(
                        "[{}] Metadata {key} subscription successful",
                        self.server
                    );

                    self.metadata_sub_requests.remove(key);
                }

                return Ok(vec![]);
            }
            Command::Numeric(RPL_METADATASYNCLATER, args) => {
                // args: <Client> <Target> [<RetryAfter>]
                // https://ircv3.net/specs/extensions/metadata#postponed-synchronization
                if let Some(target) = args.get(1) {
                    let target = Target::parse(
                        target,
                        self.chantypes(),
                        self.statusmsg(),
                        self.casemapping(),
                    );

                    // waiting at least <RetryAfter> seconds if provided
                    let retry_after = args
                        .get(2)
                        .and_then(|secs| secs.parse::<u64>().ok())
                        .map_or(Duration::ZERO, Duration::from_secs);

                    // `Instant + Duration` panics on overflow, so a huge server-supplied RetryAfter
                    // would crash the client. Clamp via checked_add.
                    let ready_at =
                        Instant::now().checked_add(retry_after).unwrap_or_else(
                            || Instant::now() + Duration::from_secs(60),
                        );

                    log::debug!(
                        "[{}] Metadata sync postponed for [{target}], retrying in {retry_after:?}",
                        self.server
                    );

                    if !self
                        .metadata_syncs
                        .iter()
                        .any(|sync| sync.target == target)
                    {
                        self.metadata_syncs
                            .push(MetadataSync { target, ready_at });
                    }
                }

                return Ok(vec![]);
            }
            _ => {}
        }

        Ok(self
            .process_message(message, storage, buffers_context, config)
            .map(|message_with_context| {
                if let Some(target) =
                    context.map(Context::into_buffer).map(Destination::from)
                {
                    message_with_context.with_target(target)
                } else {
                    message_with_context
                }
            })
            .into_iter()
            .map(Event::Message)
            .collect())
    }

    fn handle_batch_start(
        &mut self,
        message: &message::Encoded,
        batch_tag: Option<String>,
        label_tag: Option<String>,
        reference: String,
        params: &[String],
        context: Option<Context>,
        storage: &mut storage::Manager,
        buffers_context: &dyn BuffersContext,
        config: &config::Config,
    ) -> Result<Vec<Event>> {
        let mut batch = Batch::new(context);

        batch.chathistory_end =
            message.tags.contains_key("draft/chathistory-end");

        batch.kind = match params.first().map(String::as_str) {
            Some("chathistory") => params.get(1).map(|target| {
                BatchKind::ChathistoryTarget(Target::parse(
                    target,
                    self.chantypes(),
                    self.statusmsg(),
                    self.casemapping(),
                ))
            }),
            Some("draft/chathistory-targets") => {
                Some(BatchKind::ChathistoryTargets)
            }
            Some("draft/multiline") => params.get(1).map(|target| {
                let mut tags = message.tags.clone();
                if let Some(label_tag) = label_tag {
                    tags.insert("label".to_string(), label_tag);
                }
                if let Some(batch_tag) = batch_tag {
                    tags.insert("batch".to_string(), batch_tag);
                }
                BatchKind::Multiline(
                    tags,
                    message.user(self.casemapping()),
                    Target::parse(
                        target,
                        self.chantypes(),
                        self.statusmsg(),
                        self.casemapping(),
                    ),
                    None,
                    String::new(),
                )
            }),
            Some("znc.in/playback") => params.get(1).map(|target| {
                BatchKind::ZncPlayback(Target::parse(
                    target,
                    self.chantypes(),
                    self.statusmsg(),
                    self.casemapping(),
                ))
            }),
            Some("labeled-response") => Some(BatchKind::LabeledResponse),
            Some("soju.im/bouncer-networks") => {
                self.bouncer_network_listing = Some(vec![]);

                Some(BatchKind::BouncerNetworks)
            }
            _ => None,
        };

        self.batches.insert(reference, batch);

        // Prevent batches from growing indefinitely if a server fails to close
        // batches by setting a reasonable limit, then ending the batch that has
        // been updated least recently whenever that limit has been exceeded.
        if self.batches.len() > MAX_OPEN_BATCHES
            && let Some((end_reference, last_updated_at)) = self
                .batches
                .iter()
                .reduce(
                    |(least_recent_reference, least_recent_batch),
                     (reference, batch)| {
                        if batch.last_updated_at
                            < least_recent_batch.last_updated_at
                        {
                            (reference, batch)
                        } else {
                            (least_recent_reference, least_recent_batch)
                        }
                    },
                )
                .map(|(least_recent_reference, least_recent_batch)| {
                    (
                        least_recent_reference.clone(),
                        least_recent_batch.last_updated_at,
                    )
                })
        {
            log::warn!(
                "[{}] {MAX_OPEN_BATCHES} batches already open; closing batch {end_reference} (not updated in {:?})",
                self.server,
                Instant::now().duration_since(last_updated_at),
            );

            return self.handle_batch_end(
                None,
                &end_reference,
                storage,
                buffers_context,
                config,
            );
        }

        Ok(vec![])
    }

    fn handle_batch_end(
        &mut self,
        batch_tag: Option<&str>,
        reference: &str,
        storage: &mut storage::Manager,
        buffers_context: &dyn BuffersContext,
        config: &config::Config,
    ) -> Result<Vec<Event>> {
        if let Some(mut finished) = self.batches.remove(reference) {
            // If nested multiline, assemble into a single
            // message here as it needs to be done before
            // extending into parent batch or finishing as an
            // independent batch.
            if let Some(BatchKind::Multiline(
                tags,
                user,
                target,
                Some(batch_kind),
                text,
            )) = &finished.kind
            {
                let encoded = multiline_encoded(
                    user.as_ref(),
                    *batch_kind,
                    target,
                    text,
                    tags.clone(),
                );

                finished.events.extend(self.handle(
                    encoded,
                    finished.context.clone(),
                    storage,
                    buffers_context,
                    config,
                )?);
            }

            if let Some(BatchKind::BouncerNetworks) = &finished.kind
                && let Some(listed) = self.bouncer_network_listing.take()
            {
                finished.events.push(Event::BouncerNetworksListed(listed));
            }

            if let Some(parent) =
                batch_tag.and_then(|batch| self.batches.get_mut(batch))
            {
                parent.events.extend(finished.events);

                // Ergo treats a multiline message a single
                // message toward the chathistory limit while
                // soju treats it as the number of batch
                // messages;  for our purposes the number of
                // batch messages is the more conservative
                // option.  This is expected to change in the
                // future, for all chathistory implementation to
                // treat a multiline message as a single
                // message.
                parent.size += finished.size;
            } else {
                match &finished.kind {
                    Some(BatchKind::ChathistoryTarget(batch_target)) => {
                        let continuation_subcommand = self
                            .finish_chathistory_request(
                                Some(batch_target),
                                finished.size,
                                finished.chathistory_end,
                            );

                        self.clear_chathistory_request(Some(batch_target));

                        if let Some(continuation_subcommand) =
                            continuation_subcommand
                        {
                            self.send_chathistory_request(
                                continuation_subcommand,
                                TokenPriority::High,
                            );
                        }
                    }
                    Some(BatchKind::ChathistoryTargets) => {
                        let continuation_subcommand = self
                            .finish_chathistory_request(
                                None,
                                finished.size,
                                finished.chathistory_end,
                            );

                        self.clear_chathistory_request(None);

                        if let Some(continuation_subcommand) =
                            continuation_subcommand
                        {
                            self.send_chathistory_request(
                                continuation_subcommand,
                                TokenPriority::High,
                            );
                        } else {
                            storage.update_last_received_chathistory_targets(
                                &self.server,
                                Timestamp::now(),
                            );
                        }
                    }
                    Some(BatchKind::Multiline(_, _, _, _, _))
                    | Some(BatchKind::ZncPlayback(_))
                    | Some(BatchKind::LabeledResponse)
                    | Some(BatchKind::BouncerNetworks)
                    | None => (),
                };

                return Ok(finished.events);
            }
        }

        Ok(vec![])
    }

    fn handle_chathistory(
        &mut self,
        message: message::Encoded,
        target: Target,
        storage: &storage::Manager,
        buffers_context: &dyn BuffersContext,
        config: &config::Config,
    ) -> Vec<Event> {
        if Some(User::from(Nick::from_str("HistServ", self.casemapping())))
            == message.user(self.casemapping())
        {
            // HistServ provides event-playback without event-playback which
            // would require client-side parsing to map appropriately. Avoid
            // that complexity by only providing that functionality via
            // event-playback.
            return vec![];
        }

        if let Some(ChathistoryRequest {
            subcommand,
            continuation_message_reference,
            ..
        }) = self.chathistory_requests.get_mut(&target)
            && continuation_message_reference.is_none()
        {
            match &subcommand {
                ChathistorySubcommand::Latest(_, end_message_reference, _) => {
                    match end_message_reference {
                        None => {}
                        Some(MessageReference::Timestamp(_)) => {
                            if let Some(server_time) = message.server_time() {
                                *continuation_message_reference = Some(
                                    MessageReference::Timestamp(server_time),
                                );
                            }
                        }
                        Some(MessageReference::MessageId(_)) => {
                            if let Some(message_reference) = message
                                .message_id()
                                .map(MessageReference::MessageId)
                            {
                                *continuation_message_reference =
                                    Some(message_reference);
                            }
                        }
                    }
                }
                ChathistorySubcommand::Between(
                    _,
                    start_message_reference,
                    end_message_reference,
                    _,
                ) => match (start_message_reference, end_message_reference) {
                    (
                        MessageReference::Timestamp(start_server_time),
                        MessageReference::Timestamp(_),
                    ) => {
                        if let Some(server_time) = message.server_time()
                            && server_time < *start_server_time
                        {
                            *continuation_message_reference =
                                Some(MessageReference::Timestamp(server_time));
                        }
                    }
                    (
                        MessageReference::MessageId(_),
                        MessageReference::MessageId(_),
                    ) => {
                        if let Some(message_reference) = message
                            .message_id()
                            .map(MessageReference::MessageId)
                        {
                            *continuation_message_reference =
                                Some(message_reference);
                        }
                    }
                    _ => log::debug!(
                        "unexpected message reference pair: {start_message_reference:?} & {end_message_reference:?}"
                    ),
                },
                _ => (),
            }
        }

        match &message.command {
            _ if is_reaction(&message) => self
                .process_reaction(message, config)
                .map(reaction::ReactionWithContext::into_historical)
                .into_iter()
                .map(Event::Reaction)
                .collect(),
            Command::REDACT(_, _, _) => self
                .process_redaction(message)
                .map(redaction::RedactionWithContext::into_historical)
                .into_iter()
                .map(Event::Redaction)
                .collect(),
            Command::NICK(_) | Command::JOIN(_, _) | Command::PART(_, _) => {
                self.process_message(message, storage, buffers_context, config)
                    .map(message::MessageWithContext::into_historical)
                    .into_iter()
                    .map(Event::Message)
                    .collect()
            }
            Command::QUIT(_) => self
                .process_message(message, storage, buffers_context, config)
                .map(|message| message.with_target(target.into()))
                .map(message::MessageWithContext::into_historical)
                .into_iter()
                .map(Event::Message)
                .collect(),
            Command::PRIVMSG(target, text) | Command::NOTICE(target, text) => {
                if ctcp::is_query(text) && !message::is_action(text) {
                    // Ignore historical CTCP queries/responses except for
                    // ACTIONs
                    vec![]
                } else {
                    if let Some(user) = message.user(self.casemapping()) {
                        // If direct message, update query map with user
                        if self.casemapping().normalize(target).as_str()
                            == self.nickname().as_normalized_str()
                        {
                            self.record_query(&target::Query::from(user));
                        }
                    }

                    self.process_message(
                        message,
                        storage,
                        buffers_context,
                        config,
                    )
                    .map(message::MessageWithContext::into_historical)
                    .into_iter()
                    .map(Event::Message)
                    .collect()
                }
            }
            _ => self
                .process_message(message, storage, buffers_context, config)
                .map(message::MessageWithContext::into_historical)
                .into_iter()
                .map(Event::Message)
                .collect(),
        }
    }

    fn handle_multiline(&mut self, message: message::Encoded, batch_tag: &str) {
        if let Some(batch) = self.batches.get_mut(batch_tag)
            && let Some(BatchKind::Multiline(
                _,
                _,
                _,
                ref mut kind,
                ref mut text,
            )) = batch.kind
        {
            match &message.command {
                Command::PRIVMSG(_, message_text) => {
                    if let Some(kind) = kind {
                        if !matches!(kind, MultilineBatchKind::PRIVMSG) {
                            log::warn!(
                                "[{}] Ignoring invalid draft/multiline batch message {message:?}",
                                self.server
                            );

                            return;
                        }

                        if !message.tags.contains_key("draft/multiline-concat")
                        {
                            text.push('\n');
                        }
                    } else {
                        *kind = Some(MultilineBatchKind::PRIVMSG);
                    }

                    text.push_str(message_text.as_str());
                }
                Command::NOTICE(_, message_text) => {
                    if let Some(kind) = kind {
                        if !matches!(kind, MultilineBatchKind::NOTICE) {
                            log::warn!(
                                "[{}] Ignoring invalid draft/multiline batch message {message:?}",
                                self.server
                            );

                            return;
                        }

                        if !message.tags.contains_key("draft/multiline-concat")
                        {
                            text.push('\n');
                        }
                    } else {
                        *kind = Some(MultilineBatchKind::NOTICE);
                    }

                    text.push_str(message_text.as_str());
                }
                _ => log::warn!(
                    "[{}] Ignoring invalid draft/multiline batch message {message:?}",
                    self.server
                ),
            }
        }
    }

    fn handle_znc_playback(
        &mut self,
        message: message::Encoded,
        target: Target,
        storage: &storage::Manager,
        buffers_context: &dyn BuffersContext,
        config: &config::Config,
    ) -> Vec<Event> {
        match &message.command {
            _ if is_reaction(&message) => self
                .process_reaction(message, config)
                .map(reaction::ReactionWithContext::into_historical)
                .into_iter()
                .map(Event::Reaction)
                .collect(),
            Command::REDACT(_, _, _) => self
                .process_redaction(message)
                .map(redaction::RedactionWithContext::into_historical)
                .into_iter()
                .map(Event::Redaction)
                .collect(),
            Command::NICK(_) | Command::JOIN(_, _) | Command::PART(_, _) => {
                self.process_message(message, storage, buffers_context, config)
                    .map(message::MessageWithContext::into_historical)
                    .into_iter()
                    .map(Event::Message)
                    .collect()
            }
            Command::QUIT(_) => self
                .process_message(message, storage, buffers_context, config)
                .map(|message| message.with_target(target.into()))
                .map(message::MessageWithContext::into_historical)
                .into_iter()
                .map(Event::Message)
                .collect(),
            Command::PRIVMSG(target, text) | Command::NOTICE(target, text) => {
                if ctcp::is_query(text) && !message::is_action(text) {
                    // Ignore historical CTCP queries/responses except for
                    // ACTIONs
                    vec![]
                } else {
                    if let Some(user) = message.user(self.casemapping()) {
                        // If direct message, update query map with user
                        if self.casemapping().normalize(target).as_str()
                            == self.nickname().as_normalized_str()
                        {
                            self.record_query(&target::Query::from(user));
                        }
                    }

                    self.process_message(
                        message,
                        storage,
                        buffers_context,
                        config,
                    )
                    .map(message::MessageWithContext::into_historical)
                    .into_iter()
                    .map(Event::Message)
                    .collect()
                }
            }
            _ => self
                .process_message(message, storage, buffers_context, config)
                .map(message::MessageWithContext::into_historical)
                .into_iter()
                .map(Event::Message)
                .collect(),
        }
    }

    fn process_message(
        &self,
        message: message::Encoded,
        storage: &storage::Manager,
        buffers_context: &dyn BuffersContext,
        config: &config::Config,
    ) -> Option<message::MessageWithContext> {
        let message_with_context = message::Message::received(
            message,
            self.nickname(),
            config,
            storage.get_reroute_rules(),
            buffers_context,
            |user, channel| {
                self.resolve_user_attributes(channel, user).cloned()
            },
            |channel| self.users(channel),
            &self.server,
            self.chantypes(),
            self.statusmsg(),
            self.casemapping(),
            self.prefix(),
        );

        if self.notification_blackout.allowed() {
            message_with_context
        } else {
            message_with_context
                .map(message::MessageWithContext::with_notification_prohibited)
        }
    }

    fn process_reaction(
        &self,
        message: message::Encoded,
        config: &config::Config,
    ) -> Option<reaction::ReactionWithContext> {
        let reaction_with_context = reaction::Reaction::received(
            message,
            self.nickname(),
            self.chantypes(),
            self.statusmsg(),
            self.casemapping(),
            config.buffer.channel.message.max_reaction_chars,
        );

        if self.notification_blackout.allowed() {
            reaction_with_context
        } else {
            reaction_with_context.map(
                reaction::ReactionWithContext::with_notification_prohibited,
            )
        }
    }

    fn process_redaction(
        &self,
        message: message::Encoded,
    ) -> Option<redaction::RedactionWithContext> {
        redaction::Redaction::received(
            message,
            self.nickname(),
            self.chantypes(),
            self.statusmsg(),
            self.casemapping(),
        )
    }

    fn send_markread(
        &mut self,
        target: Target,
        read_marker: ReadMarker,
        priority: TokenPriority,
    ) {
        if self.capabilities.acknowledged(Capability::ReadMarker) {
            self.send(
                None,
                command!(
                    "MARKREAD",
                    target.as_str().to_string(),
                    format!("timestamp={read_marker}"),
                )
                .into(),
                priority,
            );
        }
    }

    pub fn chathistory_limit(&self) -> u16 {
        if let Some(isupport::Parameter::CHATHISTORY(server_limit)) =
            self.isupport.get(&isupport::Kind::CHATHISTORY)
            && *server_limit != 0
        {
            return std::cmp::min(*server_limit, CLIENT_CHATHISTORY_LIMIT);
        }

        CLIENT_CHATHISTORY_LIMIT
    }

    pub fn chathistory_message_reference_types(
        &self,
    ) -> &[isupport::MessageReferenceType] {
        if let Some(isupport::Parameter::MSGREFTYPES(message_reference_types)) =
            self.isupport.get(&isupport::Kind::MSGREFTYPES)
        {
            message_reference_types
        } else {
            &[]
        }
    }

    pub fn chathistory_request(
        &self,
        target: &Target,
    ) -> Option<ChathistorySubcommand> {
        self.chathistory_requests
            .get(target)
            .map(|request| request.subcommand.clone())
    }

    pub fn request_older_chathistory(
        &mut self,
        target: Target,
        priority: TokenPriority,
        storage: &mut storage::Manager,
    ) {
        self.request_chathistory_reference(
            target,
            storage::ReferenceQuery::Oldest,
            priority,
            storage,
        );
    }

    pub fn request_latest_chathistory(
        &mut self,
        target: Target,
        priority: TokenPriority,
        storage: &mut storage::Manager,
    ) {
        self.request_chathistory_reference(
            target,
            storage::ReferenceQuery::Before(Timestamp::now()),
            priority,
            storage,
        );
    }

    fn request_chathistory_reference(
        &mut self,
        target: Target,
        query: storage::ReferenceQuery,
        priority: TokenPriority,
        storage: &mut storage::Manager,
    ) {
        if !self.capabilities.acknowledged(Capability::Chathistory)
            || (!matches!(priority, TokenPriority::User)
                && !self.config.automated_chathistory)
            || self.chathistory_lookups.contains_key(&target)
            || self.chathistory_requests.contains_key(&target)
            || self.pending_chathistory_requests.contains_key(&target)
        {
            return;
        }
        let token = Arc::new(());
        self.chathistory_lookups
            .insert(target.clone(), token.clone());
        storage.request_chathistory_reference(ChathistoryLookup {
            server: self.server.clone(),
            target,
            query,
            reference_types: self
                .chathistory_message_reference_types()
                .to_vec(),
            priority,
            token,
        });
    }

    pub fn chathistory_reference_ready(
        &mut self,
        lookup: ChathistoryLookup,
        reference: Option<MessageReference>,
    ) {
        // A new client after reconnect has no matching token. A cancelled or
        // replaced lookup must not consume a newer request for the same target.
        if !self
            .chathistory_lookups
            .get(&lookup.target)
            .is_some_and(|token| Arc::ptr_eq(token, &lookup.token))
        {
            return;
        }
        self.chathistory_lookups.remove(&lookup.target);
        let subcommand = match lookup.query {
            storage::ReferenceQuery::Oldest => {
                // with no local history to anchor on, start from the latest
                match reference {
                    Some(reference) => ChathistorySubcommand::Before(
                        lookup.target,
                        reference,
                        self.chathistory_limit(),
                    ),
                    None => ChathistorySubcommand::Latest(
                        lookup.target,
                        None,
                        self.chathistory_limit(),
                    ),
                }
            }
            storage::ReferenceQuery::Before(_) => {
                ChathistorySubcommand::Latest(
                    lookup.target,
                    reference,
                    self.chathistory_limit(),
                )
            }
        };
        self.send_chathistory_request(subcommand, lookup.priority);
    }

    pub fn send_chathistory_request(
        &mut self,
        subcommand: ChathistorySubcommand,
        priority: TokenPriority,
    ) {
        if self.capabilities.acknowledged(Capability::Chathistory)
            && (matches!(priority, TokenPriority::User)
                || self.config.automated_chathistory)
        {
            if let Some(target) = subcommand.target() {
                if self.pending_chathistory_requests.contains_key(target) {
                    return;
                } else if !self.chathistory_requests.contains_key(target) {
                    let autorequest = !matches!(priority, TokenPriority::User);

                    // If the chathistory request is an automatic request due to
                    // joining a channel, then we want to wait for the channel
                    // users to be initialized (via implicit NAMES on JOIN or
                    // explicit WHO when no-implicit-names is enabled) before
                    // requesting chathistory so that we have as much channel
                    // state as possible when parsing messages.
                    if autorequest
                        && let Some(channel) = target
                            .as_channel()
                            .and_then(|channel| self.chanmap.get_mut(channel))
                        && !channel.users_init
                    {
                        self.pending_chathistory_requests
                            .insert(target.clone(), (subcommand, priority));

                        return;
                    }

                    self.chathistory_requests.insert(
                        target.clone(),
                        ChathistoryRequest {
                            subcommand: subcommand.clone(),
                            requested_at: Instant::now(),
                            autorequest: !matches!(
                                priority,
                                TokenPriority::User
                            ),
                            continuation_message_reference: None,
                        },
                    );
                } else {
                    return;
                }
            } else if self.chathistory_targets_request.is_some() {
                return;
            } else {
                self.chathistory_targets_request = Some(ChathistoryRequest {
                    subcommand: subcommand.clone(),
                    requested_at: Instant::now(),
                    autorequest: !matches!(priority, TokenPriority::User),
                    continuation_message_reference: None,
                });
            }

            match subcommand {
                ChathistorySubcommand::Latest(
                    target,
                    message_reference,
                    limit,
                ) => {
                    let command_message_reference =
                        message_reference.map(|message_reference| {
                            isupport::fuzz_start_message_reference(
                                message_reference,
                            )
                        });

                    log::debug!(
                        "[{}] requesting {limit} latest messages in {target} since {}",
                        self.server,
                        format_optional_message_reference(
                            &command_message_reference
                        ),
                    );

                    self.send(
                        None,
                        command!(
                            "CHATHISTORY",
                            "LATEST",
                            target.to_string(),
                            format_optional_message_reference(
                                &command_message_reference
                            ),
                            limit.to_string(),
                        )
                        .into(),
                        priority,
                    );
                }
                ChathistorySubcommand::Before(
                    target,
                    message_reference,
                    limit,
                ) => {
                    let command_message_reference =
                        isupport::fuzz_end_message_reference(message_reference);

                    log::debug!(
                        "[{}] requesting {limit} messages in {target} before {}",
                        self.server,
                        command_message_reference,
                    );

                    self.send(
                        None,
                        command!(
                            "CHATHISTORY",
                            "BEFORE",
                            target.to_string(),
                            command_message_reference.to_string(),
                            limit.to_string(),
                        )
                        .into(),
                        priority,
                    );
                }
                ChathistorySubcommand::Between(
                    target,
                    start_message_reference,
                    end_message_reference,
                    limit,
                ) => {
                    let (
                        command_start_message_reference,
                        command_end_message_reference,
                    ) = isupport::fuzz_message_reference_range(
                        start_message_reference,
                        end_message_reference,
                    );

                    log::debug!(
                        "[{}] requesting {limit} messages in {target} between {} and {}",
                        self.server,
                        command_start_message_reference,
                        command_end_message_reference,
                    );

                    self.send(
                        None,
                        command!(
                            "CHATHISTORY",
                            "BETWEEN",
                            target.to_string(),
                            command_start_message_reference.to_string(),
                            command_end_message_reference.to_string(),
                            limit.to_string(),
                        )
                        .into(),
                        priority,
                    );
                }
                ChathistorySubcommand::Targets(
                    start_timestamp,
                    end_timestamp,
                    limit,
                ) => {
                    let command_start_message_reference =
                        isupport::MessageReference::Timestamp(start_timestamp);

                    let command_end_message_reference =
                        isupport::MessageReference::Timestamp(end_timestamp);

                    let (
                        command_start_message_reference,
                        command_end_message_reference,
                    ) = isupport::fuzz_message_reference_range(
                        command_start_message_reference,
                        command_end_message_reference,
                    );

                    log::debug!(
                        "[{}] requesting {limit} targets between {} and {}",
                        self.server,
                        command_start_message_reference,
                        command_end_message_reference,
                    );

                    self.send(
                        None,
                        command!(
                            "CHATHISTORY",
                            "TARGETS",
                            command_start_message_reference.to_string(),
                            command_end_message_reference.to_string(),
                            limit.to_string(),
                        )
                        .into(),
                        priority,
                    );
                }
            }
        }
    }

    pub fn clear_chathistory_request(&mut self, target: Option<&Target>) {
        if let Some(target) = target {
            self.chathistory_lookups.remove(target);
            self.chathistory_requests.remove(target);
        } else {
            self.chathistory_targets_request = None;
        }
    }

    fn finish_chathistory_request(
        &mut self,
        target: Option<&Target>,
        size: u16,
        chathistory_end: bool,
    ) -> Option<ChathistorySubcommand> {
        if let Some(ChathistoryRequest {
            subcommand,
            autorequest,
            continuation_message_reference,
            ..
        }) = if let Some(target) = target {
            self.chathistory_requests.get(target)
        } else {
            self.chathistory_targets_request.as_ref()
        } {
            if let Some(target) = target
                && let ChathistorySubcommand::Before(_, _, limit)
                | ChathistorySubcommand::Latest(_, None, limit) = subcommand
            {
                self.chathistory_exhausted
                    .insert(target.clone(), chathistory_end || size < *limit);
            }

            match subcommand {
                ChathistorySubcommand::Latest(
                    target,
                    message_reference,
                    limit,
                ) => {
                    log::debug!(
                        "[{}] received latest {} messages in {} since {}",
                        self.server,
                        size,
                        target,
                        format_optional_message_reference(message_reference),
                    );

                    if let Some(message_reference) = message_reference
                        && let Some(continuation_message_reference) =
                            continuation_message_reference
                        && continuation_message_reference != message_reference
                        && *autorequest
                        && size >= *limit
                        && !chathistory_end
                    {
                        Some(ChathistorySubcommand::Between(
                            target.clone(),
                            continuation_message_reference.clone(),
                            message_reference.clone(),
                            self.chathistory_limit(),
                        ))
                    } else {
                        None
                    }
                }
                ChathistorySubcommand::Before(target, message_reference, _) => {
                    log::debug!(
                        "[{}] received {} messages in {} before {}",
                        self.server,
                        size,
                        target,
                        message_reference,
                    );

                    None
                }
                ChathistorySubcommand::Between(
                    target,
                    start_message_reference,
                    end_message_reference,
                    limit,
                ) => {
                    log::debug!(
                        "[{}] received {} messages in {} between {} and {}",
                        self.server,
                        size,
                        target,
                        start_message_reference,
                        end_message_reference,
                    );

                    if let Some(continuation_message_reference) =
                        continuation_message_reference
                        && continuation_message_reference
                            != end_message_reference
                        && *autorequest
                        && size >= *limit
                        && !chathistory_end
                    {
                        Some(ChathistorySubcommand::Between(
                            target.clone(),
                            continuation_message_reference.clone(),
                            end_message_reference.clone(),
                            self.chathistory_limit(),
                        ))
                    } else {
                        None
                    }
                }
                ChathistorySubcommand::Targets(
                    start_server_time,
                    end_server_time,
                    limit,
                ) => {
                    log::debug!(
                        "[{}] received {} targets between {} and {}",
                        self.server,
                        size,
                        MessageReference::Timestamp(*start_server_time),
                        MessageReference::Timestamp(*end_server_time),
                    );

                    if let Some(MessageReference::Timestamp(
                        continuation_server_time,
                    )) = continuation_message_reference
                        && continuation_server_time != end_server_time
                        && *autorequest
                        && size >= *limit
                        && !chathistory_end
                    {
                        Some(ChathistorySubcommand::Targets(
                            *continuation_server_time,
                            *end_server_time,
                            self.chathistory_limit(),
                        ))
                    } else {
                        None
                    }
                }
            }
        } else {
            None
        }
    }

    pub fn chathistory_exhausted(&self, target: &Target) -> bool {
        self.chathistory_exhausted
            .get(target)
            .copied()
            .unwrap_or_default()
    }

    pub fn channels(&self) -> impl Iterator<Item = &target::Channel> {
        self.chanmap.keys()
    }

    pub fn sidebar_channels<'a>(
        &'a self,
        shown: impl Iterator<Item = &'a target::Channel>,
    ) -> impl Iterator<Item = &'a target::Channel> {
        let order = ChannelOrder::new(
            &self.config,
            self.chantypes(),
            self.casemapping(),
        );

        let unjoined = shown
            .filter(|channel| !self.chanmap.contains_key(*channel))
            .sorted_by(|a, b| order.compare(a, b));

        self.chanmap
            .keys()
            .merge_by(unjoined, move |a, b| order.compare(a, b).is_le())
    }

    pub fn is_joined(&self, channel: &target::Channel) -> bool {
        self.chanmap.contains_key(channel)
    }

    pub fn channel_state(&self, channel: &target::Channel) -> ChannelState {
        if self.is_joined(channel) {
            ChannelState::Joined
        } else if !self.registration_complete() {
            ChannelState::Offline
        } else if self.is_join_pending(channel) {
            ChannelState::Joining
        } else {
            ChannelState::Parted
        }
    }

    fn is_join_pending(&self, channel: &target::Channel) -> bool {
        self.pending_joins.contains_key(channel)
            || self.registration_required_channels.contains(channel)
    }

    fn channel_users_received(&mut self, target_channel: target::Channel) {
        if let Some(client_channel) = self.chanmap.get_mut(&target_channel)
            && !client_channel.users_init
        {
            // If users are not already initialized, then mark as initialized and
            // send any pending chathistory request.

            client_channel.users_init = true;

            if let Some((subcommand, priority)) = self
                .pending_chathistory_requests
                .remove(&Target::Channel(target_channel))
            {
                self.send_chathistory_request(subcommand, priority);
            }
        }
    }

    fn topic<'a>(&'a self, channel: &target::Channel) -> Option<&'a Topic> {
        self.chanmap.get(channel).map(|channel| &channel.topic)
    }

    fn mode<'a>(&'a self, channel: &target::Channel) -> Option<&'a String> {
        self.chanmap
            .get(channel)
            .and_then(|channel| channel.mode.as_ref())
    }

    fn resolve_user_attributes<'a>(
        &'a self,
        channel: &target::Channel,
        user: &User,
    ) -> Option<&'a User> {
        self.chanmap
            .get(channel)
            .and_then(|channel| channel.users.resolve(user))
    }

    pub fn users<'a>(
        &'a self,
        channel: &target::Channel,
    ) -> Option<&'a ChannelUsers> {
        self.chanmap.get(channel).map(|chanimpl| &chanimpl.users)
    }

    pub fn channel_typing_users(
        &self,
        channel: &target::Channel,
    ) -> Vec<String> {
        let mut users = self
            .chanmap
            .get(channel)
            .map(|channel| {
                channel
                    .typing
                    .iter()
                    .filter(|(_, updated_at)| !is_typing_expired(**updated_at))
                    .map(|(nick, _)| nick.to_string())
                    .collect_vec()
            })
            .unwrap_or_default();

        users.sort_unstable();
        users
    }

    pub fn has_channel_typing_users(&self, channel: &target::Channel) -> bool {
        self.chanmap.get(channel).is_some_and(|channel| {
            channel
                .typing
                .values()
                .any(|updated_at| !is_typing_expired(*updated_at))
        })
    }

    pub fn has_any_channel_typing_users(&self) -> bool {
        self.chanmap.values().any(|channel| {
            channel
                .typing
                .values()
                .any(|updated_at| !is_typing_expired(*updated_at))
        })
    }

    pub fn query_typing_users(&self, query: &target::Query) -> Vec<String> {
        self.querymap
            .get(query)
            .and_then(|query_state| query_state.typing)
            .filter(|updated_at| !is_typing_expired(*updated_at))
            .map(|_| vec![query.as_str().to_string()])
            .unwrap_or_default()
    }

    pub fn has_query_typing_users(&self, query: &target::Query) -> bool {
        self.querymap
            .get(query)
            .and_then(|query_state| query_state.typing)
            .is_some_and(|updated_at| !is_typing_expired(updated_at))
    }

    pub fn has_any_query_typing_users(&self) -> bool {
        self.querymap.values().any(|query_state| {
            query_state
                .typing
                .is_some_and(|updated_at| !is_typing_expired(updated_at))
        })
    }

    fn user_channels(&self, nick: &Nick) -> Vec<target::Channel> {
        self.chanmap
            .iter()
            .filter(|(_, chan)| chan.users.get_by_nick(nick).is_some())
            .map(|(t, _)| t)
            .cloned()
            .collect()
    }

    fn resolve_query<'a>(
        &'a self,
        query: &target::Query,
    ) -> Option<&'a target::Query> {
        self.querymap
            .get_key_value(query)
            .map(|(stored_query, query_state)| {
                query_state.query.as_ref().unwrap_or(stored_query)
            })
    }

    fn record_query(&mut self, query: &target::Query) {
        self.querymap.entry(query.clone()).or_default().query =
            Some(query.clone());
    }

    fn update_channel_typing(
        &mut self,
        channel: &target::Channel,
        nick: &Nick,
    ) {
        if let Some(channel) = self.chanmap.get_mut(channel) {
            prune_expired_typing(&mut channel.typing);
            channel.typing.insert(nick.to_owned(), Instant::now());
        }
    }

    fn clear_channel_typing(&mut self, channel: &target::Channel, nick: &Nick) {
        if let Some(channel) = self.chanmap.get_mut(channel) {
            prune_expired_typing(&mut channel.typing);
            channel.typing.remove(nick);
        }
    }

    fn update_query_typing(&mut self, query: &target::Query) {
        self.querymap.entry(query.clone()).or_default().typing =
            Some(Instant::now());
    }

    fn clear_query_typing(&mut self, query: &target::Query) {
        if let Some(query_state) = self.querymap.get_mut(query) {
            query_state.typing = None;
        }
    }

    fn message_channel_target(
        &self,
        command: &Command,
    ) -> Option<target::Channel> {
        let target = match command {
            Command::TAGMSG(target)
            | Command::PRIVMSG(target, _)
            | Command::NOTICE(target, _) => target,
            _ => return None,
        };

        target::Channel::parse(
            target,
            self.chantypes(),
            self.statusmsg(),
            self.casemapping(),
        )
        .ok()
    }

    fn message_query_target(&self, command: &Command) -> Option<target::Query> {
        let target = match command {
            Command::TAGMSG(target)
            | Command::PRIVMSG(target, _)
            | Command::NOTICE(target, _) => target,
            _ => return None,
        };

        target::Query::parse(
            target,
            self.chantypes(),
            self.statusmsg(),
            self.casemapping(),
        )
        .ok()
    }

    fn handle_channel_typing_tagmsg(
        &mut self,
        channel: &target::Channel,
        nick: &Nick,
        typing: Option<&str>,
    ) {
        match typing {
            Some("active") => self.update_channel_typing(channel, nick),
            Some("done") => self.clear_channel_typing(channel, nick),
            _ => {}
        }
    }

    fn handle_query_typing_tagmsg(
        &mut self,
        query: &target::Query,
        typing: Option<&str>,
    ) {
        match typing {
            Some("active") => self.update_query_typing(query),
            Some("done") => self.clear_query_typing(query),
            _ => {}
        }
    }

    pub fn nickname(&self) -> &Nick {
        // TODO: Fallback nicks
        self.resolved_nick.as_ref().unwrap_or(&self.configured_nick)
    }

    pub fn tick(&mut self, now: Instant) -> Result<()> {
        match self.notification_blackout {
            NotificationBlackout::Blackout(instant) => {
                if now.duration_since(instant) >= HIGHLIGHT_BLACKOUT_INTERVAL {
                    self.notification_blackout =
                        NotificationBlackout::Receiving;
                }
            }
            NotificationBlackout::Receiving => {}
        }

        self.chanmap
            .values_mut()
            .for_each(|channel| prune_expired_typing(&mut channel.typing));

        self.pending_joins
            .retain(|_, sent_at| now.duration_since(*sent_at) < JOIN_TIMEOUT);

        for (message, priority) in self.who_queue.tick(
            &self.server,
            &self.capabilities,
            &self.isupport,
            &now,
        ) {
            self.send(None, message, priority);
        }

        self.mode_requests.retain(|mode_request| {
            if let ModeStatus::Requested(instant)
            | ModeStatus::Received(instant) = mode_request.status
                && now.duration_since(instant) >= MODE_REQUEST_TIMEOUT
            {
                false
            } else {
                true
            }
        });

        let mut mode_requests = Vec::new();

        for mode_request in self.mode_requests.iter_mut() {
            if let ModeStatus::Joined(joined_at) = mode_request.status
                && now.duration_since(joined_at) > MODE_REQUEST_DELAY
            {
                mode_request.status = ModeStatus::Requested(Instant::now());
                mode_requests
                    .push(command!("MODE", mode_request.channel.to_string()));
            }
        }

        for mode_request in mode_requests {
            self.send(None, mode_request.into(), TokenPriority::Low);
        }

        // NOTE(pounce): change to `BinaryHeap::pop_if` when stabilized
        while let Some(sync) = self.metadata_syncs.peek_mut().and_then(|sync| {
            (sync.ready_at <= now).then_some(PeekMut::pop(sync))
        }) {
            log::debug!(
                "[{}] Sending METADATA SYNC for [{}]",
                self.server,
                sync.target
            );
            self.send(
                None,
                command!("METADATA", sync.target.to_string(), "SYNC").into(),
                TokenPriority::Low,
            );
        }

        self.chathistory_requests.retain(|_, chathistory_request| {
            now.duration_since(chathistory_request.requested_at)
                < CHATHISTORY_REQUEST_TIMEOUT
        });

        if let Some(ref mut anti_flood) = self.anti_flood {
            anti_flood.add_permits(now.into());

            for message in anti_flood.acquire_tokens() {
                if let Err(e) = self.handle.try_send(message.into()) {
                    log::warn!("[{}] Error sending message: {e}", self.server);
                }
            }
        }

        Ok(())
    }

    pub fn casemapping(&self) -> isupport::CaseMap {
        isupport::get_casemapping_or_default(&self.isupport)
    }

    pub fn chanmodes(&self) -> &[isupport::ModeKind] {
        isupport::get_chanmodes_or_default(&self.isupport)
    }

    pub fn chantypes(&self) -> &[char] {
        isupport::get_chantypes_or_default(&self.isupport)
    }

    pub fn prefix(&self) -> &[isupport::PrefixMap] {
        isupport::get_prefix_or_default(&self.isupport)
    }

    pub fn statusmsg(&self) -> &[char] {
        isupport::get_statusmsg_or_default(&self.isupport)
    }

    pub fn filehost(&self) -> Option<&str> {
        if !self.config.filehost.enabled {
            return None;
        }

        self.config
            .filehost
            .override_url
            .as_deref()
            .or_else(|| isupport::get_filehost(&self.isupport))
    }

    pub fn safelist(&self) -> bool {
        self.isupport.contains_key(&isupport::Kind::SAFELIST)
    }

    fn supports_typing(&self) -> bool {
        self.capabilities.acknowledged(Capability::MessageTags)
    }

    fn can_send_typing(&self) -> bool {
        self.capabilities.acknowledged(Capability::MessageTags)
            && isupport::is_client_tag_allowed(&self.isupport, "typing")
    }

    fn show_typing(&self) -> bool {
        self.supports_typing()
            && self.config.typing.show.is_some_and(|show| show)
    }

    fn share_typing(&self) -> bool {
        self.can_send_typing()
            && self.config.typing.share.is_some_and(|share| share)
    }

    fn can_send_reactions(&self) -> bool {
        self.can_send_replies()
            && isupport::is_client_tag_allowed(&self.isupport, "draft/react")
    }

    fn can_send_unreactions(&self) -> bool {
        self.can_send_replies()
            && isupport::is_client_tag_allowed(&self.isupport, "draft/unreact")
    }

    fn can_send_replies(&self) -> bool {
        self.capabilities.acknowledged(Capability::MessageTags)
            && (isupport::is_client_tag_allowed(&self.isupport, "draft/reply")
                || isupport::is_client_tag_allowed(&self.isupport, "reply"))
    }

    fn can_send_mentions(&self) -> bool {
        self.capabilities.acknowledged(Capability::MessageTags)
            && isupport::is_client_tag_allowed(&self.isupport, "draft/mentions")
    }

    fn apply_mentions_policy(&self, message: &mut message::Encoded) {
        if !self.can_send_mentions() {
            message.remove_mentions();

            return;
        }

        // +draft/mentions: Every PRIVMSG and NOTICE must carry the mentions
        // tag, even if there are no mentions.  messages inside a batch inherit
        // the tag from the opening BATCH instead.
        let carries_mentions = match &message.command {
            Command::PRIVMSG(..) | Command::NOTICE(..) => {
                !message.tags.contains_key("batch")
            }
            Command::BATCH(reference, params) => {
                reference.starts_with('+')
                    && params
                        .first()
                        .is_some_and(|kind| kind == "draft/multiline")
            }
            _ => false,
        };

        if carries_mentions && !message.tags.contains_key("+draft/mentions") {
            message.set_mentions(&[]);
        }
    }

    fn can_redact(&self) -> bool {
        self.capabilities.acknowledged(Capability::MessageTags)
            && self.capabilities.acknowledged(Capability::MessageRedaction)
    }

    pub fn is_channel(&self, target: &str) -> bool {
        proto::is_channel(target, self.chantypes())
    }

    // Known bytes or a reasonable, conservative estimate of
    // ':nick!user@host ' that must be prepended to relay a
    // PRIVMSG/NOTICE, plus a safety buffer of 10 bytes
    pub fn relay_bytes(&self) -> usize {
        self.nickname().as_str().len()
            + if let Some(resolved_user) = &self.resolved_user {
                resolved_user.len()
            } else if let Some(isupport::Parameter::USERLEN(max_len)) =
                self.isupport.get(&isupport::Kind::USERLEN)
            {
                *max_len as usize
            } else {
                32
            }
            + if let Some(resolved_host) = &self.resolved_host {
                resolved_host.len()
            } else if let Some(isupport::Parameter::HOSTLEN(max_len)) =
                self.isupport.get(&isupport::Kind::HOSTLEN)
            {
                *max_len as usize
            } else {
                64
            }
            + 14
    }

    pub fn multiline_limits(&self) -> Option<MultilineLimits> {
        self.capabilities.multiline_limits()
    }

    pub fn prioritize_who_poll(&mut self, channel: &target::Channel) {
        self.who_queue.prioritize_who_poll(&self.server, channel);
    }

    pub fn deprioritize_who_poll(&mut self, channel: &target::Channel) {
        self.who_queue.deprioritize_who_poll(&self.server, channel);
    }

    pub fn has_isupport_monitor(&self) -> bool {
        self.isupport.contains_key(&isupport::Kind::MONITOR)
    }

    pub fn is_monitored_user(&self, user: &User) -> bool {
        self.monitored_users.contains_key(user)
    }

    pub fn is_monitored_user_online(&self, user: &User) -> bool {
        // falling back to assume nick is `online` if we don't have monitor support
        !self.has_isupport_monitor()
            || self
                .monitored_users
                .get(user)
                .is_some_and(|monitored_user| monitored_user.online)
    }

    pub fn is_monitored_user_manual(&self, user: &User) -> bool {
        self.monitored_users
            .get(user)
            .is_some_and(|monitored_user| !monitored_user.automated)
    }

    pub fn is_monitored_user_automated(&self, user: &User) -> bool {
        self.monitored_users
            .get(user)
            .is_some_and(|monitored_user| monitored_user.automated)
    }

    pub fn add_monitored_user_automated(&mut self, user: &User) {
        // only add automated if not monitored at all
        if self.has_isupport_monitor() && !self.is_monitored_user(user) {
            self.monitored_users.insert(
                user.clone(),
                MonitoredUser {
                    online: self.is_monitored_user_online(user),
                    automated: true,
                },
            );
            self.send(
                None,
                command!("MONITOR", "+", user.as_normalized_str()).into(),
                TokenPriority::Low,
            );
        }
    }

    pub fn remove_monitored_user_automated(&mut self, user: &User) {
        // only remove if monitor was added as automated
        if self.has_isupport_monitor() && self.is_monitored_user_automated(user)
        {
            self.monitored_users.remove(user);
            self.send(
                None,
                command!("MONITOR", "-", user.as_normalized_str()).into(),
                TokenPriority::Low,
            );
        }
    }
}

// same sort as `Client::sidebar_channels` for servers w/o a connection (no isupport)
pub fn offline_sidebar_channels<'a>(
    config: &config::server::Server,
    channels: impl Iterator<Item = &'a target::Channel>,
) -> impl Iterator<Item = &'a target::Channel> {
    let order = ChannelOrder::new(
        config,
        isupport::DEFAULT_CHANTYPES,
        isupport::CaseMap::default(),
    );

    channels.sorted_by(|a, b| order.compare(a, b))
}

// `compare_channels` with configured channels normalized once, for sorting per frame
struct ChannelOrder<'a> {
    config: &'a config::server::Server,
    chantypes: &'a [char],
    casemapping: isupport::CaseMap,
    positions: Option<HashMap<String, usize>>,
}

impl<'a> ChannelOrder<'a> {
    fn new(
        config: &'a config::server::Server,
        chantypes: &'a [char],
        casemapping: isupport::CaseMap,
    ) -> Self {
        let positions = matches!(
            config.order_channels_by,
            Some(config::sidebar::OrderChannelsBy::Config)
        )
        .then(|| {
            // reversed so the first position wins, same as `position`
            config
                .channels
                .iter()
                .enumerate()
                .rev()
                .map(|(pos, channel)| {
                    (casemapping.normalize(&channel.name), pos)
                })
                .collect()
        });

        Self {
            config,
            chantypes,
            casemapping,
            positions,
        }
    }

    fn compare(&self, a: &target::Channel, b: &target::Channel) -> Ordering {
        let (a, b) = (a.as_normalized_str(), b.as_normalized_str());

        match &self.positions {
            Some(positions) => compare_channel_positions(
                self.chantypes,
                positions.get(a).copied(),
                positions.get(b).copied(),
                a,
                b,
            ),
            None => compare_channels(
                self.config,
                self.chantypes,
                self.casemapping,
                a,
                b,
            ),
        }
    }
}

fn compare_channels_default(chantypes: &[char], a: &str, b: &str) -> Ordering {
    let (Some(a_chantype), Some(b_chantype)) =
        (a.chars().next(), b.chars().next())
    else {
        return a.cmp(b);
    };

    if [a_chantype, b_chantype]
        .iter()
        .all(|c| chantypes.contains(c))
    {
        let ord = a
            .trim_start_matches(a_chantype)
            .cmp(b.trim_start_matches(b_chantype));
        if ord != Ordering::Equal {
            return ord;
        }
    }

    a.cmp(b)
}

fn compare_channels(
    config: &config::server::Server,
    chantypes: &[char],
    casemapping: isupport::CaseMap,
    a: &str,
    b: &str,
) -> Ordering {
    match config.order_channels_by {
        /*
         * If config.sidebar.order_channels_by is `name` (default), this will sort channels together
         * which have similar names when the chantype prefix (sometimes multiplied) is removed.
         *   e.g., '#chat', '##chat-offtopic' and '&chat-local' all get sorted together instead of
         *   in wildly different places.
         */
        None => compare_channels_default(chantypes, a, b),
        Some(config::sidebar::OrderChannelsBy::Name) => {
            compare_channels_default(chantypes, a, b)
        }
        /*
         * If config.sidebar.order_channels_by is `name-and-prefix`, this will sort channels
         * alphabetically by their full name including the prefix symbols. e.g., '#chat' and '##chat'
         * will be in different sections of the list.
         */
        Some(config::sidebar::OrderChannelsBy::NameAndPrefix) => a.cmp(b),
        /*
         * If config.sidebar.order_channels_by is `config`, this will sort channels based on your
         * config.server.<server_name>.channels. Anything not in this list is sorted by `name` (default).
         */
        Some(config::sidebar::OrderChannelsBy::Config) => {
            let a_pos = config
                .channels
                .iter()
                .position(|channel| casemapping.normalize(&channel.name) == a);
            let b_pos = config
                .channels
                .iter()
                .position(|channel| casemapping.normalize(&channel.name) == b);
            compare_channel_positions(chantypes, a_pos, b_pos, a, b)
        }
    }
}

fn compare_channel_positions(
    chantypes: &[char],
    a_pos: Option<usize>,
    b_pos: Option<usize>,
    a: &str,
    b: &str,
) -> Ordering {
    match (a_pos, b_pos) {
        (Some(a_pos), Some(b_pos)) => a_pos.cmp(&b_pos),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => compare_channels_default(chantypes, a, b),
    }
}

fn is_reaction(message: &message::Encoded) -> bool {
    matches!(message.command, Command::PRIVMSG(..) | Command::TAGMSG(..))
        && message.in_reply_to().is_some()
        && (message.tags.contains_key("+draft/react")
            || message.tags.contains_key("+draft/unreact"))
}

#[derive(Debug)]
enum NotificationBlackout {
    Blackout(Instant),
    Receiving,
}

impl NotificationBlackout {
    fn allowed(&self) -> bool {
        match self {
            NotificationBlackout::Blackout(_) => false,
            NotificationBlackout::Receiving => true,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Context {
    Buffer(buffer::Upstream),
    PrivmsgOrNotice(buffer::Upstream, Option<LabeledResponseContext>),
}

impl Context {
    fn new(
        message: &message::Encoded,
        buffer: buffer::Upstream,
        label: Option<&str>,
        server_time_tracking: Option<&mut ServerTimeTracking>,
    ) -> Self {
        match &message.command {
            Command::PRIVMSG(_, _) | Command::NOTICE(_, _) => {
                Self::PrivmsgOrNotice(
                    buffer,
                    label.map(|label| {
                        LabeledResponseContext::new(server_time_tracking, label)
                    }),
                )
            }
            Command::BATCH(_, params)
                if params.iter().any(|param| {
                    param == "draft/multiline" || param == "labeled-response"
                }) =>
            {
                Self::PrivmsgOrNotice(
                    buffer,
                    label.map(|label| {
                        LabeledResponseContext::new(server_time_tracking, label)
                    }),
                )
            }
            _ => Self::Buffer(buffer),
        }
    }

    fn into_buffer(self) -> buffer::Upstream {
        match self {
            Context::Buffer(buffer) => buffer,
            Context::PrivmsgOrNotice(buffer, _) => buffer,
        }
    }

    fn labeled_response_context(&self) -> Option<&LabeledResponseContext> {
        match self {
            Context::PrivmsgOrNotice(_, labeled_response_context) => {
                labeled_response_context.as_ref()
            }
            Context::Buffer(_) => None,
        }
    }
}

impl From<Context> for Option<LabeledResponseContext> {
    fn from(context: Context) -> Option<LabeledResponseContext> {
        match context {
            Context::PrivmsgOrNotice(_, labeled_response_context) => {
                labeled_response_context
            }
            Context::Buffer(_) => None,
        }
    }
}

#[derive(Debug)]
pub enum BatchKind {
    ChathistoryTarget(Target),
    ChathistoryTargets,
    Multiline(
        Tags,
        Option<User>,
        Target,
        Option<MultilineBatchKind>,
        String,
    ),
    ZncPlayback(Target),
    LabeledResponse,
    BouncerNetworks,
}

impl BatchKind {
    pub fn target(&self) -> Option<Target> {
        match self {
            Self::ChathistoryTarget(batch_target)
            | Self::Multiline(_, _, batch_target, _, _)
            | Self::ZncPlayback(batch_target) => Some(batch_target.clone()),
            Self::ChathistoryTargets
            | Self::LabeledResponse
            | Self::BouncerNetworks => None,
        }
    }
}

#[derive(Debug)]
pub struct Batch {
    context: Option<Context>,
    events: Vec<Event>,
    kind: Option<BatchKind>,
    size: u16,
    chathistory_end: bool,
    last_updated_at: Instant,
}

impl Batch {
    fn new(context: Option<Context>) -> Self {
        Self {
            context,
            events: vec![],
            kind: None,
            size: 0,
            chathistory_end: false,
            last_updated_at: Instant::now(),
        }
    }
}

fn generate_label() -> String {
    Timestamp::now().as_nanosecond().to_string()
}

fn generate_batch_reference_tag() -> String {
    Timestamp::now().as_nanosecond().to_string()
}

fn prune_expired_typing(typing: &mut HashMap<Nick, Instant>) {
    typing.retain(|_, updated_at| !is_typing_expired(*updated_at));
}

fn is_typing_expired(updated_at: Instant) -> bool {
    updated_at.elapsed() >= TYPING_TIMEOUT
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RegistrationStep {
    Start,
    List,
    Req,
    Sasl,
    End,
    Complete,
}

#[derive(Debug, Default)]
pub struct Channel {
    pub users: ChannelUsers,
    pub users_init: bool,
    pub topic: Topic,
    pub mode: Option<String>,
    pub typing: HashMap<Nick, Instant>,
}

impl Channel {
    pub fn update_user_status(
        &mut self,
        user: &str,
        flags: &str,
        casemapping: isupport::CaseMap,
        bot_mode_char: Option<char>,
    ) {
        let user = User::from(Nick::from_str(user, casemapping));

        let away = flags.chars().next().and_then(|away_flag| {
            // H = Here, G = gone (away)
            match away_flag {
                'G' => Some(true),
                'H' => Some(false),
                _ => None,
            }
        });

        let bot = bot_mode_char.map(|bot_char| flags.contains(bot_char));

        self.users.update_user(&user, away, bot);
    }

    pub fn update_user_accountname(
        &mut self,
        user: &str,
        accountname: &str,
        casemapping: isupport::CaseMap,
    ) {
        let user = User::from(Nick::from_str(user, casemapping));

        if let Some(user) = self.users.take(&user) {
            self.users.insert(user.with_accountname(accountname));
        }
    }
}

#[derive(Debug, Default)]
pub struct QueryState {
    pub query: Option<target::Query>,
    pub typing: Option<Instant>,
}

#[derive(Default, Debug, Clone)]
pub struct Topic {
    pub content: Option<message::Content>,
    pub raw: Option<String>,
    pub who: Option<User>,
    pub time: Option<Timestamp>,
}

#[derive(Debug, Clone)]
pub struct ModeRequest {
    pub channel: target::Channel,
    pub status: ModeStatus,
}

#[derive(Debug, Clone)]
pub enum ModeStatus {
    Joined(Instant),
    Requested(Instant),
    Received(Instant),
}

#[derive(Debug, Clone)]
pub struct MetadataSync {
    pub target: Target,
    pub ready_at: Instant,
}

// A reverse order on ready_at, so we get a min-heap
impl Ord for MetadataSync {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .ready_at
            .cmp(&self.ready_at)
            .then(self.target.cmp(&other.target))
    }
}

impl PartialOrd for MetadataSync {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for MetadataSync {
    fn eq(&self, other: &Self) -> bool {
        self.ready_at == other.ready_at && self.target == other.target
    }
}

impl Eq for MetadataSync {}

fn group_capability_requests<'a>(
    capabilities: &'a [Cow<'static, str>],
) -> impl Iterator<Item = proto::Message> + 'a {
    const MAX_LEN: usize = proto::format::BYTE_LIMIT - b"CAP REQ :\r\n".len();

    capabilities
        .iter()
        .scan(0, |count, capability| {
            // Capability + a space
            *count += capability.len() + 1;

            let chunk = *count / MAX_LEN;

            Some((chunk, capability))
        })
        .into_group_map()
        .into_values()
        .map(|capabilities| {
            command!("CAP", "REQ", capabilities.into_iter().join(" "))
        })
}

/// Group channels together into as few JOIN messages as possible
fn group_joins<'a>(
    channels: &'a [target::Channel],
    keys: &'a HashMap<String, String>,
    target_limit: Option<u16>,
) -> impl Iterator<Item = proto::Message> + 'a {
    const MAX_LEN: usize = proto::format::BYTE_LIMIT - b"JOIN \r\n".len();

    let (without_keys, with_keys): (Vec<_>, Vec<_>) =
        channels.iter().partition_map(|channel| {
            keys.get(channel.as_str())
                .map_or(Either::Left(channel), |key| {
                    Either::Right((channel, key))
                })
        });

    let joins_without_keys = without_keys
        .into_iter()
        .scan((0, 0, 0), |(char_count, target_count, chunk), channel| {
            // Channel + a comma
            *char_count += channel.as_str().len() + 1;
            *target_count += 1;

            if *char_count > MAX_LEN
                || target_limit
                    .is_some_and(|target_limit| *target_count > target_limit)
            {
                *chunk += 1;

                *char_count = channel.as_str().len() + 1;
                *target_count = 1;
            }

            Some((*chunk, channel))
        })
        .into_group_map()
        .into_values()
        .map(|channels| command!("JOIN", channels.into_iter().join(",")));

    let joins_with_keys = with_keys
        .into_iter()
        .scan(
            (0, 0, 0),
            |(char_count, target_count, chunk), (channel, key)| {
                // Channel + key + a comma for each
                *char_count += channel.as_str().len() + key.len() + 2;
                *target_count += 1;

                if *char_count > MAX_LEN
                    || target_limit.is_some_and(|target_limit| {
                        *target_count > target_limit
                    })
                {
                    *chunk += 1;

                    *char_count = channel.as_str().len() + key.len() + 2;
                    *target_count = 1;
                }

                Some((*chunk, (channel, key)))
            },
        )
        .into_group_map()
        .into_values()
        .map(|values| {
            command!(
                "JOIN",
                values.iter().map(|(c, _)| c).join(","),
                values.iter().map(|(_, k)| k).join(",")
            )
        });

    joins_without_keys.chain(joins_with_keys)
}

fn group_add_monitors<'a>(
    users: &'a [String],
    monitor_limit: Option<u16>,
    target_limit: Option<u16>,
    server: &Server,
    num_existing_monitors: usize,
) -> impl Iterator<Item = proto::Message> + 'a {
    const MAX_LEN: usize = proto::format::BYTE_LIMIT - b"MONITOR + \r\n".len();

    if let Some(monitor_limit) = monitor_limit.map(usize::from) {
        let total_monitor_count = users.len() + num_existing_monitors;
        let remove_target_count = total_monitor_count.saturating_sub(monitor_limit);
        if remove_target_count > 0 {
            log::warn!(
                "[{server}] More users in monitor list than permitted by the server \
                      ({total_monitor_count} users in monitor list, {monitor_limit} permitted)",
            );
        }

        users.iter().take(users.len().saturating_sub(remove_target_count))
    } else {
        users.iter().take(users.len())
    }
    .scan((0, 0, 0), |(char_count, target_count, chunk), target| {
        // Target + a comma
        *char_count += target.len() + 1;
        *target_count += 1;

        if *char_count > MAX_LEN
            || target_limit
                .is_some_and(|target_limit| *target_count > target_limit)
        {
            *chunk += 1;

            *char_count = target.len() + 1;
            *target_count = 1;
        }

        Some((*chunk, target))
    })
    .into_group_map()
    .into_values()
    .map(|targets| command!("MONITOR", "+", targets.into_iter().join(",")))
}

fn group_remove_monitors<'a>(
    users: &'a [String],
    target_limit: Option<u16>,
) -> impl Iterator<Item = proto::Message> + 'a {
    const MAX_LEN: usize = proto::format::BYTE_LIMIT - b"MONITOR + \r\n".len();

    users
        .iter()
        .take(users.len())
        .scan((0, 0, 0), |(char_count, target_count, chunk), target| {
            // Target + a comma
            *char_count += target.len() + 1;
            *target_count += 1;

            if *char_count > MAX_LEN
                || target_limit
                    .is_some_and(|target_limit| *target_count > target_limit)
            {
                *chunk += 1;

                *char_count = target.len() + 1;
                *target_count = 1;
            }

            Some((*chunk, target))
        })
        .into_group_map()
        .into_values()
        .map(|targets| command!("MONITOR", "-", targets.into_iter().join(",")))
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Compression(#[from] compression::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    SerdeJson(#[from] serde_json::Error),
    #[error(transparent)]
    Target(#[from] target::ParseError),
    #[error(transparent)]
    BouncerNetwork(#[from] bouncer::Error),
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use futures::channel::mpsc;
    use irc::proto;

    use super::*;
    use crate::buffer::BuffersContextSnapshot;

    fn test_client(nickname: &str) -> Client {
        let (sender, _) = mpsc::channel(1);

        Client::new(
            Server::from(Arc::<str>::from("test")),
            Arc::new(config::Server {
                nickname: nickname.to_string(),
                ..Default::default()
            }),
            sender,
        )
    }

    fn query(target: &str) -> target::Query {
        target::Query::parse(
            target,
            isupport::DEFAULT_CHANTYPES,
            &[],
            isupport::CaseMap::default(),
        )
        .unwrap()
    }

    #[test]
    fn resolve_query_uses_querymap_casing() {
        let mut client = test_client("tester");
        let canonical = query("FooBar");

        client.querymap.entry(canonical.clone()).or_default();

        assert_eq!(client.resolve_query(&query("foobar")), Some(&canonical));
    }

    #[test]
    fn chathistory_multiline_batch_assembles_into_single_message() {
        let mut client = test_client("tester");
        let mut history = storage::Manager::test();
        let buffers_context = BuffersContextSnapshot::empty();
        let config = config::Config::default();

        let alice = proto::Source::User(proto::User {
            nickname: "alice".to_string(),
            username: Some("alice".to_string()),
            hostname: Some("example.test".to_string()),
        });
        let server = proto::Source::Server("irc.test".to_string());

        // BATCH +1 chathistory #test
        client
            .handle(
                message::Encoded(proto::Message {
                    tags: BTreeMap::default(),
                    source: Some(server.clone()),
                    command: Command::BATCH(
                        "+1".to_string(),
                        vec!["chathistory".to_string(), "#test".to_string()],
                    ),
                }),
                None,
                &mut history,
                &buffers_context,
                &config,
            )
            .unwrap();

        // @batch=1 BATCH +2 draft/multiline #test
        client
            .handle(
                message::Encoded(proto::Message {
                    tags: BTreeMap::from([(
                        "batch".to_string(),
                        "1".to_string(),
                    )]),
                    source: Some(alice.clone()),
                    command: Command::BATCH(
                        "+2".to_string(),
                        vec![
                            "draft/multiline".to_string(),
                            "#test".to_string(),
                        ],
                    ),
                }),
                None,
                &mut history,
                &buffers_context,
                &config,
            )
            .unwrap();

        // @batch=2 PRIVMSG #test :line one
        client
            .handle(
                message::Encoded(proto::Message {
                    tags: BTreeMap::from([(
                        "batch".to_string(),
                        "2".to_string(),
                    )]),
                    source: Some(alice.clone()),
                    command: Command::PRIVMSG(
                        "#test".to_string(),
                        "line one".to_string(),
                    ),
                }),
                None,
                &mut history,
                &buffers_context,
                &config,
            )
            .unwrap();

        // @batch=2 PRIVMSG #test :line two
        client
            .handle(
                message::Encoded(proto::Message {
                    tags: BTreeMap::from([(
                        "batch".to_string(),
                        "2".to_string(),
                    )]),
                    source: Some(alice.clone()),
                    command: Command::PRIVMSG(
                        "#test".to_string(),
                        "line two".to_string(),
                    ),
                }),
                None,
                &mut history,
                &buffers_context,
                &config,
            )
            .unwrap();

        // @batch=1 BATCH -2
        client
            .handle(
                message::Encoded(proto::Message {
                    tags: BTreeMap::from([(
                        "batch".to_string(),
                        "1".to_string(),
                    )]),
                    source: Some(server.clone()),
                    command: Command::BATCH("-2".to_string(), vec![]),
                }),
                None,
                &mut history,
                &buffers_context,
                &config,
            )
            .unwrap();

        // BATCH -1
        let events = client
            .handle(
                message::Encoded(proto::Message {
                    tags: BTreeMap::default(),
                    source: Some(server.clone()),
                    command: Command::BATCH("-1".to_string(), vec![]),
                }),
                None,
                &mut history,
                &buffers_context,
                &config,
            )
            .unwrap();

        // The multiline message should appear as a single Message event
        // with combined text "line one\nline two"
        let storage_events: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, Event::Message(_)))
            .collect();

        assert_eq!(
            storage_events.len(),
            1,
            "expected 1 assembled multiline message, got {}",
            storage_events.len()
        );

        if let Event::Message(message_with_context) = &storage_events[0] {
            assert_eq!(
                message_with_context.inner.text(),
                "line one\nline two",
                "multiline text should be joined with newline"
            );
        } else {
            panic!("expected Message event");
        }
    }

    #[test]
    fn chathistory_end_tag_marks_history_exhausted() {
        let mut client = test_client("tester");
        let mut history = storage::Manager::test();
        let buffers_context = BuffersContextSnapshot::empty();
        let config = config::Config::default();

        let server = proto::Source::Server("irc.test".to_string());

        let alice = proto::Source::User(proto::User {
            nickname: "alice".to_string(),
            username: Some("alice".to_string()),
            hostname: Some("example.test".to_string()),
        });

        let target = Target::parse(
            "#test",
            isupport::DEFAULT_CHANTYPES,
            &[],
            isupport::CaseMap::default(),
        );

        // limit=5 so that without draft/chathistory-end, receiving exactly 5
        // messages would leave exhausted=false (size >= limit)
        let limit: u16 = 5;

        client.chathistory_requests.insert(
            target.clone(),
            ChathistoryRequest {
                subcommand: ChathistorySubcommand::Latest(
                    target.clone(),
                    None,
                    limit,
                ),
                requested_at: Instant::now(),
                autorequest: false,
                continuation_message_reference: None,
            },
        );

        // BATCH +1 chathistory #test (with draft/chathistory-end tag)
        client
            .handle(
                message::Encoded(proto::Message {
                    tags: BTreeMap::from([(
                        "draft/chathistory-end".to_string(),
                        String::new(),
                    )]),
                    source: Some(server.clone()),
                    command: Command::BATCH(
                        "+1".to_string(),
                        vec!["chathistory".to_string(), "#test".to_string()],
                    ),
                }),
                None,
                &mut history,
                &buffers_context,
                &config,
            )
            .unwrap();

        // Send exactly `limit` messages to test for boundary edge case
        for _ in 0..limit {
            client
                .handle(
                    message::Encoded(proto::Message {
                        tags: BTreeMap::from([(
                            "batch".to_string(),
                            "1".to_string(),
                        )]),
                        source: Some(alice.clone()),
                        command: Command::PRIVMSG(
                            "#test".to_string(),
                            "message".to_string(),
                        ),
                    }),
                    None,
                    &mut history,
                    &buffers_context,
                    &config,
                )
                .unwrap();
        }

        // BATCH -1
        client
            .handle(
                message::Encoded(proto::Message {
                    tags: BTreeMap::default(),
                    source: Some(server.clone()),
                    command: Command::BATCH("-1".to_string(), vec![]),
                }),
                None,
                &mut history,
                &buffers_context,
                &config,
            )
            .unwrap();

        assert!(
            client.chathistory_exhausted(&target),
            "draft/chathistory-end tag should mark history as exhausted"
        );
    }

    #[test]
    fn chathistory_direct_messages_record_query_in_querymap() {
        let mut client = test_client("tester");
        let history = storage::Manager::test();
        let buffers_context = BuffersContextSnapshot::empty();
        let config = config::Config::default();

        let canonical = query("FooBar");

        let message = message::Encoded(proto::Message {
            tags: BTreeMap::default(),
            source: Some(proto::Source::User(proto::User {
                nickname: "FooBar".to_string(),
                username: Some("user".to_string()),
                hostname: Some("example.test".to_string()),
            })),
            command: Command::PRIVMSG(
                "tester".to_string(),
                "hello".to_string(),
            ),
        });

        let target = Target::Query(target::Query::from(Nick::from_str(
            "FooBar",
            isupport::CaseMap::default(),
        )));

        client.handle_chathistory(
            message,
            target,
            &history,
            &buffers_context,
            &config,
        );

        assert!(client.querymap.contains_key(&query("foobar")));
        assert_eq!(client.resolve_query(&query("foobar")), Some(&canonical));
    }

    #[test]
    fn ordered_metadata_syncs() {
        let ready_at = Instant::now();
        let foo = Target::parse(
            "#foo",
            isupport::DEFAULT_CHANTYPES,
            isupport::DEFAULT_STATUSMSG,
            isupport::CaseMap::default(),
        );
        let bar = Target::parse(
            "#bar",
            isupport::DEFAULT_CHANTYPES,
            isupport::DEFAULT_STATUSMSG,
            isupport::CaseMap::default(),
        );
        let mut heap = BinaryHeap::from([
            MetadataSync {
                ready_at: ready_at + Duration::from_secs(5),
                target: foo.clone(),
            },
            MetadataSync {
                ready_at,
                target: bar.clone(),
            },
        ]);

        // the earlier item should be popped first
        assert!(heap.pop().is_some_and(|sync| sync.target == bar));

        heap.clear();

        // make sure that we can have two targets at the same time
        heap.push(MetadataSync {
            ready_at,
            target: bar,
        });
        heap.push(MetadataSync {
            ready_at,
            target: foo,
        });

        assert_eq!(heap.len(), 2);
    }

    fn deliver(
        client: &mut Client,
        source: proto::Source,
        command: Command,
        storage: &mut storage::Manager,
        buffers_context: &dyn BuffersContext,
        config: &config::Config,
    ) {
        client
            .handle(
                message::Encoded(proto::Message {
                    tags: BTreeMap::default(),
                    source: Some(source),
                    command,
                }),
                None,
                storage,
                buffers_context,
                config,
            )
            .unwrap();
    }

    fn channel_user_is_away(client: &Client, nick: &str) -> Option<bool> {
        let user =
            User::from(Nick::from_str(nick, isupport::CaseMap::default()));

        client
            .chanmap
            .values()
            .next()
            .and_then(|channel| channel.users.resolve(&user))
            .map(User::is_away)
    }

    #[test]
    fn own_away_state_survives_channel_rejoin() {
        use irc::proto::command::Numeric::*;

        let mut client = test_client("tester");
        let mut history = storage::Manager::test();
        let buffers_context = BuffersContextSnapshot::empty();
        let config = config::Config::default();

        let self_source = proto::Source::User(proto::User {
            nickname: "tester".to_string(),
            username: Some("tester".to_string()),
            hostname: Some("example.test".to_string()),
        });
        let server_source = proto::Source::Server("irc.test".to_string());

        let names = vec![
            "tester".to_string(),
            "=".to_string(),
            "#test".to_string(),
            "tester alice".to_string(),
        ];

        // Initial join + names list.
        deliver(
            &mut client,
            self_source.clone(),
            Command::JOIN("#test".to_string(), None),
            &mut history,
            &buffers_context,
            &config,
        );
        deliver(
            &mut client,
            server_source.clone(),
            Command::Numeric(RPL_NAMREPLY, names.clone()),
            &mut history,
            &buffers_context,
            &config,
        );

        // Mark ourselves away (reply to /AWAY <msg>).
        deliver(
            &mut client,
            server_source.clone(),
            Command::Numeric(RPL_NOWAWAY, vec!["tester".to_string()]),
            &mut history,
            &buffers_context,
            &config,
        );
        assert_eq!(channel_user_is_away(&client, "tester"), Some(true));

        // Leave and rejoin: the channel is recreated and the names list is
        // resent. Our own away state must be re-applied to the self user.
        deliver(
            &mut client,
            self_source.clone(),
            Command::JOIN("#test".to_string(), None),
            &mut history,
            &buffers_context,
            &config,
        );
        deliver(
            &mut client,
            server_source,
            Command::Numeric(RPL_NAMREPLY, names),
            &mut history,
            &buffers_context,
            &config,
        );

        assert_eq!(channel_user_is_away(&client, "tester"), Some(true));
        // The self-away tracking must not leak onto other users.
        assert_eq!(channel_user_is_away(&client, "alice"), Some(false));
    }

    #[test]
    fn own_unaway_state_applied_on_rejoin() {
        use irc::proto::command::Numeric::*;

        let mut client = test_client("tester");
        let mut history = storage::Manager::test();
        let buffers_context = BuffersContextSnapshot::empty();
        let config = config::Config::default();

        let self_source = proto::Source::User(proto::User {
            nickname: "tester".to_string(),
            username: Some("tester".to_string()),
            hostname: Some("example.test".to_string()),
        });
        let server_source = proto::Source::Server("irc.test".to_string());

        let names = vec![
            "tester".to_string(),
            "=".to_string(),
            "#test".to_string(),
            "tester".to_string(),
        ];

        deliver(
            &mut client,
            self_source.clone(),
            Command::JOIN("#test".to_string(), None),
            &mut history,
            &buffers_context,
            &config,
        );
        deliver(
            &mut client,
            server_source.clone(),
            Command::Numeric(RPL_NAMREPLY, names.clone()),
            &mut history,
            &buffers_context,
            &config,
        );

        // Away, then back (reply to /AWAY with no message).
        deliver(
            &mut client,
            server_source.clone(),
            Command::Numeric(RPL_NOWAWAY, vec!["tester".to_string()]),
            &mut history,
            &buffers_context,
            &config,
        );
        deliver(
            &mut client,
            server_source.clone(),
            Command::Numeric(RPL_UNAWAY, vec!["tester".to_string()]),
            &mut history,
            &buffers_context,
            &config,
        );

        deliver(
            &mut client,
            self_source,
            Command::JOIN("#test".to_string(), None),
            &mut history,
            &buffers_context,
            &config,
        );
        deliver(
            &mut client,
            server_source,
            Command::Numeric(RPL_NAMREPLY, names),
            &mut history,
            &buffers_context,
            &config,
        );

        assert_eq!(channel_user_is_away(&client, "tester"), Some(false));
    }

    #[test]
    fn own_join_is_recorded() {
        let mut client = test_client("tester");
        let mut history = storage::Manager::test();
        let buffers_context = BuffersContextSnapshot::empty();
        let config = config::Config::default();

        let events = client
            .handle(
                message::Encoded(proto::Message {
                    tags: BTreeMap::default(),
                    source: Some(proto::Source::User(proto::User {
                        nickname: "tester".to_string(),
                        username: Some("tester".to_string()),
                        hostname: Some("example.test".to_string()),
                    })),
                    command: Command::JOIN("#test".to_string(), None),
                }),
                None,
                &mut history,
                &buffers_context,
                &config,
            )
            .unwrap();

        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::ShowInSidebar(_)))
        );
        assert!(events.iter().any(|event| matches!(
            event,
            Event::Message(message_with_context)
                if message_with_context
                    .inner
                    .text()
                    .contains("has joined the channel")
        )));
    }

    #[test]
    fn bounced_join_is_hidden() {
        let mut client = test_client("tester");
        let mut history = storage::Manager::test();
        let buffers_context = BuffersContextSnapshot::empty();
        let config = config::Config::default();

        client
            .capabilities
            .acknowledge(["soju.im/bouncer-networks".to_string()].into_iter());
        client.resolved_netid = Some("1".to_string());

        let events = client
            .handle(
                message::Encoded(proto::Message {
                    tags: BTreeMap::default(),
                    source: Some(proto::Source::User(proto::User {
                        nickname: "tester".to_string(),
                        username: Some("tester".to_string()),
                        hostname: Some("example.test".to_string()),
                    })),
                    command: Command::JOIN("#test".to_string(), None),
                }),
                None,
                &mut history,
                &buffers_context,
                &config,
            )
            .unwrap();

        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::ShowInSidebar(_)))
        );
        assert!(!events.iter().any(|event| matches!(
            event,
            Event::Message(message_with_context)
                if message_with_context
                    .inner
                    .text()
                    .contains("has joined the channel")
        )));
    }
}
