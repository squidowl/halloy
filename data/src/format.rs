use std::borrow::Cow;

use unicode_segmentation::UnicodeSegmentation;

pub fn join<T>(list: &[T]) -> String
where
    T: std::fmt::Display,
{
    if let Some((last_item, rest)) = list.split_last() {
        if let Some((first_item, rest)) = rest.split_first() {
            if rest.is_empty() {
                format!("{first_item} and {last_item}")
            } else {
                let mut next_items = String::new();

                for item in rest {
                    next_items.push_str(format!("{item}, ").as_str());
                }

                format!("{first_item}, {next_items}and {last_item}",)
            }
        } else {
            format!("{last_item}")
        }
    } else {
        String::new()
    }
}

/// `max_chars` indicates the maximum number of characters (graphemes) to take
/// from the supplied text.  Not the maximum number of characters (graphemes) in
/// the output (which will have `max_chars + 1` graphemes if the text is
/// truncated).
pub fn truncate_text<'a>(text: &'a str, max_chars: usize) -> Cow<'a, str> {
    if UnicodeSegmentation::graphemes(text, true).count() <= max_chars {
        return text.into();
    }

    let mut truncated = UnicodeSegmentation::graphemes(text, true)
        .take(max_chars)
        .collect::<String>();
    truncated.push('…');
    truncated.into()
}

#[cfg(test)]
mod tests {
    use super::truncate_text;

    #[test]
    fn keeps_short_reaction_text() {
        assert_eq!(truncate_text("hello", 5), "hello");
    }

    #[test]
    fn truncates_ascii_to_limit() {
        assert_eq!(truncate_text("hello world", 5), "hello…");
    }

    #[test]
    fn truncates_unicode_graphemes() {
        assert_eq!(truncate_text("cafe\u{301}", 4), "cafe\u{301}");
    }

    #[test]
    fn limit_one_keeps_first_grapheme_when_truncated() {
        assert_eq!(truncate_text("👍🏽👍🏽", 1), "👍🏽…");
    }

    #[test]
    fn does_not_split_zwj_emoji_clusters() {
        assert_eq!(truncate_text("👨‍👩‍👧‍👦x", 1), "👨‍👩‍👧‍👦…");
    }

    #[test]
    fn does_not_split_combining_mark_clusters() {
        assert_eq!(truncate_text("a\u{0301}b", 1), "a\u{0301}…");
    }
}
