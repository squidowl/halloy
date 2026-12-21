use std::mem;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::user::Nick;
use crate::{isupport, message};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "Serialized", into = "Serialized")]
pub struct Draft {
    pub text: String,
    pub spans: Vec<Span>,
    /// spans whose text is intact but no longer separated by a word boundary.
    /// these are kept so they return once a separator is typed.
    held: Vec<Span>,
    /// reply authors to leave unmentioned, since their nickname may not be in
    /// the text to make plain
    excluded: Vec<Nick>,
    /// nickname text the user made plain, which implicit detection skips
    plain: Vec<Range<usize>>,
}

/// a range of the text anchored to where it was inserted
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub range: Range<usize>,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Mention(Nick),
}

impl Kind {
    fn renormalize(&mut self, casemapping: isupport::CaseMap) {
        match self {
            Kind::Mention(nick) => nick.renormalize(casemapping),
        }
    }
}

/// a piece of a tokenized draft, expressing any side effects that are not
/// visible just from the text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Token {
    Text(String),
    Mention { nickname: String },
    Plain { plain: String },
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Serialized {
    WithRemoved {
        tokens: Vec<Token>,
        removed: Vec<String>,
    },
    Tokens(Vec<Token>),
    Text(String),
}

impl Draft {
    pub fn new(text: String, spans: Vec<Span>) -> Self {
        Self {
            text,
            spans,
            held: vec![],
            excluded: vec![],
            plain: vec![],
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn explicit_mentions(
        &self,
    ) -> impl Iterator<Item = (&Range<usize>, &Nick)> {
        self.spans.iter().map(|span| match &span.kind {
            Kind::Mention(nick) => (&span.range, nick),
        })
    }

    pub fn insert(&mut self, span: Span) -> bool {
        match &span.kind {
            // inserting a removed nickname asks for it again
            Kind::Mention(nick) => {
                self.restore_mentions(nick);
            }
        }

        if self
            .spans
            .iter()
            .any(|existing| existing.range == span.range)
        {
            return false;
        }

        self.plain.retain(|range| *range != span.range);
        self.spans.push(span);

        true
    }

    /// returns true if any mention of `nick` was removed.
    pub fn remove_mentions(&mut self, nick: &Nick) -> bool {
        let count = self.spans.len() + self.held.len();

        if !self.excluded.contains(nick) {
            self.excluded.push(nick.clone());
        }

        let keep = |span: &Span| match &span.kind {
            Kind::Mention(mentioned) => mentioned != nick,
        };
        self.spans.retain(keep);
        self.held.retain(keep);

        self.spans.len() + self.held.len() != count
    }

    // makes the text at `range` plain until it is edited, leaving other
    // occurrences of its nickname alone
    pub fn make_plain(&mut self, range: Range<usize>) -> bool {
        let count = self.spans.len();
        self.spans.retain(|span| span.range != range);

        if self.plain.contains(&range) {
            return self.spans.len() != count;
        }

        self.plain.push(range);

        true
    }

    pub fn is_plain(&self, range: &Range<usize>) -> bool {
        self.plain.contains(range)
    }

    pub fn restore_mentions(&mut self, nick: &Nick) -> bool {
        let count = self.excluded.len();

        self.excluded.retain(|excluded| excluded != nick);

        self.excluded.len() != count
    }

    pub fn renormalize(&mut self, casemapping: isupport::CaseMap) {
        for span in self.spans.iter_mut().chain(&mut self.held) {
            span.kind.renormalize(casemapping);
        }

        for nick in &mut self.excluded {
            nick.renormalize(casemapping);
        }
    }

    pub fn is_excluded(&self, nick: &Nick) -> bool {
        self.excluded.contains(nick)
    }

    /// returns byte range of the changed text.
    ///
    /// `cursor` is the byte offset the edit left the cursor at. repeated text
    /// lets more than one region explain an edit, and the cursor picks the
    /// one the user touched.
    pub fn edit(
        &mut self,
        text: String,
        cursor: Option<usize>,
        casemapping: isupport::CaseMap,
    ) -> Range<usize> {
        let (old, new) = changed_region(&self.text, &text, cursor);

        let mut spans = mem::take(&mut self.spans);
        spans.append(&mut self.held);

        spans.retain_mut(|span| reanchor(&mut span.range, &old, &new));
        self.plain.retain_mut(|range| reanchor(range, &old, &new));

        // one scan of the text checks every span
        let nicks = spans
            .iter()
            .map(|span| match &span.kind {
                Kind::Mention(nick) => nick.clone(),
            })
            .collect::<Vec<_>>();
        let found = message::find_nicks(&text, &nicks, casemapping);

        for span in spans {
            // text typed directly against the span changes the word until a
            // separator is typed between them
            let intact = match &span.kind {
                Kind::Mention(nick) => found.iter().any(|(range, found)| {
                    *range == span.range && found == nick
                }),
            };

            if intact {
                self.spans.push(span);
            } else {
                self.held.push(span);
            }
        }

        self.text = text;

        new
    }

    pub fn tokenize(&self) -> Vec<Token> {
        let mut spans = self
            .spans
            .iter()
            .chain(&self.held)
            .map(|span| (&span.range, Some(&span.kind)))
            .chain(self.plain.iter().map(|range| (range, None)))
            .filter(|(range, _)| {
                self.text
                    .get((*range).clone())
                    .is_some_and(|text| !text.is_empty())
            })
            .collect::<Vec<_>>();
        spans.sort_by_key(|(range, _)| range.start);

        let mut tokens = vec![];
        let mut offset = 0;

        for (range, kind) in spans {
            if range.start < offset {
                continue;
            }

            if range.start > offset {
                tokens.push(Token::Text(
                    self.text[offset..range.start].to_string(),
                ));
            }

            let text = self.text[range.clone()].to_string();

            tokens.push(match kind {
                Some(Kind::Mention(_)) => Token::Mention { nickname: text },
                None => Token::Plain { plain: text },
            });

            offset = range.end;
        }

        if offset < self.text.len() {
            tokens.push(Token::Text(self.text[offset..].to_string()));
        }

        tokens
    }

    pub fn from_tokens(tokens: impl IntoIterator<Item = Token>) -> Self {
        let mut draft = Self::default();

        for token in tokens {
            match token {
                Token::Text(text) => draft.text.push_str(&text),
                Token::Mention { nickname } => {
                    let start = draft.text.len();
                    draft.text.push_str(&nickname);

                    draft.spans.push(Span {
                        range: start..draft.text.len(),
                        kind: Kind::Mention(Nick::from_string(
                            nickname,
                            isupport::CaseMap::default(),
                        )),
                    });
                }
                Token::Plain { plain } => {
                    let start = draft.text.len();
                    draft.text.push_str(&plain);

                    draft.plain.push(start..draft.text.len());
                }
            }
        }

        draft
    }
}

// shifts `range` past an edit of `old` into `new`. false when the edit
// touches it.
fn reanchor(
    range: &mut Range<usize>,
    old: &Range<usize>,
    new: &Range<usize>,
) -> bool {
    if range.end > old.start {
        if range.start < old.end {
            return false;
        }

        *range = range.start - old.end + new.end..range.end - old.end + new.end;
    }

    true
}

fn changed_region(
    old: &str,
    new: &str,
    cursor: Option<usize>,
) -> (Range<usize>, Range<usize>) {
    let shorter = old.len().min(new.len());

    let prefix = old
        .char_indices()
        .zip(new.chars())
        .find(|((_, a), b)| a != b)
        .map_or(shorter, |((index, _), _)| index);

    let suffix = old
        .chars()
        .rev()
        .zip(new.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum::<usize>();

    // when the common prefix and suffix overlap, the changed region can slide
    // through repeated text. end it at the cursor when the cursor is in range.
    let suffix = if prefix + suffix > shorter {
        let least = shorter - prefix;

        cursor
            .and_then(|cursor| new.len().checked_sub(cursor))
            .map_or(least, |at_cursor| at_cursor.clamp(least, suffix))
    } else {
        suffix
    };
    let prefix = prefix.min(shorter - suffix);

    (prefix..old.len() - suffix, prefix..new.len() - suffix)
}

impl From<Serialized> for Draft {
    fn from(serialized: Serialized) -> Self {
        match serialized {
            Serialized::WithRemoved { tokens, removed } => Self {
                excluded: removed
                    .into_iter()
                    .map(|nickname| {
                        Nick::from_string(
                            nickname,
                            isupport::CaseMap::default(),
                        )
                    })
                    .collect(),
                ..Self::from_tokens(tokens)
            },
            Serialized::Tokens(tokens) => Self::from_tokens(tokens),
            Serialized::Text(text) => Self::new(text, vec![]),
        }
    }
}

impl From<Draft> for Serialized {
    fn from(draft: Draft) -> Self {
        let tokens = draft.tokenize();

        if draft.excluded.is_empty() {
            Serialized::Tokens(tokens)
        } else {
            Serialized::WithRemoved {
                tokens,
                removed: draft
                    .excluded
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let draft = Draft::new(
            "alice: hello".to_string(),
            vec![Span {
                range: 0..5,
                kind: Kind::Mention(Nick::from_str(
                    "alice",
                    isupport::CaseMap::default(),
                )),
            }],
        );

        let json = serde_json::to_string(&draft).unwrap();
        assert_eq!(json, r#"[{"nickname":"alice"},": hello"]"#);
        assert_eq!(serde_json::from_str::<Draft>(&json).unwrap(), draft);

        let mut draft = Draft::new("hi bob".to_string(), vec![]);
        draft.remove_mentions(&Nick::from_str(
            "bob",
            isupport::CaseMap::default(),
        ));

        let json = serde_json::to_string(&draft).unwrap();
        assert_eq!(json, r#"{"tokens":["hi bob"],"removed":["bob"]}"#);
        assert_eq!(serde_json::from_str::<Draft>(&json).unwrap(), draft);
    }

    fn mention(range: Range<usize>, nick: &str) -> Span {
        Span {
            range,
            kind: Kind::Mention(Nick::from_str(
                nick,
                isupport::CaseMap::default(),
            )),
        }
    }

    fn reanchor(old: &str, new: &str, spans: &[Span]) -> Vec<Span> {
        let mut draft = Draft::new(old.to_owned(), spans.to_vec());
        draft.edit(new.to_owned(), None, isupport::CaseMap::default());
        draft.spans
    }

    #[test]
    fn mentions_shift_with_edits_around_them() {
        let alice = [mention(0..5, "alice")];

        // typing after the completion suffix
        assert_eq!(reanchor("alice: ", "alice: hi", &alice), alice);
        // typing before the nickname
        assert_eq!(
            reanchor("alice: ", "hey alice: ", &alice),
            [mention(4..9, "alice")]
        );
        // multi-byte text before the nickname
        assert_eq!(
            reanchor("alice: ", "ñ alice: ", &alice),
            [mention(3..8, "alice")]
        );
    }

    #[test]
    fn mentions_survive_erasing_the_completion_suffix() {
        let bob = [mention(0..3, "bob")];

        assert_eq!(reanchor("bob:", "bob", &bob), bob);
        assert_eq!(reanchor("bob: hi", "bob, hi", &bob), bob);
    }

    #[test]
    fn mentions_are_dropped_when_nickname_is_edited() {
        let alice = [mention(0..5, "alice")];

        // editing inside the nickname
        assert!(reanchor("alice: ", "alie: ", &alice).is_empty());
        // typing directly against either end of the nickname
        assert!(reanchor("alice", "alicex", &alice).is_empty());
        assert!(reanchor("alice", "xalice", &alice).is_empty());
        // tab cycling replaces the nickname with the next candidate
        assert!(reanchor("alice: ", "alicia: ", &alice).is_empty());
    }
}
