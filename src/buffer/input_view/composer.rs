use std::ops::Range;
use std::slice;

use data::input::Draft;
use data::input::draft::{Kind, Span};
use data::isupport::CaseMap;
use data::message;
use data::user::Nick;
use iced::widget::text::Position;
use iced::widget::text_editor;
use itertools::Itertools;

use super::input_lines;

#[derive(Clone, Copy)]
pub struct Implicit<'a> {
    pub lookup: &'a dyn Fn(Nick) -> Option<Nick>,
    pub case_insensitive: bool,
}

#[derive(Debug, Clone)]
pub struct Composer {
    content: text_editor::Content,
    draft: Draft,
    casemapping: CaseMap,
    last_change_byte_range: Range<usize>,
    revision: u64,
}

impl Default for Composer {
    fn default() -> Self {
        Self::new(&Draft::default(), CaseMap::default())
    }
}

impl Composer {
    /// starts from `draft` with the cursor at the end.
    pub fn new(draft: &Draft, casemapping: CaseMap) -> Self {
        let mut content = text_editor::Content::with_text(&draft.text);
        // move the cursor to the end of the input
        content.perform(text_editor::Action::Move(
            text_editor::Motion::DocumentEnd,
        ));

        let mut draft = draft.clone();
        draft.renormalize(casemapping);

        // spans from disk are checked against the text even when it matches
        let text = draft.text.clone();
        draft.edit(text, None, casemapping);

        Self {
            content,
            last_change_byte_range: draft.text.len()..draft.text.len(),
            draft,
            casemapping,
            revision: 0,
        }
    }

    pub fn content(&self) -> &text_editor::Content {
        &self.content
    }

    pub fn text(&self) -> &str {
        &self.draft.text
    }

    pub fn draft(&self) -> &Draft {
        &self.draft
    }

    pub fn casemapping(&self) -> CaseMap {
        self.casemapping
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn set_casemapping(&mut self, casemapping: CaseMap) {
        if self.casemapping != casemapping {
            self.casemapping = casemapping;
            self.draft.renormalize(casemapping);
            self.revision += 1;
        }
    }

    pub fn perform(&mut self, action: text_editor::Action) {
        self.content.perform(action);
        self.sync();
    }

    pub fn perform_all(
        &mut self,
        actions: impl IntoIterator<Item = text_editor::Action>,
    ) {
        for action in actions {
            self.content.perform(action);
        }

        self.sync();
    }

    pub fn modify<T>(
        &mut self,
        f: impl FnOnce(&mut text_editor::Content) -> T,
    ) -> T {
        let result = f(&mut self.content);
        self.sync();
        result
    }

    pub fn set_text(&mut self, text: &str, cursor: text_editor::Cursor) {
        self.content = text_editor::Content::with_text(text);
        self.content.move_to(cursor);
        self.sync();
    }

    pub fn load(&mut self, draft: &Draft) {
        let revision = self.revision + 1;

        *self = Self::new(draft, self.casemapping);
        self.revision = revision;
    }

    pub fn clear(&mut self) {
        self.load(&Draft::default());
    }

    pub fn insert_mention(&mut self, nick: Nick) -> bool {
        let Some(range) = completed_nick_range(
            &self.draft.text,
            self.last_change_byte_range.clone(),
            &nick,
            self.casemapping,
        ) else {
            return false;
        };

        self.draft.insert(Span {
            range,
            kind: Kind::Mention(nick),
        })
    }

    pub fn remove_mention(&mut self, nick: &Nick) -> bool {
        self.draft.remove_mentions(nick)
    }

    pub fn restore_mention(&mut self, nick: &Nick) -> bool {
        self.draft.restore_mentions(nick)
    }

    pub fn mentions_by_line(
        &self,
        message_starts: &[Option<usize>],
        implicit: Option<Implicit<'_>>,
    ) -> Vec<Vec<Nick>> {
        let mut by_line =
            vec![Vec::new(); input_lines(&self.draft.text).count()];

        let mut line_start = 0;
        let message_starts = input_lines(&self.draft.text)
            .enumerate()
            .map(|(index, line)| {
                let start = line_start;
                line_start += line.len() + 1;

                message_starts
                    .get(index)
                    .copied()
                    .flatten()
                    .map(|from| start + from)
            })
            .collect::<Vec<_>>();

        let implicit = implicit.map_or_else(Vec::new, |implicit| {
            // a nickname inside a link is part of the link, not a mention
            let urls = message::find_urls(&self.draft.text);

            let lookup = |nick: Nick| {
                if self.draft.is_removed(&nick) {
                    None
                } else {
                    (implicit.lookup)(nick)
                }
            };

            message::find_known_nicks(
                &self.draft.text,
                self.casemapping,
                implicit.case_insensitive,
                lookup,
            )
            .into_iter()
            .filter(|(range, _)| {
                !urls
                    .iter()
                    .any(|url| url.start < range.end && range.start < url.end)
            })
            .collect()
        });

        for (range, nick) in self
            .draft
            .mentions()
            .chain(implicit.iter().map(|(range, nick)| (range, nick)))
            .sorted_by_key(|(range, _)| range.start)
        {
            let line = self.draft.text[..range.start].matches('\n').count();

            let is_mentionable =
                message_starts[line].is_some_and(|from| range.start >= from);

            if is_mentionable && !by_line[line].contains(nick) {
                by_line[line].push(nick.clone());
            }
        }

        by_line
    }

    fn sync(&mut self) {
        let text = self.content.text();
        let cursor = byte_offset(&text, self.content.cursor().position);

        // most updates leave the text alone, so skip rescanning spans
        if text == self.draft.text {
            self.last_change_byte_range = cursor..cursor;
            return;
        }

        self.last_change_byte_range =
            self.draft.edit(text, Some(cursor), self.casemapping);
        self.revision += 1;
    }
}

fn byte_offset(text: &str, position: Position) -> usize {
    text.split_inclusive('\n')
        .take(position.line)
        .map(str::len)
        .sum::<usize>()
        + position.index
}

fn completed_nick_range(
    text: &str,
    changed: Range<usize>,
    nick: &Nick,
    casemapping: CaseMap,
) -> Option<Range<usize>> {
    message::find_nicks(text, slice::from_ref(nick), casemapping)
        .into_iter()
        .map(|(range, _)| range)
        .find(|range| range.start <= changed.end && range.end >= changed.start)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mention(range: Range<usize>, nick: &str) -> Span {
        Span {
            range,
            kind: Kind::Mention(Nick::from_str(nick, CaseMap::default())),
        }
    }

    fn whole_lines(text: &str) -> Vec<Option<usize>> {
        input_lines(text).map(|_| Some(0)).collect()
    }

    fn case_sensitive(lookup: &dyn Fn(Nick) -> Option<Nick>) -> Implicit<'_> {
        Implicit {
            lookup,
            case_insensitive: false,
        }
    }

    #[test]
    fn any_case_matches_typed_nicknames_in_any_case() {
        let casemapping = CaseMap::default();
        let nick = |nick| Nick::from_str(nick, casemapping);
        let users = [nick("Bob")];
        let lookup = |candidate: Nick| {
            users.iter().find(|user| **user == candidate).cloned()
        };

        let composer = Composer::new(
            &Draft::new("hi bob\nhi carol".to_owned(), vec![]),
            casemapping,
        );

        assert_eq!(
            composer.mentions_by_line(
                &whole_lines(composer.text()),
                Some(Implicit {
                    lookup: &lookup,
                    case_insensitive: true,
                })
            ),
            [vec![nick("Bob")], vec![]]
        );
    }

    #[test]
    fn implicit_mentions_skip_links_and_unmentionable_lines() {
        let casemapping = CaseMap::default();
        let nick = |nick| Nick::from_str(nick, casemapping);
        let users = [nick("bob")];
        let implicit = |candidate: Nick| {
            users.iter().find(|user| **user == candidate).cloned()
        };

        let composer = Composer::new(
            &Draft::new(
                "https://github.com/bob/project\n/me waves at bob\n/kick bob"
                    .to_owned(),
                vec![],
            ),
            casemapping,
        );

        assert_eq!(
            composer.mentions_by_line(
                // the command line has nothing mentionable
                &[Some(0), Some(4), None],
                Some(case_sensitive(&implicit))
            ),
            [vec![], vec![nick("bob")], vec![]]
        );
        // mentionable only after the start of the line's message
        assert_eq!(
            composer.mentions_by_line(
                &[Some(0), Some(17), None],
                Some(case_sensitive(&implicit))
            ),
            [vec![], vec![], vec![]]
        );
    }

    #[test]
    fn implicit_mentions_need_the_exact_spelling() {
        let casemapping = CaseMap::default();
        let nick = |nick| Nick::from_str(nick, casemapping);
        let users = [nick("Bob")];
        let implicit = |candidate: Nick| {
            users.iter().find(|user| **user == candidate).cloned()
        };

        let composer = Composer::new(
            &Draft::new("bob BOB Bob".to_owned(), vec![]),
            casemapping,
        );

        assert_eq!(
            composer.mentions_by_line(
                &whole_lines(composer.text()),
                Some(case_sensitive(&implicit))
            ),
            [vec![nick("Bob")]]
        );
    }

    #[test]
    fn implicit_mentions_stay_removed_until_completed() {
        let casemapping = CaseMap::default();
        let nick = |nick| Nick::from_str(nick, casemapping);
        let users = [nick("alice"), nick("bob")];
        let implicit = |candidate: Nick| {
            users.iter().find(|user| **user == candidate).cloned()
        };

        let mut composer = Composer::new(
            &Draft::new("alice and bob\nnot carol".to_owned(), vec![]),
            casemapping,
        );

        assert_eq!(
            composer.mentions_by_line(
                &whole_lines(composer.text()),
                Some(case_sensitive(&implicit))
            ),
            [vec![nick("alice"), nick("bob")], vec![]]
        );
        // explicit mode leaves typed nicknames alone
        assert_eq!(
            composer.mentions_by_line(&whole_lines(composer.text()), None),
            [vec![], vec![]]
        );

        composer.remove_mention(&nick("alice"));
        assert_eq!(
            composer.mentions_by_line(
                &whole_lines(composer.text()),
                Some(case_sensitive(&implicit))
            ),
            [vec![nick("bob")], vec![]]
        );

        composer.set_text(
            "alice and bob\nnot carol, alice",
            text_editor::Cursor {
                position: Position { line: 1, index: 16 },
                selection: None,
            },
        );
        assert!(composer.insert_mention(nick("alice")));
        assert_eq!(
            composer.mentions_by_line(
                &whole_lines(composer.text()),
                Some(case_sensitive(&implicit))
            ),
            [vec![nick("alice"), nick("bob")], vec![nick("alice")]]
        );
    }

    #[test]
    fn completed_nickname_is_found_when_prefix_is_unchanged() {
        let casemapping = CaseMap::default();
        let nick = Nick::from_str("Carol", casemapping);

        let completed = |old: &str, new: &str| {
            let mut draft = Draft::new(old.to_owned(), vec![]);
            let changed = draft.edit(new.to_owned(), None, casemapping);
            completed_nick_range(new, changed, &nick, casemapping)
        };

        assert_eq!(completed("Car", "Carol: "), Some(0..5));
        assert_eq!(completed("car", "Carol: "), Some(0..5));
        assert_eq!(completed("Carol", "Carol: "), Some(0..5));
        // a typed occurrence elsewhere isn't the completed one
        assert_eq!(
            completed("Carol: hi Car", "Carol: hi Carol "),
            Some(10..15)
        );
    }

    #[test]
    fn mentions_are_restored_from_draft() {
        let draft = Draft::new(
            "alice: hi bob".to_string(),
            vec![mention(0..5, "alice"), mention(10..13, "carol")],
        );

        let composer = Composer::new(&draft, CaseMap::default());

        // the mention no longer matching its nickname is dropped
        assert_eq!(composer.draft().spans, [mention(0..5, "alice")]);
    }
}
