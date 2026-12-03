//! Spoken punctuation, as the macOS app's `SpeechPunctuationService`:
//! commands such as "comma" or "open parenthesis" become their characters.
//! The rules are the macOS ones, for English, German, Italian and Japanese.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

use super::numbers::is_line_break;

pub mod profiles;

/// The rules of the macOS app, as it bundles them.
const RULES: &[(&str, &str)] = &[
    ("de", include_str!("../../punctuation-rules/de.json")),
    ("en", include_str!("../../punctuation-rules/en.json")),
    ("it", include_str!("../../punctuation-rules/it.json")),
    ("ja", include_str!("../../punctuation-rules/ja.json")),
];

/// Start of the Supplementary Private Use Area-A, which speech engines never
/// write: stand-ins for what the rules write.
const PLACEHOLDER_BASE: u32 = 0xF0000;

const OPENING: &str = "([{";
const CLOSING: &str = ")]}";
const INLINE: &str = ",.:;?!";
/// Full-width punctuation, which takes no space on either side.
const UNSPACED: &str = "、。？！：；（）［］｛｝「」『』【】〈〉《》";
const UNSPACED_OPENING: &str = "（［｛「『【〈《";
/// Full-width punctuation that never takes a space before it.
const FULL_WIDTH_TRAILING: &str = "、。，．？！：；）］｝」』】〉》";

/// How much of a dictation the rules rewrite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Text without a spoken command stays as the engine wrote it.
    Selective,
    /// The spacing around punctuation is tidied also without a command.
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Behavior {
    Opening,
    Closing,
    Inline,
}

struct Rule {
    pattern: Regex,
    replacement: String,
    /// What the rule writes until all rules ran, so that a later rule
    /// tells it from the engine's punctuation.
    placeholder: char,
    /// The category `punctuation`: a command next to the same character
    /// gives it only once.
    punctuation: bool,
    /// Attaches to the next word (opening) or the previous one (closing),
    /// for characters such as `"` that are the same on both sides.
    spacing: Option<Behavior>,
    /// A one-word full stop, such as "period" or "punto", which is an
    /// ordinary noun too.
    full_stop_word: bool,
}

/// A spoken phrase and the text it should give, to check whether an engine
/// writes punctuation itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scenario {
    pub spoken: String,
    pub expected: String,
}

/// The rules of one language.
pub struct RuleSet {
    rules: Vec<Rule>,
    scenarios: Vec<Scenario>,
}

/// The rules for a language code such as `de-DE`, if there are any.
pub fn rule_set(language: &str) -> Option<&'static RuleSet> {
    static SETS: OnceLock<HashMap<&'static str, RuleSet>> = OnceLock::new();
    let sets = SETS.get_or_init(|| {
        RULES
            .iter()
            .filter_map(|(code, json)| Some((*code, RuleSet::from_json(json)?)))
            .collect()
    });
    sets.get(super::language_code(language)?.as_str())
}

/// The phrases to check an engine with in a language; none without rules.
pub fn scenarios(language: &str) -> &'static [Scenario] {
    rule_set(language).map_or(&[], |set| &set.scenarios)
}

/// Writes the spoken commands in `text` as characters, in the language of a
/// code such as `it-IT`. Text in a language without rules stays as it is.
pub fn normalize(text: &str, language: &str, mode: Mode) -> String {
    match rule_set(language) {
        Some(set) => set.normalize(text, mode),
        None => text.to_owned(),
    }
}

impl RuleSet {
    /// Reads rules in the macOS format. Like the macOS decoder, it takes no
    /// set with an unknown category or spacing.
    pub fn from_json(json: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(json).ok()?;
        let mut parsed = Vec::new();
        for rule in value.get("rules")?.as_array()? {
            let phrase = rule.get("phrase")?.as_str()?;
            let replacement = rule.get("replacement")?.as_str()?;
            let category = rule.get("category")?.as_str()?;
            if !matches!(
                category,
                "punctuation" | "brackets" | "quotes" | "structural"
            ) {
                return None;
            }
            let spacing = match rule.get("spacing") {
                None | Some(Value::Null) => None,
                Some(spacing) => match spacing.as_str()? {
                    "opening" => Some(Behavior::Opening),
                    "closing" => Some(Behavior::Closing),
                    _ => return None,
                },
            };
            parsed.push((phrase, replacement, category == "punctuation", spacing));
        }
        let mut scenarios = Vec::new();
        for scenario in value.get("verificationScenarios")?.as_array()? {
            scenarios.push(Scenario {
                spoken: scenario.get("spoken")?.as_str()?.to_owned(),
                expected: scenario.get("expected")?.as_str()?.to_owned(),
            });
        }

        // Longer phrases first, so "punto interrogativo" wins over "punto".
        parsed.sort_by_key(|(phrase, ..)| Reverse(phrase.graphemes(true).count()));
        let rules = parsed
            .into_iter()
            .enumerate()
            .filter_map(|(index, (phrase, replacement, punctuation, spacing))| {
                let words: Vec<String> = phrase.split_whitespace().map(regex::escape).collect();
                if words.is_empty() {
                    return None;
                }
                let pattern = Regex::new(&format!("(?i){}", words.join(r"\s+"))).ok()?;
                Some(Rule {
                    pattern,
                    replacement: replacement.to_owned(),
                    placeholder: char::from_u32(PLACEHOLDER_BASE + index as u32)?,
                    punctuation,
                    spacing,
                    full_stop_word: words.len() == 1 && replacement == ".",
                })
            })
            .collect();
        Some(Self { rules, scenarios })
    }

    pub fn normalize(&self, text: &str, mode: Mode) -> String {
        if text.is_empty() {
            return String::new();
        }
        let mut result = text.to_owned();
        let mut applied = false;
        for rule in &self.rules {
            let updated = replace_phrase(rule, &result, mode);
            if updated != result {
                applied = true;
                result = updated;
            }
        }
        if mode == Mode::Selective && !applied {
            return text.to_owned();
        }

        // Characters without spacing of their own are spaced as written.
        for rule in self.rules.iter().filter(|rule| rule.spacing.is_none()) {
            result = result.replace(rule.placeholder, &rule.replacement);
        }
        let placeholders: HashMap<char, Behavior> = self
            .rules
            .iter()
            .filter_map(|rule| Some((rule.placeholder, rule.spacing?)))
            .collect();
        let mut spaced = normalize_spacing(&result, &placeholders);
        for rule in self.rules.iter().filter(|rule| rule.spacing.is_some()) {
            spaced = spaced.replace(rule.placeholder, &rule.replacement);
        }
        spaced
    }
}

/// Takes out the space an engine such as Apple Speech leaves before
/// full-width punctuation ("ですか ？"), which never has one.
pub fn remove_spaces_before_full_width_punctuation(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    let mut result = String::with_capacity(text.len());
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if is_horizontal_space(character) && index > 0 && !characters[index - 1].is_whitespace() {
            let mut end = index;
            while end < characters.len() && is_horizontal_space(characters[end]) {
                end += 1;
            }
            if !characters
                .get(end)
                .is_some_and(|next| FULL_WIDTH_TRAILING.contains(*next))
            {
                result.extend(&characters[index..end]);
            }
            index = end;
            continue;
        }
        result.push(character);
        index += 1;
    }
    result
}

/// A tab or a space separator, as `\h` in the macOS pattern.
fn is_horizontal_space(character: char) -> bool {
    matches!(
        character,
        '\t' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

/// Replaces each whole phrase of the rule in `text` with its placeholder,
/// and trims the spaces at both ends of the result. Line breaks there stay;
/// the macOS app trims them too.
fn replace_phrase(rule: &Rule, text: &str, mode: Mode) -> String {
    let mut found = phrase_ranges(&rule.pattern, text);
    if rule.full_stop_word && mode == Mode::Selective {
        found.retain(|range| ends_sentence(text, range));
    }
    if found.is_empty() {
        return text.to_owned();
    }
    let mut result = String::with_capacity(text.len());
    let mut last = 0;
    for range in found {
        result.push_str(&text[last..range.start]);
        if !is_duplicate(text, &range, &rule.replacement, rule.punctuation) {
            result.push(rule.placeholder);
        }
        last = range.end;
    }
    result.push_str(&text[last..]);
    result
        .trim_matches(|c: char| c.is_whitespace() && !is_line_break(c))
        .to_owned()
}

/// Whether a full stop at `range` can end a sentence: nothing, punctuation
/// or a capital follows it, but no lower-case word or number. Where the
/// engine may write punctuation itself, "the trial period ends tomorrow"
/// keeps its noun. The macOS app writes "the trial. ends tomorrow".
fn ends_sentence(text: &str, range: &Range<usize>) -> bool {
    text[range.end..]
        .chars()
        .find(|c| !c.is_whitespace())
        .is_none_or(|next| !(next.is_lowercase() || next.is_numeric()))
}

/// Where the phrase stands as words of its own. A phrase glued to `#` or `@`
/// is a tag or a handle ("#hashtag", "@period"), not a dictated symbol.
fn phrase_ranges(pattern: &Regex, text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(candidate) = pattern.find_at(text, at) {
        let before = text[..candidate.start()].chars().next_back();
        let after = text[candidate.end()..].chars().next();
        let free_before = before.is_none_or(|c| !(is_letter_or_number(c) || c == '#' || c == '@'));
        let free_after = after.is_none_or(|c| !is_letter_or_number(c));
        if free_before && free_after && !candidate.is_empty() {
            found.push(candidate.range());
            at = candidate.end();
        } else {
            // The next start may lie inside this one, as the macOS pattern
            // tries every start.
            at = candidate.start()
                + text[candidate.start()..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
        }
        if at > text.len() {
            break;
        }
    }
    found
}

fn is_letter_or_number(character: char) -> bool {
    static LETTER_OR_NUMBER: OnceLock<Regex> = OnceLock::new();
    let pattern = LETTER_OR_NUMBER.get_or_init(|| Regex::new(r"^[\p{L}\p{N}]$").unwrap());
    pattern.is_match(character.encode_utf8(&mut [0; 4]))
}

/// A punctuation command right next to the character it stands for, which the
/// engine wrote already: "come stai punto interrogativo?" gives one "?". What
/// an earlier rule wrote is still its placeholder, so "period full stop"
/// gives two. The macOS app writes one there.
fn is_duplicate(text: &str, range: &Range<usize>, replacement: &str, punctuation: bool) -> bool {
    if !punctuation {
        return false;
    }
    let mut graphemes = replacement.graphemes(true);
    let (Some(character), None) = (graphemes.next(), graphemes.next()) else {
        return false;
    };
    let before = text[..range.start]
        .graphemes(true)
        .rev()
        .find(|g| !is_whitespace(g));
    let after = text[range.end..]
        .graphemes(true)
        .find(|g| !is_whitespace(g));
    [before, after]
        .into_iter()
        .flatten()
        .any(|neighbour| canonical(neighbour) == canonical(character))
}

/// Full-width punctuation as its ASCII counterpart.
fn canonical(character: &str) -> &str {
    match character {
        "。" => ".",
        "、" => ",",
        "？" => "?",
        "！" => "!",
        "：" => ":",
        "；" => ";",
        other => other,
    }
}

fn is_whitespace(grapheme: &str) -> bool {
    grapheme.chars().next().is_some_and(char::is_whitespace)
}

fn is_member(grapheme: &str, set: &str) -> bool {
    !grapheme.is_empty() && grapheme.chars().all(|c| set.contains(c))
}

fn behavior(grapheme: &str, placeholders: &HashMap<char, Behavior>) -> Option<Behavior> {
    let mut characters = grapheme.chars();
    let (Some(character), None) = (characters.next(), characters.next()) else {
        return None;
    };
    if let Some(behavior) = placeholders.get(&character) {
        return Some(*behavior);
    }
    if OPENING.contains(character) {
        Some(Behavior::Opening)
    } else if CLOSING.contains(character) {
        Some(Behavior::Closing)
    } else if INLINE.contains(character) {
        Some(Behavior::Inline)
    } else {
        None
    }
}

/// Kana, CJK ideographs and full-width forms, which take no spaces.
fn is_unspaced_script(grapheme: &str) -> bool {
    grapheme.chars().all(|c| {
        matches!(
            u32::from(c),
            0x3040..=0x30FF
                | 0x3400..=0x9FFF
                | 0x20000..=0x2A6DF
                | 0x2A700..=0x2B73F
                | 0x2B740..=0x2B81F
                | 0x2B820..=0x2CEAF
                | 0x2CEB0..=0x2EBEF
                | 0x30000..=0x323AF
                | 0xF900..=0xFAFF
                | 0xFF00..=0xFFEF
        )
    })
}

/// Spaces around punctuation as in writing: none before a comma or a closing
/// bracket, none after an opening one, none around full-width punctuation
/// next to Japanese or Chinese, and one space for each run of whitespace.
/// A run with line breaks keeps them and loses its spaces, and punctuation
/// that attaches to the word before goes in front of them: "ciao\n, mondo"
/// becomes "ciao,\nmondo". The macOS app makes such a run one space too and
/// joins the lines.
fn normalize_spacing(text: &str, placeholders: &HashMap<char, Behavior>) -> String {
    let graphemes: Vec<&str> = text.graphemes(true).collect();
    let mut result: Vec<&str> = Vec::with_capacity(graphemes.len());
    // Each run of whitespace is scanned once.
    let mut next_non_whitespace = 0;
    // Line breaks that wait for the punctuation after them.
    let mut breaks: Vec<&str> = Vec::new();
    for (index, &grapheme) in graphemes.iter().enumerate() {
        if is_whitespace(grapheme) {
            let next = graphemes.get(index + 1).copied();
            if next_non_whitespace <= index {
                next_non_whitespace = index;
                while next_non_whitespace < graphemes.len()
                    && is_whitespace(graphemes[next_non_whitespace])
                {
                    next_non_whitespace += 1;
                }
                breaks.extend(
                    graphemes[index..next_non_whitespace]
                        .iter()
                        .filter(|run| run.chars().any(is_line_break)),
                );
            }
            let following = graphemes.get(next_non_whitespace).copied();
            if !breaks.is_empty() {
                if !following.is_some_and(|f| attaches_to_previous(f, placeholders)) {
                    push_breaks(&mut result, &mut breaks);
                }
                continue;
            }
            let previous = result.last().copied();
            // No spaces start a line.
            if previous.is_some_and(|p| p.chars().any(is_line_break)) {
                continue;
            }

            if previous.and_then(|p| behavior(p, placeholders)) == Some(Behavior::Opening) {
                continue;
            }
            if let Some(previous) = previous
                && is_member(previous, UNSPACED)
                && removes_space_after_unspaced(previous, following)
            {
                continue;
            }
            if following.is_some_and(|f| is_member(f, UNSPACED)) {
                continue;
            }
            if let Some(next_behavior) = next.and_then(|n| behavior(n, placeholders)) {
                if next_behavior == Behavior::Opening && previous.is_some_and(|p| !is_whitespace(p))
                {
                    result.push(" ");
                }
                continue;
            }
            if previous.is_some_and(|p| !is_whitespace(p)) {
                result.push(" ");
            }
            continue;
        }

        if !breaks.is_empty() && !attaches_to_previous(grapheme, placeholders) {
            push_breaks(&mut result, &mut breaks);
        }
        if let Some(behavior) = behavior(grapheme, placeholders)
            && behavior != Behavior::Opening
        {
            while result.last() == Some(&" ") {
                result.pop();
            }
        }
        result.push(grapheme);
    }
    push_breaks(&mut result, &mut breaks);
    result.concat()
}

/// Closing brackets and the punctuation that ends a word or sentence, which
/// take no space before them.
fn attaches_to_previous(grapheme: &str, placeholders: &HashMap<char, Behavior>) -> bool {
    matches!(
        behavior(grapheme, placeholders),
        Some(Behavior::Closing | Behavior::Inline)
    ) || is_member(grapheme, FULL_WIDTH_TRAILING)
}

/// Ends the line with `breaks`, without the spaces before them.
fn push_breaks<'a>(result: &mut Vec<&'a str>, breaks: &mut Vec<&'a str>) {
    if breaks.is_empty() {
        return;
    }
    while result.last() == Some(&" ") {
        result.pop();
    }
    result.append(breaks);
}

fn removes_space_after_unspaced(previous: &str, next: Option<&str>) -> bool {
    if is_member(previous, UNSPACED_OPENING) {
        return true;
    }
    next.is_none_or(is_unspaced_script)
}

#[cfg(test)]
mod tests;
