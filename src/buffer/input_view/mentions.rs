use data::buffer::Upstream;
use data::config::buffer::mentions::Mode;
use data::isupport::CaseMap;
use data::message::UserLookup;
use data::user::Nick;
use data::{Config, client};

use super::completion;
use super::composer::Composer;

#[derive(Clone, Copy)]
pub struct Context<'a> {
    users: UserLookup<'a>,
    can_send: bool,
    config: &'a Config,
}

impl<'a> Context<'a> {
    pub fn new(
        buffer: &'a Upstream,
        clients: &'a client::Map,
        config: &'a Config,
    ) -> Self {
        Self {
            users: buffer_users(buffer, clients),
            can_send: clients.get_server_can_send_mentions(buffer.as_server()),
            config,
        }
    }

    pub fn show_bar(&self) -> bool {
        self.can_send && self.config.buffer.mentions.show_bar
    }

    pub fn by_line(
        &self,
        composer: &Composer,
        message_starts: &[Option<usize>],
    ) -> Vec<Vec<Nick>> {
        let to_mention = self.typed_nick_to_mention(composer.casemapping());
        let receivers_search_text = !self.can_send;

        composer.mentions_by_line(
            message_starts,
            receivers_search_text.then_some(&to_mention),
        )
    }

    pub fn add_typed(&self, composer: &mut Composer) -> bool {
        let to_mention = self.typed_nick_to_mention(composer.casemapping());

        composer.add_typed_mentions(
            (self.config.buffer.mentions.mode == Mode::Implicit)
                .then_some(&to_mention),
        )
    }

    pub fn flush(&self, composer: &mut Composer) {
        composer.end_debounce();
        self.add_typed(composer);
    }

    pub fn mention_completed(
        &self,
        composer: &mut Composer,
        entry: &completion::Entry,
    ) {
        // append_suffix is false when cycling back to the original prompt
        let completion::Entry::Word {
            next,
            append_suffix: true,
        } = entry
        else {
            return;
        };

        let nick = Nick::from_str(next, composer.casemapping());

        if self.users.get(nick.clone()).is_none() {
            return;
        }

        composer.insert_mention(nick);
    }

    fn typed_nick_to_mention(
        &self,
        casemapping: CaseMap,
    ) -> impl Fn(Nick) -> Option<Nick> + '_ {
        move |nick: Nick| {
            if self
                .config
                .buffer
                .nickname
                .is_excluded_from_detection(&nick, casemapping)
            {
                return None;
            }

            self.users.get(nick).map(|user| user.nickname().clone())
        }
    }
}

fn buffer_users<'a>(
    buffer: &'a Upstream,
    clients: &'a client::Map,
) -> UserLookup<'a> {
    match buffer {
        Upstream::Channel(server, channel) => {
            UserLookup::channel(clients.get_channel_users(server, channel))
        }
        Upstream::Query(_, query) => UserLookup::query(query),
        Upstream::Server(_) => UserLookup::channel(None),
    }
}
