//! The text of a live session from the pieces services send.

/// Finished pieces of text and the one in progress, as services send them
/// that revise the last words until they finish them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Pieces {
    finished: Vec<String>,
    interim: String,
}

impl Pieces {
    /// A finished piece, which replaces the one in progress.
    pub fn finish(&mut self, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            self.finished.push(text.to_owned());
        }
        self.interim.clear();
    }

    /// The text of the piece in progress so far.
    pub fn revise(&mut self, text: &str) {
        text.trim().clone_into(&mut self.interim);
    }

    /// The finished pieces and the one in progress.
    pub fn current(&self) -> String {
        joined(
            self.finished
                .iter()
                .map(String::as_str)
                .chain(std::iter::once(self.interim.as_str())),
        )
    }

    /// The finished pieces, or the text so far while none is.
    pub fn finished(&self) -> String {
        if self.finished.is_empty() {
            return self.current();
        }
        joined(self.finished.iter().map(String::as_str))
    }
}

/// Pieces of text joined with a space, except between Chinese or Japanese
/// characters, which are written without spaces, as the macOS plugins join
/// them.
pub fn joined<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut result = String::new();
    for part in parts.into_iter().map(str::trim).filter(|p| !p.is_empty()) {
        if let (Some(last), Some(first)) = (result.chars().last(), part.chars().next())
            && !(writes_without_spaces(last) && writes_without_spaces(first))
        {
            result.push(' ');
        }
        result.push_str(part);
    }
    result
}

fn writes_without_spaces(c: char) -> bool {
    matches!(
        u32::from(c),
        // CJK punctuation, Hiragana, Katakana and its extensions
        0x3000..=0x30FF | 0x31F0..=0x31FF
        // CJK ideographs, compatibility ideographs, full-width forms
        | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF
        | 0x20000..=0x3FFFF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_finished_pieces_and_the_one_in_progress() {
        let mut pieces = Pieces::default();
        pieces.revise("Hello");
        assert_eq!(pieces.current(), "Hello");
        assert_eq!(pieces.finished(), "Hello");
        pieces.finish(" Hello world. ");
        pieces.revise("How are");
        assert_eq!(pieces.current(), "Hello world. How are");
        assert_eq!(pieces.finished(), "Hello world.");
        pieces.finish("");
        assert_eq!(pieces.current(), "Hello world.");
    }

    #[test]
    fn joins_chinese_and_japanese_without_spaces() {
        assert_eq!(joined(["你好。", "谢谢。"]), "你好。谢谢。");
        assert_eq!(joined(["こんにちは", "OK"]), "こんにちは OK");
        assert_eq!(joined(["One.", " ", "Two."]), "One. Two.");
    }
}
