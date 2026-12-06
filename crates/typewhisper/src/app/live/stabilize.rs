//! The text of a dictation while the user speaks, kept steady as the engine
//! sends new text, as the macOS app's `StreamingHandler` does: text shown
//! once stays, and only what is new is added, also when each text covers
//! only the last seconds of the recording. While the user is silent, text
//! that only adds words is likely made up and does not show. And a stream
//! that stays connected but stops returning text is found at its end, so
//! that the whole recording goes to the engine instead.

use gtk::glib;
use tw_platform::audio::SAMPLE_RATE;

use crate::silence::{FRAME_SAMPLES, frame_contains_speech};

/// Silence after which text that only adds words is held back, in seconds.
const SUSTAINED_SILENCE: f64 = 1.4;
/// Speech a stream may get without new text before a final result that
/// adds no text counts as a stream that stopped transcribing, in seconds.
const STALL_SPEECH: f64 = 5.0;

/// What a stretch of audio holds, in seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Activity {
    pub duration: f64,
    pub speech: f64,
    pub contains_speech: bool,
    /// The silence at its end.
    pub trailing_quiet: f64,
}

impl Activity {
    /// Reads `samples` in frames of 100 ms, as the silence stop does.
    pub(super) fn of(samples: &[f32]) -> Self {
        let rate = f64::from(SAMPLE_RATE);
        let mut activity = Self {
            duration: samples.len() as f64 / rate,
            ..Self::default()
        };
        for frame in samples.chunks(FRAME_SAMPLES) {
            let seconds = frame.len() as f64 / rate;
            if frame_contains_speech(frame) {
                activity.contains_speech = true;
                activity.speech += seconds;
                activity.trailing_quiet = 0.0;
            } else {
                activity.trailing_quiet += seconds;
            }
        }
        activity
    }

    /// Whether a window of audio is worth transcribing for the preview: it
    /// holds speech, and the user has not been silent for long at its end.
    pub(super) fn worth_previewing(&self) -> bool {
        self.contains_speech && self.trailing_quiet < SUSTAINED_SILENCE
    }
}

/// Whether the user has spoken, and how long they have been silent since.
#[derive(Clone, Copy, Debug, Default)]
struct Gate {
    heard_speech: bool,
    quiet: f64,
}

impl Gate {
    fn update(&mut self, activity: &Activity) {
        if activity.contains_speech {
            self.heard_speech = true;
            self.quiet = activity.trailing_quiet;
        } else {
            self.quiet += activity.duration;
        }
    }

    /// Text that only adds words is likely made up now.
    fn holds_back(&self) -> bool {
        !self.heard_speech || self.quiet >= SUSTAINED_SILENCE
    }
}

/// The text of one dictation as it shows, and what tells whether its stream
/// still transcribes.
#[derive(Debug, Default)]
pub(super) struct Tracker {
    /// The text shown so far.
    shown: String,
    /// The last text the engine sent, as it sent it.
    last: String,
    gate: Gate,
    /// The most letters and digits the shown text had.
    longest: usize,
    /// The speech the stream got since the shown text last grew, in seconds.
    unanswered: f64,
}

impl Tracker {
    /// The text shown so far.
    #[cfg(test)]
    fn shown(&self) -> &str {
        &self.shown
    }

    /// Takes `activity` of audio the stream got, once it has it.
    pub(super) fn sent(&mut self, activity: &Activity) {
        self.gate.update(activity);
        self.unanswered += activity.speech;
    }

    /// Takes a text of the engine and returns the text to show, or `None`
    /// when there is nothing new to show. With `gated`, text that only adds
    /// words while the user is silent is held back. A text that covers
    /// only the last seconds joins the text so far.
    pub(super) fn text(&mut self, text: &str, gated: bool) -> Option<String> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let stable = stabilize(&self.shown, text);
        if gated && self.gate.holds_back() && only_adds_words(&self.shown, &stable) {
            return None;
        }
        // Text held back says nothing about whether the stream still
        // transcribes.
        self.show(text, stable)
    }

    /// Takes the text of the last seconds of a recording that began before
    /// them, as the local preview transcribes them, and returns the text to
    /// show, or `None` when there is nothing new to show. The text so far
    /// stays up to the window's first words, and after them the window's
    /// text takes over: it is the newer transcription of what follows.
    pub(super) fn window_text(&mut self, text: &str) -> Option<String> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let joined = join_window(&self.shown, text).unwrap_or_else(|| stabilize(&self.shown, text));
        self.show(text, joined)
    }

    /// Shows `stable`, which the engine's `text` led to; `None` when it is
    /// what shows already.
    fn show(&mut self, text: &str, stable: String) -> Option<String> {
        self.last = text.to_owned();
        let length = compact(&stable).chars().count();
        if length > self.longest {
            self.longest = length;
            self.unanswered = 0.0;
        }
        if stable == self.shown {
            return None;
        }
        self.shown = stable.clone();
        Some(stable)
    }

    /// Whether the stream stopped transcribing: it got speech after its text
    /// last grew, and its final text adds no letters or digits to what it
    /// sent before. Counting characters rather than words keeps languages
    /// without spaces, as Chinese, comparable.
    pub(super) fn stalled(&self, final_text: &str) -> bool {
        if self.unanswered < STALL_SPEECH {
            return false;
        }
        let earlier = [&self.last, &self.shown]
            .iter()
            .map(|text| compact(text).chars().count())
            .max()
            .unwrap_or_default();
        compact(final_text).chars().count() <= earlier
    }

    /// The text shown in place of a final text that looks like a short,
    /// unrelated tail of a much longer text shown before.
    pub(super) fn instead_of(&self, final_text: &str) -> Option<String> {
        prefers_shown(final_text.trim(), self.shown.trim()).then(|| self.shown.trim().to_owned())
    }
}

/// Whether `stable` only adds words to `shown`.
fn only_adds_words(shown: &str, stable: &str) -> bool {
    let (shown, stable) = (shown.trim(), stable.trim());
    if stable.is_empty() || words(stable).len() <= words(shown).len() {
        return false;
    }
    shown.is_empty() || stable.starts_with(shown)
}

/// Keeps `confirmed` and adds only what is new in `new`, as the macOS app's
/// `stabilizeText`.
pub(super) fn stabilize(confirmed: &str, new: &str) -> String {
    let (confirmed, new) = (confirmed.trim(), new.trim());
    if confirmed.is_empty() {
        return new.to_owned();
    }
    if new.is_empty() || new == confirmed {
        return confirmed.to_owned();
    }
    if new.starts_with(confirmed) {
        return new.to_owned();
    }
    if confirmed.contains(new) {
        return confirmed.to_owned();
    }
    if looks_like_correction(confirmed, new) {
        return new.to_owned();
    }
    if let Some(overlap) = suffix_prefix_overlap(confirmed, new) {
        let tail: String = new.chars().skip(overlap).collect();
        return append(confirmed, &tail);
    }
    if let Some(tail) = fuzzy_overlap_tail(confirmed, new) {
        return append(confirmed, tail);
    }
    if let Some(tail) = repeated_prefix_tail(confirmed, new) {
        return append(confirmed, tail);
    }
    append(confirmed, new)
}

/// A word of a text: its folded form, and the byte where it ends.
#[derive(Debug)]
struct Word {
    folded: String,
    end: usize,
}

/// The words of `text`: runs of letters, digits and apostrophes.
fn words(text: &str) -> Vec<Word> {
    let mut words = Vec::new();
    let mut start = None;
    for (index, character) in text.char_indices() {
        if character.is_alphanumeric() || character == '\'' {
            start.get_or_insert(index);
        } else if let Some(begin) = start.take() {
            push_word(&mut words, &text[begin..index], index);
        }
    }
    if let Some(begin) = start {
        push_word(&mut words, &text[begin..], text.len());
    }
    words
}

fn push_word(words: &mut Vec<Word>, word: &str, end: usize) {
    let folded = fold(word);
    if !folded.is_empty() {
        words.push(Word { folded, end });
    }
}

/// Lower case without accents, as Foundation's case- and
/// diacritic-insensitive folding.
fn fold(text: &str) -> String {
    glib::normalize(text, glib::NormalizeMode::Default)
        .chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .collect::<String>()
        .to_lowercase()
}

/// Only the letters and digits of `text`, folded.
fn compact(text: &str) -> String {
    fold(text).chars().filter(|c| c.is_alphanumeric()).collect()
}

/// The characters of `text` that are not white space.
fn content_length(text: &str) -> usize {
    text.chars().filter(|c| !c.is_whitespace()).count()
}

/// Whether two words are the same, allowing a short ending to differ, as in
/// "Dreh" and "drehe".
fn words_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (a_length, b_length) = (a.chars().count(), b.chars().count());
    let (shorter, longer) = (a_length.min(b_length), a_length.max(b_length));
    shorter >= 4 && longer - shorter <= 2 && (a.starts_with(b) || b.starts_with(a))
}

/// Whether `new` corrects `confirmed` rather than adding to it: the same
/// letters, a long common start, or mostly the same words.
fn looks_like_correction(confirmed: &str, new: &str) -> bool {
    let (compact_confirmed, compact_new) = (compact(confirmed), compact(new));
    if compact_confirmed == compact_new {
        return true;
    }
    if compact_confirmed.chars().count() >= 8 && compact_new.starts_with(&compact_confirmed) {
        return true;
    }
    let (a, b): (Vec<char>, Vec<char>) = (confirmed.chars().collect(), new.chars().collect());
    let shortest = a.len().min(b.len());
    if shortest == 0 {
        return false;
    }
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let ratio = a.len().max(b.len()) as f64 / shortest as f64;
    if common >= (shortest / 2).max(8) && ratio <= 1.6 {
        return true;
    }
    looks_like_correction_by_words(confirmed, new)
}

fn looks_like_correction_by_words(confirmed: &str, new: &str) -> bool {
    let (confirmed, new) = (words(confirmed), words(new));
    if confirmed.len() < 4 || new.len() < 4 {
        return false;
    }
    let matched = matched_words(&new, &confirmed) as f64;
    let ratio = confirmed.len().max(new.len()) as f64 / confirmed.len().min(new.len()) as f64;
    matched / new.len() as f64 >= 0.72 && matched / confirmed.len() as f64 >= 0.60 && ratio <= 1.5
}

/// The longest run of words of `a` that appear in `b` in the same order.
fn matched_words(a: &[Word], b: &[Word]) -> usize {
    let mut previous = vec![0; b.len() + 1];
    for word in a {
        let mut current = vec![0; b.len() + 1];
        for (index, other) in b.iter().enumerate() {
            current[index + 1] = if words_match(&word.folded, &other.folded) {
                previous[index] + 1
            } else {
                previous[index + 1].max(current[index])
            };
        }
        previous = current;
    }
    previous[b.len()]
}

/// How many characters at the start of `new` repeat the end of `confirmed`,
/// at least a few.
fn suffix_prefix_overlap(confirmed: &str, new: &str) -> Option<usize> {
    let (a, b): (Vec<char>, Vec<char>) = (confirmed.chars().collect(), new.chars().collect());
    let most = a.len().min(b.len());
    if most == 0 {
        return None;
    }
    let least = most.min((most / 4).clamp(8, 20));
    (least..=most)
        .rev()
        .find(|&length| a[a.len() - length..] == b[..length])
}

/// The rest of `new` after its first words, which repeat the last words of
/// `confirmed` with small differences.
fn fuzzy_overlap_tail<'a>(confirmed: &str, new: &'a str) -> Option<&'a str> {
    let (confirmed_words, new_words) = (words(confirmed), words(new));
    let most = confirmed_words.len().min(new_words.len()).min(8);
    if most < 2 {
        return None;
    }
    for count in (2..=most).rev() {
        let prefix = &new_words[..count];
        let widest = confirmed_words.len().min(count + 2);
        for window in (count..=widest).rev() {
            let suffix = &confirmed_words[confirmed_words.len() - window..];
            if prefix_matches(prefix, suffix) {
                return Some(new[prefix[count - 1].end..].trim());
            }
        }
    }
    None
}

/// The rest of `new` after a first sentence that repeats words from
/// anywhere in `confirmed`, as after a pause.
fn repeated_prefix_tail<'a>(confirmed: &str, new: &'a str) -> Option<&'a str> {
    let (confirmed_words, new_words) = (words(confirmed), words(new));
    if confirmed_words.len() < 6 || new_words.len() < 6 {
        return None;
    }
    let first_sentence = first_sentence_words(new, &new_words);
    let most = first_sentence.unwrap_or(new_words.len() - 1).min(14);
    if most < 6 {
        return None;
    }
    for count in (6..=most).rev() {
        let prefix = &new_words[..count];
        let widest = confirmed_words.len().min(count + 4);
        for window in (count..=widest).rev() {
            for start in 0..=(confirmed_words.len() - window) {
                if prefix_matches(prefix, &confirmed_words[start..start + window]) {
                    return Some(new[prefix[count - 1].end..].trim());
                }
            }
        }
    }
    None
}

/// The words of `text` up to its first ".", "!" or "?".
fn first_sentence_words(text: &str, words: &[Word]) -> Option<usize> {
    let end = text.find(['.', '!', '?'])?;
    let count = words.iter().take_while(|word| word.end <= end).count();
    (count > 0).then_some(count)
}

/// Whether `prefix` appears in `window` in order, allowing a third of its
/// words, at most two, to be missing, as long as its last word is there.
fn prefix_matches(prefix: &[Word], window: &[Word]) -> bool {
    let allowed = (prefix.len() / 3).min(2);
    let (mut search, mut matched, mut skipped) = (0, 0, 0);
    let mut last_matched = None;
    for (index, word) in prefix.iter().enumerate() {
        let found = window[search.min(window.len())..]
            .iter()
            .position(|other| words_match(&other.folded, &word.folded));
        match found {
            Some(offset) => {
                matched += 1;
                last_matched = Some(index);
                search += offset + 1;
            }
            None => {
                skipped += 1;
                if skipped > allowed {
                    return false;
                }
            }
        }
    }
    matched >= 2.max(prefix.len() - allowed) && last_matched == Some(prefix.len() - 1)
}

/// Punctuation, as Foundation's `punctuationCharacters`, which Rust has only
/// for ASCII.
fn is_punctuation(character: char) -> bool {
    matches!(
        character,
        '!' | '"'
            | '#'
            | '%'
            | '&'
            | '\''
            | '('
            | ')'
            | '*'
            | ','
            | '-'
            | '.'
            | '/'
            | ':'
            | ';'
            | '?'
            | '@'
            | '['
            | '\\'
            | ']'
            | '_'
            | '{'
            | '}'
            | '¡'
            | '§'
            | '«'
            | '¶'
            | '·'
            | '»'
            | '¿'
            | '\u{2010}'..='\u{2027}'
            | '\u{2030}'..='\u{205e}'
            | '\u{3001}'..='\u{3003}'
            | '\u{3008}'..='\u{3011}'
            | '\u{3014}'..='\u{301f}'
            | '\u{ff01}'..='\u{ff0f}'
            | '\u{ff1a}'..='\u{ff1b}'
            | '\u{ff1f}'..='\u{ff20}'
    )
}

/// How many words of a window must follow each other in the text so far
/// to show where the window begins.
const WINDOW_ANCHOR: usize = 3;

/// How many words a window may begin with that the text so far does not
/// have: the window may cut the first word in two.
const WINDOW_SKIPPED: usize = 2;

/// `shown` up to the end of the words that `window` begins with, and
/// `window` after them; `None` when they are not in `shown`, or only so far
/// back that the window would replace much more text than it has. The latest
/// place wins. The text so far keeps those words as it has them: at its
/// start, the window lacks what came before.
fn join_window(shown: &str, window: &str) -> Option<String> {
    let (old, new) = (words(shown), words(window));
    if old.len() < WINDOW_ANCHOR {
        return None;
    }
    for skipped in 0..=WINDOW_SKIPPED {
        let anchor = new.get(skipped..skipped + WINDOW_ANCHOR)?;
        let found = (0..=old.len() - WINDOW_ANCHOR).rev().find(|&at| {
            old[at..at + WINDOW_ANCHOR]
                .iter()
                .zip(anchor)
                .all(|(a, b)| words_match(&a.folded, &b.folded))
        });
        let Some(at) = found else {
            continue;
        };
        let (replaced, taking) = (old.len() - at, new.len() - skipped);
        if replaced > taking * 3 / 2 + 2 {
            return None;
        }
        let last = WINDOW_ANCHOR - 1;
        let (kept, taken) = (
            &shown[..old[at + last].end],
            &window[new[skipped + last].end..],
        );
        return Some(append(kept, taken));
    }
    None
}

/// `confirmed` with `tail` after it, without repeating a punctuation mark
/// at the seam.
fn append(confirmed: &str, tail: &str) -> String {
    let mut tail = tail.trim();
    if tail.is_empty() {
        return confirmed.to_owned();
    }
    let first = tail.chars().next();
    if let Some(first) = first
        && is_punctuation(first)
        && confirmed.trim().ends_with(first)
    {
        tail = tail[first.len_utf8()..].trim();
        if tail.is_empty() {
            return confirmed.to_owned();
        }
    }
    if tail.starts_with(is_punctuation) {
        format!("{confirmed}{tail}")
    } else {
        format!("{confirmed} {tail}")
    }
}

/// Whether a stream's final text looks like a short tail unrelated to the
/// much longer text shown before, as the macOS app's
/// `shouldPreferStablePreview`.
fn prefers_shown(final_text: &str, shown: &str) -> bool {
    if final_text.is_empty() || shown.is_empty() || final_text == shown {
        return false;
    }
    if shown.contains(final_text) || final_text.contains(shown) {
        return false;
    }
    let (final_length, shown_length) = (content_length(final_text), content_length(shown));
    if shown_length < 12 && words(shown).len() < 2 {
        return false;
    }
    final_length <= 8 && shown_length >= (final_length * 4).max(12)
}

/// Ported from `StreamingHandlerTests` in the macOS app.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_disjoint_windows() {
        assert_eq!(
            stabilize("First sentence.", "Second sentence."),
            "First sentence. Second sentence."
        );
    }

    #[test]
    fn merges_overlapping_windows() {
        assert_eq!(
            stabilize(
                "First sentence. Second sentence.",
                "Second sentence. Third sentence."
            ),
            "First sentence. Second sentence. Third sentence."
        );
    }

    #[test]
    fn merges_fuzzy_overlapping_windows() {
        assert_eq!(
            stabilize(
                "Jetzt funktioniert es perfekt.",
                "funktioniert perfekt. Faellt dir noch was ein, was wir vorm testen sollten?"
            ),
            "Jetzt funktioniert es perfekt. Faellt dir noch was ein, was wir vorm testen sollten?"
        );
    }

    #[test]
    fn replaces_a_restated_window() {
        assert_eq!(
            stabilize(
                "Ich rede jetzt und rede jetzt ein bisschen laenger.",
                "Ich rede jetzt. Ich drehe jetzt ein bisschen laenger."
            ),
            "Ich rede jetzt. Ich drehe jetzt ein bisschen laenger."
        );
    }

    #[test]
    fn merges_an_approximate_overlap() {
        assert_eq!(
            stabilize(
                "Ich rede jetzt. Ich drehe jetzt ein bisschen laenger.",
                "Dreh dir jetzt ein bisschen laenger. Dreh dir immer noch."
            ),
            "Ich rede jetzt. Ich drehe jetzt ein bisschen laenger. Dreh dir immer noch."
        );
    }

    #[test]
    fn drops_a_repeated_earlier_start_after_a_pause() {
        let confirmed = "Super. Koennen wir jetzt noch einmal... einbauen, also ein bisschen zumindest dieses Abstand vom Ding, wenn man lange... man lange Pause macht. Man muss ja nicht dann letztendlich.";
        let new = "dieses Abstand vom Ding, wenn man lange Pause macht. Das muss ja nicht ein letztlich haben muss., ist das. Aber wie das ist erstmal so. Ist das? Aber wir lassen es erstmal so.";
        assert_eq!(
            stabilize(confirmed, new),
            "Super. Koennen wir jetzt noch einmal... einbauen, also ein bisschen zumindest dieses Abstand vom Ding, wenn man lange... man lange Pause macht. Man muss ja nicht dann letztendlich. Das muss ja nicht ein letztlich haben muss., ist das. Aber wie das ist erstmal so. Ist das? Aber wir lassen es erstmal so."
        );
    }

    #[test]
    fn takes_a_correction_instead_of_appending() {
        assert_eq!(
            stabilize("Ich bin an Koin.", "Ich bin an Koeln."),
            "Ich bin an Koeln."
        );
    }

    #[test]
    fn takes_compacted_provisional_corrections() {
        let updates = [
            "Fourscore",
            "Four score",
            "Four score and se ven",
            "Four score and seven years a",
            "Four score and seven years ago our f",
            "Four score and seven years ago our fathers",
            "Four score and seven years ago our fathers brought forth",
        ];
        let stable = updates.iter().fold(String::new(), |confirmed, update| {
            stabilize(&confirmed, update)
        });
        assert_eq!(
            stable,
            "Four score and seven years ago our fathers brought forth"
        );
    }

    #[test]
    fn drops_a_repeated_start_with_a_growing_tail_in_another_script() {
        let mut stable = "Four score and seven years ago our fathers brought forth on this continent a new nation.".to_owned();
        stable = stabilize(&stable, "brought forth on this continent a new nation. У");
        assert_eq!(
            stable,
            "Four score and seven years ago our fathers brought forth on this continent a new nation. У"
        );
        stable = stabilize(
            &stable,
            "brought forth on this continent a new nation. У Лукоморья дуб зелёный",
        );
        assert_eq!(
            stable,
            "Four score and seven years ago our fathers brought forth on this continent a new nation. У Лукоморья дуб зелёный"
        );
    }

    #[test]
    fn keeps_the_shown_text_for_a_short_unrelated_final() {
        let mut tracker = Tracker::default();
        tracker.text("This is the meaningful multilingual preview", false);
        assert_eq!(
            tracker.instead_of("ครับ").as_deref(),
            Some("This is the meaningful multilingual preview")
        );
        let mut tracker = Tracker::default();
        tracker.text("English and Russian meaningful preview text", false);
        assert!(tracker.instead_of("好。").is_some());
        // A long final without spaces stays.
        let mut tracker = Tracker::default();
        tracker.text(
            "This is a much longer stable preview that should not replace the final",
            false,
        );
        assert_eq!(tracker.instead_of("这是一个完整的中文最终结果"), None);
        // A shown text that is not substantial does not replace the final.
        let mut tracker = Tracker::default();
        tracker.text("yeah", false);
        assert_eq!(tracker.instead_of("yes"), None);
    }

    fn speech(seconds: f64) -> Vec<f32> {
        vec![0.2; (seconds * f64::from(SAMPLE_RATE)) as usize]
    }

    fn quiet(seconds: f64) -> Vec<f32> {
        vec![0.001; (seconds * f64::from(SAMPLE_RATE)) as usize]
    }

    /// Sends `chunks` with the engine's `texts` after each one, as a stream
    /// that answers between frames.
    fn stream(chunks: &[Vec<f32>], texts: &[&str]) -> Tracker {
        let mut tracker = Tracker::default();
        for (index, chunk) in chunks.iter().enumerate() {
            tracker.sent(&Activity::of(chunk));
            if let Some(text) = texts.get(index).or(texts.last()) {
                tracker.text(text, true);
            }
        }
        tracker
    }

    #[test]
    fn finds_a_stream_that_stopped_returning_text_while_the_user_spoke() {
        let early = "Early words stay in the transcript";
        let tracker = stream(&[speech(1.0), speech(3.0), speech(3.0)], &[early]);
        assert!(tracker.stalled(early));
        // A final that adds the later words is fine.
        assert!(!tracker.stalled(&format!(
            "{early} and the later words arrive with the final result"
        )));
        // Chinese has no spaces: its characters count.
        let tracker = stream(&[speech(1.0), speech(3.0), speech(3.0)], &["你好"]);
        assert!(!tracker.stalled("你好世界今天天气很好"));
    }

    #[test]
    fn text_held_back_in_silence_does_not_count_as_progress() {
        let early = "Early words stay in the transcript";
        let made_up = format!("{early} and words nobody said");
        let chunks = [
            speech(1.0),
            speech(2.0),
            speech(2.0),
            speech(2.0),
            quiet(2.0),
        ];
        let tracker = stream(&chunks, &[early, early, early, early, &made_up]);
        assert_eq!(tracker.shown(), early);
        assert!(tracker.stalled(early));
    }

    #[test]
    fn corrections_do_not_count_as_progress() {
        let chunks = [
            speech(1.0),
            speech(2.0),
            speech(2.0),
            speech(2.0),
            speech(1.0),
        ];
        let tracker = stream(
            &chunks,
            &[
                "hello world",
                "hello world",
                "hello world",
                "hello world",
                "Hello, world.",
            ],
        );
        assert!(tracker.stalled("Hello, world."));
    }

    #[test]
    fn a_rolling_window_that_stopped_is_found_too() {
        let chunks = [speech(1.0), speech(1.0), speech(3.0), speech(3.0)];
        let tracker = stream(
            &chunks,
            &["alpha beta gamma delta", "epsilon zeta eta theta"],
        );
        assert!(tracker.stalled("alpha beta gamma delta epsilon zeta eta theta"));
    }

    #[test]
    fn silence_after_the_last_text_is_no_stall() {
        let early = "Early words stay in the transcript";
        let tracker = stream(&[speech(1.0), quiet(3.0), quiet(3.0)], &[early]);
        assert!(!tracker.stalled(early));
    }

    /// The texts of a window of the last seconds as it moves on, from the
    /// local preview of a dictation in the Plasma VM.
    #[test]
    fn a_window_that_moves_on_keeps_the_text_before_it() {
        let mut tracker = Tracker::default();
        let first = "Type Whisper now shows your words while you speak. The text grows in \
                     the indicator as the recording runs, so you can see that the dictation work.";
        assert_eq!(tracker.text(first, false).as_deref(), Some(first));
        let moved = "shows your words while you speak. The text grows in the indicator as the \
                     recording runs. So you can see that the dictation works. When you stop, \
                     the final result goes straight";
        assert_eq!(
            tracker.window_text(moved).as_deref(),
            Some(
                "Type Whisper now shows your words while you speak. The text grows in the \
                 indicator as the recording runs. So you can see that the dictation works. \
                 When you stop, the final result goes straight"
            )
        );
        // A first word cut in two is left out.
        let later = "dicator as the recording runs, so you can see that the dictation works. \
                     When you stop, the final result goes straight into the app you were \
                     typing in, pauses are fine.";
        assert_eq!(
            tracker.window_text(later).as_deref(),
            Some(
                "Type Whisper now shows your words while you speak. The text grows in the \
                 indicator as the recording runs, so you can see that the dictation works. \
                 When you stop, the final result goes straight into the app you were typing \
                 in, pauses are fine."
            )
        );
    }

    #[test]
    fn the_text_so_far_keeps_its_words_where_the_window_joins() {
        assert_eq!(
            join_window(
                "We met at noon, so we can talk later today.",
                "So we can talk later today about it."
            )
            .as_deref(),
            Some("We met at noon, so we can talk later today about it.")
        );
    }

    #[test]
    fn a_window_not_found_in_the_text_joins_it_as_before() {
        let mut tracker = Tracker::default();
        tracker.text("First sentence.", false);
        assert_eq!(
            tracker.window_text("Second sentence.").as_deref(),
            Some("First sentence. Second sentence.")
        );
    }

    #[test]
    fn a_window_replaces_no_more_than_it_brings() {
        // Its first words are far back, and the text after them is much
        // longer than the window.
        let shown = "one two three four five six seven eight nine ten eleven twelve";
        assert_eq!(join_window(shown, "one two three four"), None);
        assert_eq!(
            join_window(shown, "ten eleven twelve thirteen").as_deref(),
            Some("one two three four five six seven eight nine ten eleven twelve thirteen")
        );
    }

    #[test]
    fn previews_only_windows_with_recent_speech() {
        let mut window = speech(2.0);
        assert!(Activity::of(&window).worth_previewing());
        window.extend(quiet(1.5));
        assert!(!Activity::of(&window).worth_previewing());
        assert!(!Activity::of(&quiet(3.0)).worth_previewing());
    }
}
