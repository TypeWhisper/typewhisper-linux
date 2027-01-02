//! The characters Parakeet's vocabulary has no token for, ported from the
//! Windows app's sherpa-onnx plugin (`UnknownTokens.cs`): `&`, brackets,
//! dashes, typographic quotes and apostrophes, and the Greek final sigma.
//!
//! Parakeet v3 leaves them out. Ultra learned to write them and gives `<unk>`
//! in their place. The neighbours mostly tell which character it stands for:
//!
//! - between capitals `&`, as in `M&A`;
//! - at the end of a lowercase Greek word `ς`;
//! - before a capital an opening quote, so a space keeps the words apart;
//! - between lowercase letters an apostrophe, as in Maltese `f'żewġ`.
//!
//! Anywhere else it is dropped, so the marker never reaches the user's text.

use crate::segments::Token;

const MARKER: &str = "<unk>";

/// What a marker between two characters stands for.
fn replacement(before: Option<char>, after: Option<char>) -> &'static str {
    let is = |c: Option<char>, test: fn(char) -> bool| c.is_some_and(test);
    let word = |c: char| c.is_alphanumeric() || c == '_';
    if is(before, char::is_uppercase) && is(after, char::is_uppercase) {
        "&"
    } else if is(before, lowercase_greek) && !is(after, char::is_alphanumeric) {
        "ς"
    } else if is(before, char::is_alphanumeric) && is(after, char::is_uppercase) {
        " "
    } else if is(before, char::is_lowercase) && is(after, char::is_lowercase) {
        "'"
    } else if is(before, word) && is(after, word) {
        ""
    } else {
        " "
    }
}

/// Lowercase Greek and Greek Extended.
fn lowercase_greek(c: char) -> bool {
    matches!(c, '\u{03AC}'..='\u{03CE}' | '\u{1F00}'..='\u{1FFF}')
}

fn closes(c: char) -> bool {
    ",.;:!?)]}…".contains(c)
}

/// Replaces or removes every marker in `text` and repairs the spaces around it.
pub fn resolve(text: String) -> String {
    if !text.contains(MARKER) {
        return text;
    }
    let mut resolved = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = rest.find(MARKER) {
        resolved.push_str(&rest[..at]);
        // Of two markers in a row, neither has a letter on both sides.
        let before = match at {
            0 if rest.len() < text.len() => Some('>'),
            _ => rest[..at].chars().next_back(),
        };
        rest = &rest[at + MARKER.len()..];
        resolved.push_str(replacement(before, rest.chars().next()));
    }
    resolved.push_str(rest);

    let mut tidy = String::with_capacity(resolved.len());
    for c in resolved.trim().chars() {
        if c == ' ' && tidy.ends_with(' ') {
            continue;
        }
        if closes(c) {
            tidy.truncate(tidy.trim_end_matches(' ').len());
        }
        tidy.push(c);
    }
    tidy
}

/// Replaces or drops the tokens that are a marker, so that the segments have
/// the words of [`resolve`]'s text.
pub fn resolve_tokens(tokens: Vec<Token>) -> Vec<Token> {
    let marks = |token: &Token| token.text.contains(MARKER);
    if !tokens.iter().any(marks) {
        return tokens;
    }
    let edge = |text: &str, last: bool| {
        let mut chars = text.chars();
        let c = if last {
            chars.next_back()
        } else {
            chars.next()
        };
        c.map(|c| if c == '▁' { ' ' } else { c })
    };
    let resolved: Vec<Option<String>> = tokens
        .iter()
        .enumerate()
        .map(|(index, token)| {
            let Some((head, tail)) = token.text.split_once(MARKER) else {
                return Some(token.text.clone());
            };
            let before = edge(head, true).or_else(|| {
                let previous = tokens.get(index.checked_sub(1)?)?;
                edge(&previous.text, true)
            });
            let after = edge(tail, false).or_else(|| edge(&tokens.get(index + 1)?.text, false));
            let text = format!("{head}{}{tail}", replacement(before, after));
            let blank = text.chars().all(|c| c == ' ' || c == '▁');
            // A space only matters before a word that does not begin with one.
            let keep = !blank || (!text.is_empty() && after.is_some_and(char::is_alphanumeric));
            keep.then_some(text)
        })
        .collect();
    let mut kept: Vec<Token> = Vec::with_capacity(tokens.len());
    for (token, text) in tokens.into_iter().zip(resolved) {
        let Some(text) = text else { continue };
        if text.starts_with(closes) {
            // As in the text, no space stays before closing punctuation.
            while let Some(last) = kept.last_mut() {
                let length = last.text.trim_end_matches([' ', '▁']).len();
                last.text.truncate(length);
                if length > 0 {
                    break;
                }
                kept.pop();
            }
        }
        kept.push(Token { text, ..token });
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::segments::group;

    /// The cases of the Windows plugin's tests.
    const CASES: &[(&str, &str)] = &[
        (
            "whether that's an M<unk>A or supporting new products",
            "whether that's an M&A or supporting new products",
        ),
        (
            "booked directly into P<unk>L, into the selling cost line.",
            "booked directly into P&L, into the selling cost line.",
        ),
        ("die Ä<unk>Ö-Regel", "die Ä&Ö-Regel"),
        ("hello <unk>… world", "hello… world"),
        ("{set <unk>} done", "{set} done"),
        (
            "compared by infrared spectroscopy <unk> FTIR.",
            "compared by infrared spectroscopy FTIR.",
        ),
        (
            "alongside the word <unk>say<unk> for you",
            "alongside the word say for you",
        ),
        (
            "Er sagte: <unk>Morgen geht es los.<unk>",
            "Er sagte: Morgen geht es los.",
        ),
        (
            "is the 'pay amolai<unk>, bred with olive oil",
            "is the 'pay amolai, bred with olive oil",
        ),
        ("<unk>Hello there<unk>", "Hello there"),
        (
            "Η δέκα τη καταιγίδα τη<unk> εποχή<unk> των Ατλαντικών",
            "Η δέκα τη καταιγίδα της εποχής των Ατλαντικών",
        ),
        (
            "Επίση<unk>, μετά την επανάσταση",
            "Επίσης, μετά την επανάσταση",
        ),
        ("εναντίον του<unk>.", "εναντίον τους."),
        (
            "Se avete visto il film<unk>Il mistero dei Templari<unk>, potreste",
            "Se avete visto il film Il mistero dei Templari, potreste",
        ),
        (
            "Se avete visto il film,<unk>Il mistero dei Templari<unk>, potreste",
            "Se avete visto il film, Il mistero dei Templari, potreste",
        ),
        (
            "hakati nimetama<unk>Kopersiooniks Dragoon.",
            "hakati nimetama Kopersiooniks Dragoon.",
        ),
        (
            "Karpaneto kompeta f<unk>żewġ triela",
            "Karpaneto kompeta f'żewġ triela",
        ),
        (
            "ħafna mezzi oħra ta<unk> trasport.",
            "ħafna mezzi oħra ta trasport.",
        ),
        ("one<unk><unk> two", "one two"),
        ("<unk>", ""),
    ];

    /// One token for each marker and for each run of other characters in a word.
    fn tokens(text: &str) -> Vec<Token> {
        let mut pieces: Vec<String> = Vec::new();
        for (index, word) in text.split(' ').enumerate() {
            let space = if index > 0 { " " } else { "" };
            let mut parts = word.split(MARKER);
            pieces.push(format!("{space}{}", parts.next().unwrap()));
            for part in parts {
                pieces.push(MARKER.into());
                pieces.push(part.into());
            }
        }
        pieces.retain(|piece| !piece.is_empty());
        pieces
            .into_iter()
            .enumerate()
            .map(|(index, text)| Token {
                text,
                start: index as f64 * 0.1,
                duration: Some(0.1),
            })
            .collect()
    }

    #[test]
    fn markers_become_the_character_their_neighbours_call_for_or_go() {
        for (raw, expected) in CASES {
            assert_eq!(resolve((*raw).to_owned()), *expected);
        }
        let clean = "no markers  here ,".to_owned();
        assert_eq!(resolve(clean.clone()), clean);
    }

    #[test]
    fn segments_have_the_words_of_the_text() {
        for (raw, expected) in CASES {
            let segments = group(&resolve_tokens(tokens(raw)));
            let text: Vec<&str> = segments.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(text.join(" "), *expected, "{raw}");
        }
    }

    #[test]
    fn a_sentence_ends_before_a_closing_quote() {
        let segments = group(&resolve_tokens(tokens("Er sagte: <unk>Los.<unk> Dann")));
        let text: Vec<&str> = segments.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, ["Er sagte: Los.", "Dann"]);
    }

    #[test]
    fn tokens_without_a_marker_stay_as_they_are() {
        let clean = tokens("nothing to do");
        assert_eq!(resolve_tokens(clean.clone()), clean);
    }
}
