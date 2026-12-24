use std::borrow::Cow;

#[allow(non_camel_case_types)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /* Connection Messages */
    /// [*] <subcommand> [*] [<param>]
    CAP(Option<String>, String, Option<String>, Option<String>),
    /// <data>
    AUTHENTICATE(String),
    /// <password>
    PASS(String),
    /// <nickname>
    NICK(String),
    /// <username> <realname>
    USER(String, String),
    /// <token>
    PING(String),
    /// [<server>] <token>
    PONG(String, Option<String>),
    /// <name> <password>
    OPER(String, String),
    /// [<reason>]
    QUIT(Option<String>),
    /// <reason>
    ERROR(String),

    /* Channel Operations */
    /// <channel>{,<channel>} [<key>{,<key>}] (send)
    /// <channel>{,<channel>} [<accountname>] (receive [extended-join])
    JOIN(String, Option<String>),
    /// <channel>{,<channel>} [<reason>]
    PART(String, Option<String>),
    /// <channel> [<topic>]
    TOPIC(String, Option<String>),
    /// <channel>{,<channel>}
    NAMES(String),
    /// [<channel>{,<channel>}] [<elistcond>{,<elistcond>}]
    LIST(Option<String>, Option<String>),
    /// <nickname> <channel>
    INVITE(String, String),
    /// <channel> [<user>{,<user>}] [<comment>]
    KICK(String, String, Option<String>),

    /* Server Queries and Commands */
    /// [<target>]
    MOTD(Option<String>),
    /// [<target>]
    VERSION(Option<String>),

    /// [<target>]
    ADMIN(Option<String>),
    /// <target server> [<port> [<remote server>]]
    CONNECT(String, Option<String>, Option<String>),
    /// None
    LUSERS,
    /// [<server>]
    TIME(Option<String>),
    /// <query> [<server>]
    STATS(String, Option<String>),
    /// [<subject>]
    HELP(Option<String>),
    /// None
    INFO,
    /// <target> [<modestring> [<mode arguments>...]]
    MODE(String, Option<String>, Option<Vec<String>>),

    /* Sending Messages */
    /// <target>{,<target>} <text to be sent>
    PRIVMSG(String, String),
    /// <target>{,<target>} <text to be sent>
    NOTICE(String, String),

    /* User-Based Queries */
    /// <mask> [%<fields>[,<token>]]
    WHO(String, Option<String>, Option<String>),
    /// [<target>] <nick>
    WHOIS(Option<String>, String),
    /// <nick> [<count>]
    WHOWAS(String, Option<String>),
    /// <nickname> <comment>
    KILL(String, String),
    /// None
    REHASH,
    /// None
    RESTART,
    /// <server> <comment>
    SQUIT(String, String),

    /* Optional Messages */
    /// [<text>]
    AWAY(Option<String>),
    /// None
    LINKS,
    /// <nickname>{ <nickname>}
    USERHOST(Vec<String>),
    /// <text>
    WALLOPS(String),

    /// <accountname>
    ACCOUNT(String),
    /* IRC extensions */
    /// <type> [<params>]
    BATCH(String, Vec<String>),
    /// <subcommand> [<params>]
    CHATHISTORY(String, Vec<String>),
    /// <new_username> <new_hostname>
    CHGHOST(String, String),
    /// <nickname> <channel> :<message>
    CNOTICE(String, String, String),
    /// <nickname> <channel> :<message>
    CPRIVMSG(String, String, String),
    /// <channel> [<message>]
    KNOCK(String, Option<String>),
    /// <target> [<timestamp>]
    MARKREAD(String, Option<String>),
    /// <subcommand> [<targets>]
    MONITOR(String, Option<String>),
    /// <realname>
    SETNAME(String),
    /// <msgtarget>
    TAGMSG(String),
    /// <nickname>
    USERIP(String),
    /// <target> <msgid> [<reason>]
    REDACT(String, String, Option<String>),

    /* Standard Replies */
    /// <command> <code> [<context>] <description>
    FAIL(String, String, Option<Vec<String>>, String),
    /// <command> <code> [<context>] <description>
    WARN(String, String, Option<Vec<String>>, String),
    /// <command> <code> [<context>] <description>
    NOTE(String, String, Option<Vec<String>>, String),

    /* Bouncer commands */
    /// <subcommand> <params>...
    BOUNCER(String, Vec<String>),

    /* Metadata */
    /// <subcommand> <key> <visibility> <value> (server->client)
    /// <subcommand> <subcommand> <params>...   (client->server)
    METADATA(String, Vec<String>),

    Numeric(Numeric, Vec<String>),
    Unknown(String, Vec<String>),
    Raw(String),
}

impl Command {
    pub fn new(tag: &str, parameters: Vec<String>) -> Self {
        use Command::*;

        if let Ok(num) = tag.parse::<u16>() {
            return match self::Numeric::try_from(num) {
                Ok(numeric) => Numeric(numeric, parameters),
                Err(()) => Unknown(num.to_string(), parameters),
            };
        }

        let tag = tag.to_uppercase();
        let len = parameters.len();

        let mut params = parameters.into_iter();

        macro_rules! req {
            () => {
                params.next().unwrap()
            };
        }
        macro_rules! opt {
            () => {
                params.next()
            };
        }
        macro_rules! remaining {
            () => {
                params.collect()
            };
        }

        match tag.as_str() {
            "CAP" if len > 0 => {
                let a = req!();
                match opt!() {
                    Some(b) => CAP(Some(a), b, opt!(), opt!()),
                    None => CAP(None, a, None, None),
                }
            }
            "AUTHENTICATE" if len > 0 => AUTHENTICATE(req!()),
            "PASS" if len > 0 => PASS(req!()),
            "NICK" if len > 0 => NICK(req!()),
            "USER" if len > 1 => USER(req!(), req!()),
            "PING" if len > 0 => PING(req!()),
            "PONG" if len > 0 => PONG(req!(), opt!()),
            "OPER" if len > 1 => OPER(req!(), req!()),
            "QUIT" => QUIT(opt!()),
            "ERROR" if len > 0 => ERROR(req!()),
            "JOIN" if len > 0 => JOIN(req!(), opt!()),
            "PART" if len > 0 => PART(req!(), opt!()),
            "TOPIC" if len > 0 => TOPIC(req!(), opt!()),
            "NAMES" if len > 0 => NAMES(req!()),
            "LIST" => LIST(opt!(), opt!()),
            "INVITE" if len > 1 => INVITE(req!(), req!()),
            "KICK" if len > 1 => KICK(req!(), req!(), opt!()),
            "MOTD" => MOTD(opt!()),
            "VERSION" => VERSION(opt!()),
            "ADMIN" => ADMIN(opt!()),
            "CONNECT" if len > 0 => CONNECT(req!(), opt!(), opt!()),
            "LUSERS" => LUSERS,
            "TIME" => TIME(opt!()),
            "STATS" if len > 0 => STATS(req!(), opt!()),
            "HELP" => HELP(opt!()),
            "INFO" => INFO,
            "MODE" if len > 0 => MODE(req!(), opt!(), Some(remaining!())),
            "PRIVMSG" if len > 1 => PRIVMSG(req!(), req!()),
            "NOTICE" if len > 1 => NOTICE(req!(), req!()),
            "WHO" if len > 0 => WHO(req!(), opt!(), opt!()),
            "WHOIS" if len > 0 => {
                let a = req!();
                match opt!() {
                    Some(b) => WHOIS(Some(a), b),
                    None => WHOIS(None, a),
                }
            }
            "WHOWAS" if len > 0 => WHOWAS(req!(), opt!()),
            "KILL" if len > 1 => KILL(req!(), req!()),
            "REHASH" => REHASH,
            "RESTART" => RESTART,
            "SQUIT" if len > 1 => SQUIT(req!(), req!()),
            "AWAY" => AWAY(opt!()),
            "LINKS" => LINKS,
            "USERHOST" => USERHOST(remaining!()),
            "WALLOPS" if len > 0 => WALLOPS(req!()),
            "ACCOUNT" if len > 0 => ACCOUNT(req!()),
            "BATCH" if len > 0 => BATCH(req!(), remaining!()),
            "CHATHISTORY" if len > 0 => CHATHISTORY(req!(), remaining!()),
            "CHGHOST" if len > 1 => CHGHOST(req!(), req!()),
            "CNOTICE" if len > 2 => CNOTICE(req!(), req!(), req!()),
            "CPRIVMSG" if len > 2 => CPRIVMSG(req!(), req!(), req!()),
            "KNOCK" if len > 0 => KNOCK(req!(), opt!()),
            "MARKREAD" if len > 0 => MARKREAD(req!(), opt!()),
            "MONITOR" if len > 0 => MONITOR(req!(), opt!()),
            "SETNAME" if len > 0 => SETNAME(req!()),
            "TAGMSG" if len > 0 => TAGMSG(req!()),
            "USERIP" if len > 0 => USERIP(req!()),
            "REDACT" if len > 1 => REDACT(req!(), req!(), opt!()),
            "FAIL" if len > 2 => {
                let a = req!();
                let b = req!();
                let mut c: Vec<String> = remaining!();
                let d = c.pop().unwrap();
                if !c.is_empty() {
                    FAIL(a, b, Some(c), d)
                } else {
                    FAIL(a, b, None, d)
                }
            }
            "WARN" if len > 2 => {
                let a = req!();
                let b = req!();
                let mut c: Vec<String> = remaining!();
                let d = c.pop().unwrap();
                if !c.is_empty() {
                    WARN(a, b, Some(c), d)
                } else {
                    WARN(a, b, None, d)
                }
            }
            "NOTE" if len > 2 => {
                let a = req!();
                let b = req!();
                let mut c: Vec<String> = remaining!();
                let d = c.pop().unwrap();
                if !c.is_empty() {
                    NOTE(a, b, Some(c), d)
                } else {
                    NOTE(a, b, None, d)
                }
            }
            "BOUNCER" if len > 0 => BOUNCER(req!(), remaining!()),
            "METADATA" if len > 0 => METADATA(req!(), remaining!()),
            _ => Self::Unknown(tag, remaining!()),
        }
    }

    pub fn parameters(self) -> Vec<String> {
        match self {
            Command::CAP(a, b, c, d) => {
                a.into_iter().chain(Some(b)).chain(c).chain(d).collect()
            }
            Command::AUTHENTICATE(a) => vec![a],
            Command::PASS(a) => vec![a],
            Command::NICK(a) => vec![a],
            Command::USER(a, b) => vec![a, "0".into(), "*".into(), b],
            Command::PING(a) => vec![a],
            Command::PONG(a, b) => std::iter::once(a).chain(b).collect(),
            Command::OPER(a, b) => vec![a, b],
            Command::QUIT(a) => a.into_iter().collect(),
            Command::ERROR(a) => vec![a],
            Command::JOIN(a, b) => std::iter::once(a).chain(b).collect(),
            Command::PART(a, b) => std::iter::once(a).chain(b).collect(),
            Command::TOPIC(a, b) => std::iter::once(a).chain(b).collect(),
            Command::NAMES(a) => vec![a],
            Command::LIST(a, b) => a.into_iter().chain(b).collect(),
            Command::INVITE(a, b) => vec![a, b],
            Command::KICK(a, b, c) => {
                std::iter::once(a).chain(Some(b)).chain(c).collect()
            }
            Command::MOTD(a) => a.into_iter().collect(),
            Command::VERSION(a) => a.into_iter().collect(),
            Command::ADMIN(a) => a.into_iter().collect(),
            Command::CONNECT(a, b, c) => {
                std::iter::once(a).chain(b).chain(c).collect()
            }
            Command::LUSERS => vec![],
            Command::TIME(a) => a.into_iter().collect(),
            Command::STATS(a, b) => std::iter::once(a).chain(b).collect(),
            Command::HELP(a) => a.into_iter().collect(),
            Command::INFO => vec![],
            Command::MODE(a, b, c) => std::iter::once(a)
                .chain(b)
                .chain(c.into_iter().flatten())
                .collect(),
            Command::PRIVMSG(a, b) => vec![a, b],
            Command::NOTICE(a, b) => vec![a, b],
            Command::WHO(a, b, c) => std::iter::once(a)
                .chain(b.map(|b| {
                    c.map_or_else(|| format!("%{b}"), |c| format!("%{b},{c}"))
                }))
                .collect(),
            Command::WHOIS(a, b) => a.into_iter().chain(Some(b)).collect(),
            Command::WHOWAS(a, b) => std::iter::once(a).chain(b).collect(),
            Command::KILL(a, b) => vec![a, b],
            Command::REHASH => vec![],
            Command::RESTART => vec![],
            Command::SQUIT(a, b) => vec![a, b],
            Command::AWAY(a) => a.into_iter().collect(),
            Command::LINKS => vec![],
            Command::USERHOST(params) => params,
            Command::WALLOPS(a) => vec![a],
            Command::ACCOUNT(a) => vec![a],
            Command::BATCH(a, rest) => std::iter::once(a).chain(rest).collect(),
            Command::CHATHISTORY(a, b) => std::iter::once(a).chain(b).collect(),
            Command::CHGHOST(a, b) => vec![a, b],
            Command::CNOTICE(a, b, c) => vec![a, b, c],
            Command::CPRIVMSG(a, b, c) => vec![a, b, c],
            Command::KNOCK(a, b) => std::iter::once(a).chain(b).collect(),
            Command::MARKREAD(a, b) => std::iter::once(a).chain(b).collect(),
            Command::MONITOR(a, b) => std::iter::once(a).chain(b).collect(),
            Command::SETNAME(a) => vec![a],
            Command::TAGMSG(a) => vec![a],
            Command::USERIP(a) => vec![a],
            Command::REDACT(a, b, c) => {
                std::iter::once(a).chain(Some(b)).chain(c).collect()
            }
            Command::FAIL(a, b, c, d) => std::iter::once(a)
                .chain(Some(b))
                .chain(c.into_iter().flatten())
                .chain(Some(d))
                .collect(),
            Command::WARN(a, b, c, d) => std::iter::once(a)
                .chain(Some(b))
                .chain(c.into_iter().flatten())
                .chain(Some(d))
                .collect(),
            Command::NOTE(a, b, c, d) => std::iter::once(a)
                .chain(Some(b))
                .chain(c.into_iter().flatten())
                .chain(Some(d))
                .collect(),
            Command::BOUNCER(command, params) => {
                std::iter::once(command).chain(params).collect()
            }
            Command::METADATA(command, params) => {
                std::iter::once(command).chain(params).collect()
            }
            Command::Numeric(_, params) => params,
            Command::Unknown(_, params) => params,
            Command::Raw(_) => vec![],
        }
    }

    pub fn command(&self) -> Cow<'static, str> {
        use Command::*;

        match self {
            CAP(_, _, _, _) => "CAP".into(),
            AUTHENTICATE(_) => "AUTHENTICATE".into(),
            PASS(_) => "PASS".into(),
            NICK(_) => "NICK".into(),
            USER(_, _) => "USER".into(),
            PING(_) => "PING".into(),
            PONG(_, _) => "PONG".into(),
            OPER(_, _) => "OPER".into(),
            QUIT(_) => "QUIT".into(),
            ERROR(_) => "ERROR".into(),
            JOIN(_, _) => "JOIN".into(),
            PART(_, _) => "PART".into(),
            TOPIC(_, _) => "TOPIC".into(),
            NAMES(_) => "NAMES".into(),
            LIST(_, _) => "LIST".into(),
            INVITE(_, _) => "INVITE".into(),
            KICK(_, _, _) => "KICK".into(),
            MOTD(_) => "MOTD".into(),
            VERSION(_) => "VERSION".into(),
            ADMIN(_) => "ADMIN".into(),
            CONNECT(_, _, _) => "CONNECT".into(),
            LUSERS => "LUSERS".into(),
            TIME(_) => "TIME".into(),
            STATS(_, _) => "STATS".into(),
            HELP(_) => "HELP".into(),
            INFO => "INFO".into(),
            MODE(_, _, _) => "MODE".into(),
            PRIVMSG(_, _) => "PRIVMSG".into(),
            NOTICE(_, _) => "NOTICE".into(),
            WHO(_, _, _) => "WHO".into(),
            WHOIS(_, _) => "WHOIS".into(),
            WHOWAS(_, _) => "WHOWAS".into(),
            KILL(_, _) => "KILL".into(),
            REHASH => "REHASH".into(),
            RESTART => "RESTART".into(),
            SQUIT(_, _) => "SQUIT".into(),
            AWAY(_) => "AWAY".into(),
            LINKS => "LINKS".into(),
            USERHOST(_) => "USERHOST".into(),
            WALLOPS(_) => "WALLOPS".into(),
            ACCOUNT(_) => "ACCOUNT".into(),
            BATCH(_, _) => "BATCH".into(),
            CHATHISTORY(_, _) => "CHATHISTORY".into(),
            CHGHOST(_, _) => "CHGHOST".into(),
            CNOTICE(_, _, _) => "CNOTICE".into(),
            CPRIVMSG(_, _, _) => "CPRIVMSG".into(),
            KNOCK(_, _) => "KNOCK".into(),
            MARKREAD(_, _) => "MARKREAD".into(),
            MONITOR(_, _) => "MONITOR".into(),
            SETNAME(_) => "SETNAME".into(),
            TAGMSG(_) => "TAGMSG".into(),
            USERIP(_) => "USERIP".into(),
            REDACT(_, _, _) => "REDACT".into(),
            FAIL(_, _, _, _) => "FAIL".into(),
            WARN(_, _, _, _) => "WARN".into(),
            NOTE(_, _, _, _) => "NOTE".into(),
            BOUNCER(..) => "BOUNCER".into(),
            METADATA(..) => "METADATA".into(),
            Numeric(numeric, _) => format!("{:03}", *numeric as u16).into(),
            Unknown(tag, _) => tag.clone().into(),
            Raw(_) => "".into(),
        }
    }
}

#[allow(non_camel_case_types)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum Numeric {
    RPL_WELCOME = 1,
    RPL_YOURHOST = 2,
    RPL_CREATED = 3,
    RPL_MYINFO = 4,
    RPL_ISUPPORT = 5,
    RPL_SNOMASK = 8,
    RPL_BOUNCE = 10,
    RPL_STATSCOMMANDS = 212,
    RPL_ENDOFSTATS = 219,
    RPL_STATSUPTIME = 242,
    RPL_UMODEIS = 221,
    RPL_LUSERCLIENT = 251,
    RPL_LUSEROP = 252,
    RPL_LUSERUNKNOWN = 253,
    RPL_LUSERCHANNELS = 254,
    RPL_LUSERME = 255,
    RPL_ADMINME = 256,
    RPL_ADMINLOC1 = 257,
    RPL_ADMINLOC2 = 258,
    RPL_ADMINEMAIL = 259,
    RPL_TRYAGAIN = 263,
    RPL_LOCALUSERS = 265,
    RPL_GLOBALUSERS = 266,
    RPL_WHOISCERTFP = 276,
    RPL_NONE = 300,
    RPL_AWAY = 301,
    RPL_USERHOST = 302,
    RPL_UNAWAY = 305,
    RPL_NOWAWAY = 306,
    RPL_WHOREPLY = 352,
    RPL_ENDOFWHO = 315,
    RPL_WHOISREGNICK = 307,
    RPL_WHOISUSER = 311,
    RPL_WHOISSERVER = 312,
    RPL_WHOISOPERATOR = 313,
    RPL_WHOWASUSER = 314,
    RPL_WHOISIDLE = 317,
    RPL_ENDOFWHOIS = 318,
    RPL_WHOISCHANNELS = 319,
    RPL_WHOISSPECIAL = 320,
    RPL_LISTSTART = 321,
    RPL_LIST = 322,
    RPL_LISTEND = 323,
    RPL_CHANNELMODEIS = 324,
    RPL_CREATIONTIME = 329,
    RPL_WHOISACCOUNT = 330,
    RPL_NOTOPIC = 331,
    RPL_TOPIC = 332,
    RPL_TOPICWHOTIME = 333,
    RPL_WHOISBOT = 335,
    RPL_INVITELIST = 336,
    RPL_ENDOFINVITELIST = 337,
    RPL_WHOISACTUALLY = 338,
    RPL_INVITING = 341,
    RPL_INVEXLIST = 346,
    RPL_ENDOFINVEXLIST = 347,
    RPL_EXCEPTLIST = 348,
    RPL_ENDOFEXCEPTLIST = 349,
    RPL_VERSION = 351,
    RPL_NAMREPLY = 353,
    RPL_WHOSPCRPL = 354,
    RPL_ENDOFNAMES = 366,
    RPL_LINKS = 364,
    RPL_ENDOFLINKS = 365,
    RPL_BANLIST = 367,
    RPL_ENDOFBANLIST = 368,
    RPL_ENDOFWHOWAS = 369,
    RPL_INFO = 371,
    RPL_ENDOFINFO = 374,
    RPL_MOTDSTART = 375,
    RPL_MOTD = 372,
    RPL_ENDOFMOTD = 376,
    RPL_WHOISHOST = 378,
    RPL_WHOISMODES = 379,
    RPL_YOUREOPER = 381,
    RPL_REHASHING = 382,
    RPL_TIME = 391,
    RPL_VISIBLEHOST = 396,
    ERR_UNKNOWNERROR = 400,
    ERR_NOSUCHNICK = 401,
    ERR_NOSUCHSERVER = 402,
    ERR_NOSUCHCHANNEL = 403,
    ERR_CANNOTSENDTOCHAN = 404,
    ERR_TOOMANYCHANNELS = 405,
    ERR_WASNOSUCHNICK = 406,
    ERR_NOORIGIN = 409,
    ERR_NORECIPIENT = 411,
    ERR_NOTEXTTOSEND = 412,
    ERR_INPUTTOOLONG = 417,
    ERR_UNKNOWNCOMMAND = 421,
    ERR_NOMOTD = 422,
    ERR_NONICKNAMEGIVEN = 431,
    ERR_ERRONEUSNICKNAME = 432,
    ERR_NICKNAMEINUSE = 433,
    ERR_NICKCOLLISION = 436,
    ERR_USERNOTINCHANNEL = 441,
    ERR_NOTONCHANNEL = 442,
    ERR_USERONCHANNEL = 443,
    ERR_NOTREGISTERED = 451,
    ERR_NEEDMOREPARAMS = 461,
    ERR_ALREADYREGISTERED = 462,
    ERR_PASSWDMISMATCH = 464,
    ERR_YOUREBANNEDCREEP = 465,
    ERR_CHANNELISFULL = 471,
    ERR_UNKNOWNMODE = 472,
    ERR_INVITEONLYCHAN = 473,
    ERR_BANNEDFROMCHAN = 474,
    ERR_BADCHANNELKEY = 475,
    ERR_BADCHANMASK = 476,
    // Also used as ERR_NEEDREGGEDNICK by some IRCds.
    ERR_NOCHANMODES = 477,
    ERR_NOPRIVILEGES = 481,
    ERR_CHANOPRIVSNEEDED = 482,
    ERR_CANTKILLSERVER = 483,
    ERR_NOOPERHOST = 491,
    ERR_UMODEUNKNOWNFLAG = 501,
    ERR_USERSDONTMATCH = 502,
    ERR_HELPNOTFOUND = 524,
    ERR_INVALIDKEY = 525,
    RPL_STARTTLS = 670,
    RPL_WHOISSECURE = 671,
    ERR_STARTTLS = 691,
    ERR_INVALIDMODEPARAM = 696,
    RPL_HELPSTART = 704,
    RPL_HELPTXT = 705,
    RPL_ENDOFHELP = 706,
    RPL_TARGUMODEG = 716,
    RPL_TARGNOTIFY = 717,
    RPL_UMODEGMSG = 718,
    ERR_NOPRIVS = 723,
    RPL_MONONLINE = 730,
    RPL_MONOFFLINE = 731,
    RPL_MONLIST = 732,
    RPL_ENDOFMONLIST = 733,
    ERR_MONLISTFULL = 734,
    RPL_WHOISKEYVALUE = 760,
    RPL_KEYVALUE = 761,
    RPL_KEYNOTSET = 766,
    RPL_METADATASUBOK = 770,
    RPL_METADATAUNSUBOK = 771,
    RPL_METADATASUBS = 772,
    RPL_METADATASYNCLATER = 774,
    RPL_LOGGEDIN = 900,
    RPL_LOGGEDOUT = 901,
    ERR_NICKLOCKED = 902,
    RPL_SASLSUCCESS = 903,
    ERR_SASLFAIL = 904,
    ERR_SASLTOOLONG = 905,
    ERR_SASLABORTED = 906,
    ERR_SASLALREADY = 907,
    RPL_SASLMECHS = 908,
}

impl TryFrom<u16> for Numeric {
    type Error = ();

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        use Numeric::*;

        Ok(match value {
            1 => RPL_WELCOME,
            2 => RPL_YOURHOST,
            3 => RPL_CREATED,
            4 => RPL_MYINFO,
            5 => RPL_ISUPPORT,
            8 => RPL_SNOMASK,
            10 => RPL_BOUNCE,
            212 => RPL_STATSCOMMANDS,
            219 => RPL_ENDOFSTATS,
            242 => RPL_STATSUPTIME,
            221 => RPL_UMODEIS,
            251 => RPL_LUSERCLIENT,
            252 => RPL_LUSEROP,
            253 => RPL_LUSERUNKNOWN,
            254 => RPL_LUSERCHANNELS,
            255 => RPL_LUSERME,
            256 => RPL_ADMINME,
            257 => RPL_ADMINLOC1,
            258 => RPL_ADMINLOC2,
            259 => RPL_ADMINEMAIL,
            263 => RPL_TRYAGAIN,
            265 => RPL_LOCALUSERS,
            266 => RPL_GLOBALUSERS,
            276 => RPL_WHOISCERTFP,
            300 => RPL_NONE,
            301 => RPL_AWAY,
            302 => RPL_USERHOST,
            305 => RPL_UNAWAY,
            306 => RPL_NOWAWAY,
            352 => RPL_WHOREPLY,
            315 => RPL_ENDOFWHO,
            307 => RPL_WHOISREGNICK,
            311 => RPL_WHOISUSER,
            312 => RPL_WHOISSERVER,
            313 => RPL_WHOISOPERATOR,
            314 => RPL_WHOWASUSER,
            317 => RPL_WHOISIDLE,
            318 => RPL_ENDOFWHOIS,
            319 => RPL_WHOISCHANNELS,
            320 => RPL_WHOISSPECIAL,
            321 => RPL_LISTSTART,
            322 => RPL_LIST,
            323 => RPL_LISTEND,
            324 => RPL_CHANNELMODEIS,
            329 => RPL_CREATIONTIME,
            330 => RPL_WHOISACCOUNT,
            331 => RPL_NOTOPIC,
            332 => RPL_TOPIC,
            333 => RPL_TOPICWHOTIME,
            335 => RPL_WHOISBOT,
            336 => RPL_INVITELIST,
            337 => RPL_ENDOFINVITELIST,
            338 => RPL_WHOISACTUALLY,
            341 => RPL_INVITING,
            346 => RPL_INVEXLIST,
            347 => RPL_ENDOFINVEXLIST,
            348 => RPL_EXCEPTLIST,
            349 => RPL_ENDOFEXCEPTLIST,
            351 => RPL_VERSION,
            353 => RPL_NAMREPLY,
            354 => RPL_WHOSPCRPL,
            366 => RPL_ENDOFNAMES,
            364 => RPL_LINKS,
            365 => RPL_ENDOFLINKS,
            367 => RPL_BANLIST,
            368 => RPL_ENDOFBANLIST,
            369 => RPL_ENDOFWHOWAS,
            371 => RPL_INFO,
            374 => RPL_ENDOFINFO,
            375 => RPL_MOTDSTART,
            372 => RPL_MOTD,
            376 => RPL_ENDOFMOTD,
            378 => RPL_WHOISHOST,
            379 => RPL_WHOISMODES,
            381 => RPL_YOUREOPER,
            382 => RPL_REHASHING,
            391 => RPL_TIME,
            396 => RPL_VISIBLEHOST,
            400 => ERR_UNKNOWNERROR,
            401 => ERR_NOSUCHNICK,
            402 => ERR_NOSUCHSERVER,
            403 => ERR_NOSUCHCHANNEL,
            404 => ERR_CANNOTSENDTOCHAN,
            405 => ERR_TOOMANYCHANNELS,
            406 => ERR_WASNOSUCHNICK,
            409 => ERR_NOORIGIN,
            411 => ERR_NORECIPIENT,
            412 => ERR_NOTEXTTOSEND,
            417 => ERR_INPUTTOOLONG,
            421 => ERR_UNKNOWNCOMMAND,
            422 => ERR_NOMOTD,
            431 => ERR_NONICKNAMEGIVEN,
            432 => ERR_ERRONEUSNICKNAME,
            433 => ERR_NICKNAMEINUSE,
            436 => ERR_NICKCOLLISION,
            441 => ERR_USERNOTINCHANNEL,
            442 => ERR_NOTONCHANNEL,
            443 => ERR_USERONCHANNEL,
            451 => ERR_NOTREGISTERED,
            461 => ERR_NEEDMOREPARAMS,
            462 => ERR_ALREADYREGISTERED,
            464 => ERR_PASSWDMISMATCH,
            465 => ERR_YOUREBANNEDCREEP,
            471 => ERR_CHANNELISFULL,
            472 => ERR_UNKNOWNMODE,
            473 => ERR_INVITEONLYCHAN,
            474 => ERR_BANNEDFROMCHAN,
            475 => ERR_BADCHANNELKEY,
            476 => ERR_BADCHANMASK,
            477 => ERR_NOCHANMODES,
            481 => ERR_NOPRIVILEGES,
            482 => ERR_CHANOPRIVSNEEDED,
            483 => ERR_CANTKILLSERVER,
            491 => ERR_NOOPERHOST,
            501 => ERR_UMODEUNKNOWNFLAG,
            502 => ERR_USERSDONTMATCH,
            524 => ERR_HELPNOTFOUND,
            525 => ERR_INVALIDKEY,
            670 => RPL_STARTTLS,
            671 => RPL_WHOISSECURE,
            691 => ERR_STARTTLS,
            696 => ERR_INVALIDMODEPARAM,
            704 => RPL_HELPSTART,
            705 => RPL_HELPTXT,
            706 => RPL_ENDOFHELP,
            716 => RPL_TARGUMODEG,
            717 => RPL_TARGNOTIFY,
            718 => RPL_UMODEGMSG,
            723 => ERR_NOPRIVS,
            730 => RPL_MONONLINE,
            731 => RPL_MONOFFLINE,
            732 => RPL_MONLIST,
            733 => RPL_ENDOFMONLIST,
            734 => ERR_MONLISTFULL,
            760 => RPL_WHOISKEYVALUE,
            761 => RPL_KEYVALUE,
            766 => RPL_KEYNOTSET,
            770 => RPL_METADATASUBOK,
            771 => RPL_METADATAUNSUBOK,
            772 => RPL_METADATASUBS,
            774 => RPL_METADATASYNCLATER,
            900 => RPL_LOGGEDIN,
            901 => RPL_LOGGEDOUT,
            902 => ERR_NICKLOCKED,
            903 => RPL_SASLSUCCESS,
            904 => ERR_SASLFAIL,
            905 => ERR_SASLTOOLONG,
            906 => ERR_SASLABORTED,
            907 => ERR_SASLALREADY,
            908 => RPL_SASLMECHS,
            _ => return Err(()),
        })
    }
}

impl Numeric {
    pub fn is_error(&self) -> bool {
        match self {
            Numeric::ERR_ALREADYREGISTERED
            | Numeric::ERR_BADCHANMASK
            | Numeric::ERR_BADCHANNELKEY
            | Numeric::ERR_BANNEDFROMCHAN
            | Numeric::ERR_CANNOTSENDTOCHAN
            | Numeric::ERR_CANTKILLSERVER
            | Numeric::ERR_CHANNELISFULL
            | Numeric::ERR_CHANOPRIVSNEEDED
            | Numeric::ERR_ERRONEUSNICKNAME
            | Numeric::ERR_HELPNOTFOUND
            | Numeric::ERR_INPUTTOOLONG
            | Numeric::ERR_INVALIDKEY
            | Numeric::ERR_INVALIDMODEPARAM
            | Numeric::ERR_INVITEONLYCHAN
            | Numeric::ERR_MONLISTFULL
            | Numeric::ERR_NEEDMOREPARAMS
            | Numeric::ERR_NICKCOLLISION
            | Numeric::ERR_NICKLOCKED
            | Numeric::ERR_NICKNAMEINUSE
            | Numeric::ERR_NOCHANMODES
            | Numeric::ERR_NOMOTD
            | Numeric::ERR_NONICKNAMEGIVEN
            | Numeric::ERR_NOOPERHOST
            | Numeric::ERR_NOORIGIN
            | Numeric::ERR_NOPRIVILEGES
            | Numeric::ERR_NOPRIVS
            | Numeric::ERR_NORECIPIENT
            | Numeric::ERR_NOSUCHCHANNEL
            | Numeric::ERR_NOSUCHNICK
            | Numeric::ERR_NOSUCHSERVER
            | Numeric::ERR_NOTEXTTOSEND
            | Numeric::ERR_NOTONCHANNEL
            | Numeric::ERR_NOTREGISTERED
            | Numeric::ERR_PASSWDMISMATCH
            | Numeric::ERR_SASLABORTED
            | Numeric::ERR_SASLALREADY
            | Numeric::ERR_SASLFAIL
            | Numeric::ERR_SASLTOOLONG
            | Numeric::ERR_STARTTLS
            | Numeric::ERR_TOOMANYCHANNELS
            | Numeric::ERR_UMODEUNKNOWNFLAG
            | Numeric::ERR_UNKNOWNCOMMAND
            | Numeric::ERR_UNKNOWNERROR
            | Numeric::ERR_UNKNOWNMODE
            | Numeric::ERR_USERNOTINCHANNEL
            | Numeric::ERR_USERONCHANNEL
            | Numeric::ERR_USERSDONTMATCH
            | Numeric::ERR_WASNOSUCHNICK
            | Numeric::ERR_YOUREBANNEDCREEP => true,
            Numeric::RPL_ADMINEMAIL
            | Numeric::RPL_ADMINLOC1
            | Numeric::RPL_ADMINLOC2
            | Numeric::RPL_ADMINME
            | Numeric::RPL_AWAY
            | Numeric::RPL_BANLIST
            | Numeric::RPL_BOUNCE
            | Numeric::RPL_CHANNELMODEIS
            | Numeric::RPL_CREATED
            | Numeric::RPL_CREATIONTIME
            | Numeric::RPL_ENDOFBANLIST
            | Numeric::RPL_ENDOFEXCEPTLIST
            | Numeric::RPL_ENDOFHELP
            | Numeric::RPL_ENDOFINFO
            | Numeric::RPL_ENDOFINVEXLIST
            | Numeric::RPL_ENDOFINVITELIST
            | Numeric::RPL_ENDOFLINKS
            | Numeric::RPL_ENDOFMONLIST
            | Numeric::RPL_ENDOFMOTD
            | Numeric::RPL_ENDOFNAMES
            | Numeric::RPL_ENDOFSTATS
            | Numeric::RPL_ENDOFWHO
            | Numeric::RPL_ENDOFWHOIS
            | Numeric::RPL_ENDOFWHOWAS
            | Numeric::RPL_EXCEPTLIST
            | Numeric::RPL_GLOBALUSERS
            | Numeric::RPL_HELPSTART
            | Numeric::RPL_HELPTXT
            | Numeric::RPL_INFO
            | Numeric::RPL_INVEXLIST
            | Numeric::RPL_INVITELIST
            | Numeric::RPL_INVITING
            | Numeric::RPL_ISUPPORT
            | Numeric::RPL_KEYNOTSET
            | Numeric::RPL_KEYVALUE
            | Numeric::RPL_LINKS
            | Numeric::RPL_LIST
            | Numeric::RPL_LISTEND
            | Numeric::RPL_LISTSTART
            | Numeric::RPL_LOCALUSERS
            | Numeric::RPL_LOGGEDIN
            | Numeric::RPL_LOGGEDOUT
            | Numeric::RPL_LUSERCHANNELS
            | Numeric::RPL_LUSERCLIENT
            | Numeric::RPL_LUSERME
            | Numeric::RPL_LUSEROP
            | Numeric::RPL_LUSERUNKNOWN
            | Numeric::RPL_METADATASUBOK
            | Numeric::RPL_METADATASUBS
            | Numeric::RPL_METADATASYNCLATER
            | Numeric::RPL_METADATAUNSUBOK
            | Numeric::RPL_MONLIST
            | Numeric::RPL_MONOFFLINE
            | Numeric::RPL_MONONLINE
            | Numeric::RPL_MOTD
            | Numeric::RPL_MOTDSTART
            | Numeric::RPL_MYINFO
            | Numeric::RPL_NAMREPLY
            | Numeric::RPL_NONE
            | Numeric::RPL_NOTOPIC
            | Numeric::RPL_NOWAWAY
            | Numeric::RPL_REHASHING
            | Numeric::RPL_SASLMECHS
            | Numeric::RPL_SASLSUCCESS
            | Numeric::RPL_SNOMASK
            | Numeric::RPL_STARTTLS
            | Numeric::RPL_STATSCOMMANDS
            | Numeric::RPL_STATSUPTIME
            | Numeric::RPL_TARGNOTIFY
            | Numeric::RPL_TARGUMODEG
            | Numeric::RPL_TIME
            | Numeric::RPL_TOPIC
            | Numeric::RPL_TOPICWHOTIME
            | Numeric::RPL_TRYAGAIN
            | Numeric::RPL_UMODEGMSG
            | Numeric::RPL_UMODEIS
            | Numeric::RPL_UNAWAY
            | Numeric::RPL_USERHOST
            | Numeric::RPL_VERSION
            | Numeric::RPL_VISIBLEHOST
            | Numeric::RPL_WELCOME
            | Numeric::RPL_WHOISACCOUNT
            | Numeric::RPL_WHOISACTUALLY
            | Numeric::RPL_WHOISBOT
            | Numeric::RPL_WHOISCERTFP
            | Numeric::RPL_WHOISCHANNELS
            | Numeric::RPL_WHOISHOST
            | Numeric::RPL_WHOISIDLE
            | Numeric::RPL_WHOISKEYVALUE
            | Numeric::RPL_WHOISMODES
            | Numeric::RPL_WHOISOPERATOR
            | Numeric::RPL_WHOISREGNICK
            | Numeric::RPL_WHOISSECURE
            | Numeric::RPL_WHOISSERVER
            | Numeric::RPL_WHOISSPECIAL
            | Numeric::RPL_WHOISUSER
            | Numeric::RPL_WHOREPLY
            | Numeric::RPL_WHOSPCRPL
            | Numeric::RPL_WHOWASUSER
            | Numeric::RPL_YOUREOPER
            | Numeric::RPL_YOURHOST => false,
        }
    }
}
