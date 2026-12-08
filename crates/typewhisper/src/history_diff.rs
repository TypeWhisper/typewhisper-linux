//! The word diff that History's Changes view shows between an entry's
//! original and its final text, as the macOS app's
//! `TextDiffService.wordDiff` computes it: the longest common subsequence of
//! the words, which whitespace separates, compared exactly.

/// A word of the diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Unchanged(String),
    Removed(String),
    Added(String),
}

/// The most table cells the diff compares, as on macOS; longer texts are
/// not compared word by word.
pub const MAX_CELLS: usize = 4_000_000;

/// Texts up to this many bytes together are compared at once, longer ones
/// off the main thread, as on macOS.
pub const INLINE_BYTES: usize = 4_000;

/// The words of `original` and `processed`, each marked as unchanged,
/// removed or added. None when the table would have more than `max_cells`
/// cells.
pub fn word_diff(original: &str, processed: &str, max_cells: usize) -> Option<Vec<Segment>> {
    let orig: Vec<&str> = original.split_whitespace().collect();
    let proc: Vec<&str> = processed.split_whitespace().collect();
    if orig.is_empty() && proc.is_empty() {
        return Some(Vec::new());
    }
    if orig.is_empty() {
        return Some(proc.iter().map(|w| Segment::Added((*w).into())).collect());
    }
    if proc.is_empty() {
        return Some(orig.iter().map(|w| Segment::Removed((*w).into())).collect());
    }
    // Backtracking always takes an equal end first, so leaving it out of
    // the table keeps the order of the macOS app, repeated words included.
    let (mut m, mut n) = (orig.len(), proc.len());
    while m > 0 && n > 0 && orig[m - 1] == proc[n - 1] {
        m -= 1;
        n -= 1;
    }
    let cells = m.checked_mul(n)?;
    if cells > max_cells {
        return None;
    }
    // One row of lengths and a byte per cell for the way back: 0 is a
    // common word, 1 an added one (it wins ties), 2 a removed one.
    let mut row = vec![0usize; n + 1];
    let mut directions = vec![0u8; cells];
    for i in 1..=m {
        let mut diagonal = 0;
        let offset = (i - 1) * n;
        for j in 1..=n {
            let above = row[j];
            if orig[i - 1] == proc[j - 1] {
                row[j] = diagonal + 1;
            } else if row[j - 1] >= above {
                row[j] = row[j - 1];
                directions[offset + j - 1] = 1;
            } else {
                directions[offset + j - 1] = 2;
            }
            diagonal = above;
        }
    }
    let mut segments = Vec::with_capacity(orig.len() + proc.len());
    for word in orig[m..].iter().rev() {
        segments.push(Segment::Unchanged((*word).into()));
    }
    let (mut i, mut j) = (m, n);
    while i > 0 || j > 0 {
        let direction = (i > 0 && j > 0).then(|| directions[(i - 1) * n + j - 1]);
        if direction == Some(0) {
            segments.push(Segment::Unchanged(orig[i - 1].into()));
            i -= 1;
            j -= 1;
        } else if j > 0 && (i == 0 || direction == Some(1)) {
            segments.push(Segment::Added(proc[j - 1].into()));
            j -= 1;
        } else {
            segments.push(Segment::Removed(orig[i - 1].into()));
            i -= 1;
        }
    }
    segments.reverse();
    Some(segments)
}

/// What a screen reader reads for the diff, as on macOS: each removed and
/// added word named as such, the words joined by spaces.
pub fn spoken(
    segments: &[Segment],
    removed: impl Fn(&str) -> String,
    added: impl Fn(&str) -> String,
) -> String {
    segments
        .iter()
        .map(|segment| match segment {
            Segment::Unchanged(word) => word.clone(),
            Segment::Removed(word) => removed(word),
            Segment::Added(word) => added(word),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use Segment::*;

    fn diff(original: &str, processed: &str) -> Vec<Segment> {
        word_diff(original, processed, usize::MAX).unwrap()
    }

    fn words(segments: &[(&str, char)]) -> Vec<Segment> {
        segments
            .iter()
            .map(|(word, kind)| match kind {
                '-' => Removed((*word).into()),
                '+' => Added((*word).into()),
                _ => Unchanged((*word).into()),
            })
            .collect()
    }

    #[test]
    fn repeated_words_break_ties_as_on_macos() {
        assert_eq!(
            diff("a b", "b a"),
            words(&[("a", '-'), ("b", '='), ("a", '+')])
        );
        assert_eq!(diff("a a", "a"), words(&[("a", '-'), ("a", '=')]));
        assert_eq!(diff("a", "a a"), words(&[("a", '+'), ("a", '=')]));
    }

    #[test]
    fn handles_empty_texts_unicode_and_an_equal_end() {
        assert_eq!(diff("", ""), Vec::new());
        assert_eq!(diff("", "🌍 世界"), words(&[("🌍", '+'), ("世界", '+')]));
        assert_eq!(diff("🌍", ""), words(&[("🌍", '-')]));
        assert_eq!(
            diff("old\t🌍\n世界", "new 🌍 世界"),
            words(&[("old", '-'), ("new", '+'), ("🌍", '='), ("世界", '=')])
        );
        // An equal text needs no table, however long.
        let text = vec!["word"; 10_000].join(" ");
        assert_eq!(word_diff(&text, &text, 0).unwrap().len(), 10_000);
    }

    #[test]
    fn a_bounded_diff_matches_and_refuses_large_tables() {
        let (original, processed) = ("the quick brown fox", "the slow brown fox jumps");
        assert_eq!(
            word_diff(original, processed, 20),
            Some(diff(original, processed))
        );
        assert_eq!(
            diff(original, processed),
            words(&[
                ("the", '='),
                ("quick", '-'),
                ("slow", '+'),
                ("brown", '='),
                ("fox", '='),
                ("jumps", '+'),
            ])
        );
        assert_eq!(word_diff(original, processed, 19), None);
    }

    #[test]
    fn speaks_the_changes() {
        let segments = diff("hello world", "hello there world");
        assert_eq!(
            spoken(
                &segments,
                |w| format!("(Removed: {w})"),
                |w| format!("(Added: {w})")
            ),
            "hello (Added: there) world"
        );
    }
}
