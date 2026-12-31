//! Port of BasisNetworkServer.BasisNetworkServer.BasisWordFilter.
//!
//! Like the C# implementation it walks grapheme clusters (.NET text elements) and uses a
//! homoglyph table plus a 3-gram false-positive guard. The homoglyph table and trigram list are
//! generated from the C# source in `wordfilter_data.rs`.

use crate::wordfilter_data::{HOMOGLYPHS, TRIGRAMS};
use crate::wordfilter_words::DEFAULT_WORDS;
use std::collections::HashSet;
use std::sync::OnceLock;
use unicode_segmentation::UnicodeSegmentation;

static DEFAULT_WORDS_OWNED: OnceLock<Vec<String>> = OnceLock::new();
static TRIGRAM_SET: OnceLock<HashSet<&'static str>> = OnceLock::new();

fn trigram_set() -> &'static HashSet<&'static str> {
    TRIGRAM_SET.get_or_init(|| TRIGRAMS.iter().copied().collect())
}

fn default_words() -> &'static [String] {
    DEFAULT_WORDS_OWNED.get_or_init(|| DEFAULT_WORDS.iter().map(|word| word.to_string()).collect())
}

/// Filters with the C# server's default `chat_word_filter.txt` contents.
pub fn filter_default(text: &str) -> String {
    filter(text, default_words())
}

/// Owned copy of the default word list for callers that load a custom file.
pub fn default_words_vec() -> Vec<String> {
    default_words().to_vec()
}

/// Contents of the C#-compatible default `chat_word_filter.txt`.
pub fn default_file_contents() -> String {
    let mut out = String::from(
        "# Chat word filter - one word or phrase per line\n\
         # Lines starting with # are comments\n\
         # Words are case-insensitive\n",
    );
    for word in DEFAULT_WORDS {
        out.push_str(word);
        out.push('\n');
    }
    out
}

/// `ToLowerInvariant` maps one character to one character.
fn lower(c: char) -> char {
    let mut lowered = c.to_lowercase();
    match (lowered.next(), lowered.next()) {
        (Some(single), None) => single,
        _ => c,
    }
}

fn lower_text(text: &str) -> String {
    text.chars().map(lower).collect()
}

/// C# `string.Length`, which counts UTF-16 units.
fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn elements(text: &str) -> Vec<&str> {
    text.graphemes(true).collect()
}

fn is_homoglyph(expected: char, element: &str) -> bool {
    let mut chars = element.chars();
    if let (Some(only), None) = (chars.next(), chars.next()) {
        if lower(expected) == lower(only) {
            return true;
        }
    }
    HOMOGLYPHS
        .iter()
        .find(|(key, _)| *key == expected)
        .is_some_and(|(_, look_alikes)| look_alikes.contains(element))
}

/// The ordinary three-letter run that begins at each element, if one does.
fn trigrams(elements: &[&str]) -> Vec<Option<String>> {
    let runs = elements.windows(3).map(|run| lower_text(&run.concat()));
    runs.map(|run| (units(&run) == 3 && trigram_set().contains(run.as_str())).then_some(run))
        .collect()
}

/// True when the element at `index` is part of an ordinary three-letter run that `word`, in lower
/// case, does not have itself.
fn check_trigram(trigrams: &[Option<String>], index: usize, word: &str) -> bool {
    let end = trigrams.len().min(index + 1);
    trigrams[index.saturating_sub(2).min(end)..end]
        .iter()
        .flatten()
        .any(|run| !word.contains(run.as_str()))
}

fn is_letter(element: &str) -> bool {
    let mut chars = element.chars();
    matches!((chars.next(), chars.next()), (Some(only), None) if only.is_alphabetic() && only.len_utf16() == 1)
}

/// True when the match continues into a longer ordinary word, as "ass" does in "assassinate".
fn is_embedded_in_word(elements: &[&str], matched: &[usize]) -> bool {
    let [first, second, ..] = *matched else {
        return false;
    };
    let (before_last, last) = (matched[matched.len() - 2], matched[matched.len() - 1]);
    let known = |a: &str, b: &str, c: &str| {
        let trigram = lower_text(&[a, b, c].concat());
        units(&trigram) == 3 && trigram_set().contains(trigram.as_str())
    };
    if let Some(next) = elements.get(last + 1).filter(|next| is_letter(next)) {
        if known(elements[before_last], elements[last], next) {
            return true;
        }
    }
    first > 0
        && is_letter(elements[first - 1])
        && known(elements[first - 1], elements[first], elements[second])
}

/// Indices of the elements that spell `word`, or `None` when it does not occur.
fn find_word(elements: &[&str], trigrams: &[Option<String>], word: &str) -> Option<Vec<usize>> {
    let target: Vec<char> = word.chars().collect();
    let first = *target.first()?;
    if !elements.iter().any(|element| is_homoglyph(first, element)) {
        return None;
    }
    let lowered = lower_text(word);
    let mut matched = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        let is_trigram = check_trigram(trigrams, index, &lowered);
        if is_homoglyph(*target.get(matched.len())?, element) && !is_trigram {
            matched.push(index);
        } else if is_trigram {
            matched.pop();
        }
        if matched.len() == target.len() {
            if !is_embedded_in_word(elements, &matched) {
                return Some(matched);
            }
            matched.clear();
        }
    }
    None
}

/// The first entry of `words` that occurs in `text`.
pub fn contains_banned_word(text: &str, words: &[String]) -> Option<String> {
    let elements = elements(text);
    let trigrams = trigrams(&elements);
    words
        .iter()
        .find(|word| !word.is_empty() && find_word(&elements, &trigrams, word).is_some())
        .cloned()
}

/// Replaces banned-word characters with `*`, matching BasisWordFilter.Filter.
pub fn filter(text: &str, words: &[String]) -> String {
    let mut result = text.to_string();
    let mut from = 0;
    // The text only has to be taken apart again after something was replaced.
    loop {
        let elements = elements(&result);
        let trigrams = trigrams(&elements);
        let found = words[from..].iter().enumerate().find_map(|(ahead, word)| {
            find_word(&elements, &trigrams, word).map(|matched| (ahead, matched))
        });
        let Some((ahead, matched)) = found else {
            return result;
        };
        from += ahead;
        let mut masked = String::with_capacity(result.len());
        for (index, element) in elements.iter().enumerate() {
            if matched.contains(&index) {
                masked.extend(std::iter::repeat_n('*', units(element)));
            } else {
                masked.push_str(element);
            }
        }
        result = masked;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn exact_words_are_masked() {
        assert_eq!(filter("damn", &words(&["damn"])), "****");
        assert_eq!(filter("ass", &words(&["ass"])), "***");
        assert_eq!(filter("you damn fool", &words(&["damn"])), "you **** fool");
        assert_eq!(filter("DAMN", &words(&["damn"])), "****");
    }

    #[test]
    fn embedded_words_are_not_masked() {
        assert_eq!(filter("assignment", &words(&["ass"])), "assignment");
        assert_eq!(filter("classic", &words(&["ass"])), "classic");
    }

    #[test]
    fn homoglyphs_are_detected() {
        assert_eq!(filter("d@mn", &words(&["damn"])), "****");
    }

    #[test]
    fn contains_reports_first_list_entry_that_matches() {
        assert_eq!(
            contains_banned_word("you damn fool", &words(&["damn"])),
            Some("damn".to_string())
        );
        assert_eq!(
            contains_banned_word("crap damn", &words(&["damn", "crap"])),
            Some("damn".to_string())
        );
        assert_eq!(contains_banned_word("assignment", &words(&["ass"])), None);
    }

    #[test]
    fn filter_is_idempotent() {
        let list = words(&["damn", "crap", "ass"]);
        for input in [
            "you damn fool",
            "d a m n",
            "damn crap",
            "assignment",
            "DAMN",
        ] {
            let once = filter(input, &list);
            assert_eq!(filter(&once, &list), once, "{input}");
        }
    }

    #[test]
    fn default_filter_masks_a_default_word() {
        assert_eq!(filter_default("damn"), "****");
        assert_eq!(filter_default("hello"), "hello");
    }

    #[test]
    fn punctuation_and_boundaries_match_csharp() {
        assert_eq!(filter("damn!", &words(&["damn"])), "****!");
        assert_eq!(filter("(damn)", &words(&["damn"])), "(****)");
        assert_eq!(filter("my ass.", &words(&["ass"])), "my ***.");
        assert_eq!(filter("my ass hurts", &words(&["ass"])), "my *** hurts");
        assert_eq!(filter("that was damn", &words(&["damn"])), "that was ****");
    }

    #[test]
    fn clean_and_embedded_sentences_match_csharp() {
        for text in [
            "hello there friend",
            "The quick brown fox jumps over the lazy dog.",
            "a simple sentence",
        ] {
            assert_eq!(filter(text, &words(&["ass"])), text);
        }
        for (text, word) in [
            ("assignment", "ass"),
            ("class", "ass"),
            ("bass", "ass"),
            ("assassinate", "ass"),
            ("scrape", "crap"),
            ("crappy", "crap"),
            ("damnation", "damn"),
            ("car-479129", "crap"),
        ] {
            assert_eq!(filter(text, &words(&[word])), text, "{text}");
        }
    }

    #[test]
    fn insertions_and_homoglyphs_match_csharp() {
        assert_eq!(filter("d a m n", &words(&["damn"])), "* * * *");
        assert_eq!(filter("d.a.m.n", &words(&["damn"])), "*.*.*.*");
        assert_eq!(filter("da\u{200B}mn", &words(&["damn"])), "**\u{200B}**");
        assert_eq!(filter("d@mn", &words(&["damn"])), "****");
        assert_eq!(filter("d4mn", &words(&["damn"])), "****");
        assert_eq!(filter("d\u{03B1}mn", &words(&["damn"])), "****");
        assert_eq!(
            filter("\u{FF44}\u{FF41}\u{FF4D}\u{FF4E}", &words(&["damn"])),
            "****"
        );
        assert_eq!(filter("d\u{00E2}mn", &words(&["damn"])), "d\u{00E2}mn");
    }

    #[test]
    fn combining_marks_belong_to_the_letter_before_them() {
        // .NET treats "n" plus a combining accent as one element that is not an "n".
        assert_eq!(filter("damn\u{0301}", &words(&["damn"])), "damn\u{0301}");
        assert_eq!(
            filter("damn \u{1F600}\u{1F3FD}", &words(&["damn"])),
            "**** \u{1F600}\u{1F3FD}"
        );
    }

    #[test]
    fn phrases_and_repetition_match_csharp() {
        assert_eq!(
            filter("please go die now", &words(&["go die"])),
            "please ****** now"
        );
        assert_eq!(
            filter("go outside and die", &words(&["go die"])),
            "go outside and die"
        );
        assert_eq!(filter("damn crap", &words(&["damn", "crap"])), "**** ****");
        assert_eq!(
            filter("damn damn damn", &words(&["damn"])),
            "**** **** ****"
        );
    }
}
