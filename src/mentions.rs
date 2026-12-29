//! Shared member-backed mention completion for terminal text editors.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::models::Member;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MentionCandidate {
    pub(crate) user_id: i64,
    pub(crate) handle: String,
    pub(crate) display_name: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct MentionCompletionState {
    pub(crate) selected: usize,
}

pub(crate) fn member_candidates(members: &[Member]) -> Vec<MentionCandidate> {
    let mut candidates = members
        .iter()
        .filter(|member| member.member_type.as_deref() != Some("invite"))
        .filter_map(|member| {
            let handle = member
                .kramli_id
                .as_deref()
                .or(member.nickname.as_deref())?
                .trim()
                .trim_start_matches('@');
            if handle.is_empty() || handle.chars().any(char::is_whitespace) {
                return None;
            }
            Some(MentionCandidate {
                user_id: member.user_id?,
                handle: handle.to_string(),
                display_name: member
                    .display_name
                    .as_deref()
                    .or(member.nickname.as_deref())
                    .unwrap_or(handle)
                    .trim()
                    .to_string(),
            })
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|candidate| candidate.handle.to_lowercase());
    candidates.dedup_by_key(|candidate| candidate.user_id);
    candidates
}

pub(crate) fn mention_range(text: &str, cursor: usize) -> Option<Range<usize>> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let (start, tail) = before
        .grapheme_indices(true)
        .rev()
        .take_while(|(_, grapheme)| {
            !grapheme.chars().any(char::is_whitespace)
                && !grapheme.chars().any(|character| {
                    matches!(
                        character,
                        '(' | '[' | '{' | '<' | ',' | ';' | ':' | '"' | '\''
                    )
                })
        })
        .last()
        .map_or((before.len(), ""), |(index, _)| (index, &before[index..]));
    let handle = tail.strip_prefix('@')?;
    if handle.is_empty() || !handle.is_char_boundary(handle.len()) {
        return Some(start..cursor);
    }
    // Do not turn an email address into a mention. A leading @ is always a
    // mention prefix, including the empty query used to list all members.
    if start > 0
        && before[..start]
            .graphemes(true)
            .next_back()
            .is_some_and(|grapheme| {
                grapheme.chars().all(|character| {
                    character.is_alphanumeric() || matches!(character, '.' | '_' | '-' | '+')
                })
            })
    {
        return None;
    }
    Some(start..cursor)
}

pub(crate) fn matching_members<'a>(
    text: &str,
    cursor: usize,
    members: &'a [MentionCandidate],
) -> Option<(Range<usize>, Vec<&'a MentionCandidate>)> {
    let range = mention_range(text, cursor)?;
    let query = text[range.start + 1..range.end].to_lowercase();
    let matches = members
        .iter()
        .filter(|member| {
            member.handle.to_lowercase().starts_with(&query)
                || member.display_name.to_lowercase().starts_with(&query)
        })
        .take(8)
        .collect::<Vec<_>>();
    (!matches.is_empty()).then_some((range, matches))
}

pub(crate) fn replace_mention(
    text: &mut String,
    cursor: &mut usize,
    range: Range<usize>,
    handle: &str,
) {
    let separator = if text[range.end..]
        .chars()
        .next()
        .is_none_or(char::is_whitespace)
    {
        ""
    } else {
        " "
    };
    text.replace_range(range.clone(), &format!("@{handle}{separator}"));
    *cursor = range.start + 1 + handle.len() + separator.len();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn members() -> Vec<Member> {
        vec![
            serde_json::from_value(json!({
                "user_id": 8, "kramli_id": "@johannes", "display_name": "Johannes Häusler"
            }))
            .unwrap(),
            serde_json::from_value(json!({
                "user_id": 9, "kramli_id": "jane", "display_name": "Jane Doe"
            }))
            .unwrap(),
        ]
    }

    #[kramli_test_macros::test]
    fn matches_handles_names_unicode_and_only_the_active_token() {
        let members = member_candidates(&members());
        let text = "Review with @Joh";
        let (_, matches) = matching_members(text, text.len(), &members).unwrap();
        assert_eq!(matches[0].handle, "johannes");

        let text = "Hallo @jä, other @ja";
        let (_, matches) = matching_members(text, text.len(), &members).unwrap();
        assert_eq!(matches[0].handle, "jane");
        assert!(matching_members("name@example.com", 15, &members).is_none());
        assert!(matching_members("finished @johannes ", 19, &members).is_none());
    }

    #[kramli_test_macros::test]
    fn replacement_updates_the_byte_cursor_without_losing_surrounding_text() {
        let members = member_candidates(&members());
        let mut text = "Äsk @Joh now".to_string();
        let mut cursor = "Äsk @Joh".len();
        let (range, matches) = matching_members(&text, cursor, &members).unwrap();
        replace_mention(&mut text, &mut cursor, range, matches[0].handle.as_str());
        assert_eq!(text, "Äsk @johannes now");
        assert_eq!(&text[..cursor], "Äsk @johannes");
        assert_eq!(&text[cursor..], " now");
    }

    #[kramli_test_macros::test]
    fn bare_at_lists_members_and_invalid_handles_are_ignored() {
        let mut source = members();
        source.push(
            serde_json::from_value(json!({"user_id": 10, "display_name": "No handle"})).unwrap(),
        );
        let members = member_candidates(&source);
        let (_, matches) = matching_members("@", 1, &members).unwrap();
        assert_eq!(matches.len(), 2);
        assert!(matches.iter().all(|member| !member.handle.is_empty()));
    }
}
