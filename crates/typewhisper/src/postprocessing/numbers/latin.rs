//! The numbers of a text in a Latin-script language, each with the sentence
//! around it.

use std::collections::HashSet;

use super::context::{self, Surroundings};
use super::{
    Kind, LatinParser, MAX_NUMBER_WORDS, ParsedWords, Token, TokenKind, Words, english,
    is_scale_after_digits, is_word_connector, parse_number, push_tokens,
};

/// One number in a run of numbers that stand side by side, such as "twenty
/// twenty six".
pub(super) struct RunNumber {
    pub words: ParsedWords,
    /// The first word and the word after the last.
    pub start: usize,
    pub end: usize,
    /// "un" in the middle of a run: an article unless the whole run is spoken
    /// digit by digit.
    is_article: bool,
}

impl RunNumber {
    fn is_single_word(&self) -> bool {
        self.end == self.start + 1
    }

    fn is_single_digit(&self) -> bool {
        self.is_single_word()
            && !self.words.is_ordinal()
            && self.words.magnitude().is_some_and(|value| value < 10)
    }

    fn is_one(&self) -> bool {
        self.is_single_digit() && self.words.magnitude() == Some(1)
    }
}

pub(super) struct LatinNumbers<'a> {
    tokens: &'a [Token],
    words: &'a Words<'a>,
    code: &'a str,
    parser: LatinParser,
    minimum_value: u64,
    preserved_standalone_words: &'a HashSet<String>,
    /// The word after the last number.
    last_number_end: Option<usize>,
}

impl<'a> LatinNumbers<'a> {
    pub fn new(
        tokens: &'a [Token],
        words: &'a Words<'a>,
        code: &'a str,
        parser: LatinParser,
        minimum_value: u64,
        preserved_standalone_words: &'a HashSet<String>,
    ) -> Self {
        Self {
            tokens,
            words,
            code,
            parser,
            minimum_value,
            preserved_standalone_words,
            last_number_end: None,
        }
    }

    /// Appends `word`, or the whole run of numbers that starts there, and
    /// returns the token after it.
    pub fn append(&mut self, word: usize, result: &mut String) -> usize {
        let run = self.run(word);
        let (Some(first), Some(last)) = (run.first(), run.last()) else {
            let index = self.words.tokens[word];
            result.push_str(&self.tokens[index].text);
            return index + 1;
        };

        let around = self.surroundings(first.start, last.end);
        let converts = |number: &RunNumber| number.words.should_normalize(self.minimum_value);
        let converts_all = if run.len() == 1 {
            converts(first) && !self.keeps_words(first, &around)
        } else {
            // Numbers side by side are written in one way, never as "two 30".
            run.iter().any(converts) && self.is_readable_run(&run, &around)
        };

        let end = self.words.tokens[last.end - 1] + 1;
        if converts_all {
            for number in &run {
                let start = self.words.tokens[number.start];
                if number.start > first.start {
                    result.push_str(&self.tokens[start - 1].text);
                }
                result.push_str(&number.words.value);
            }
        } else {
            // The whole expression is consumed, also where it keeps its words.
            push_tokens(&self.tokens[self.words.tokens[first.start]..end], result);
        }
        self.last_number_end = Some(last.end);
        end
    }

    /// The numbers side by side from `word` that are written in one way.
    fn run(&self, word: usize) -> Vec<RunNumber> {
        let mut run: Vec<RunNumber> = Vec::new();
        let mut current = word;
        while run.len() < MAX_NUMBER_WORDS
            && let Some(number) = self.number(current)
        {
            // A decimal stands on its own, "two one point five liter
            // bottles", and so does an expression that keeps its words.
            let stands_alone = matches!(number.words.kind, Kind::Decimal | Kind::Unchanged);
            if stands_alone && !run.is_empty() {
                break;
            }
            // An ordinal ends a run.
            let ends_run =
                stands_alone || number.words.is_ordinal() || !self.words.joins_next(number.end - 1);
            current = number.end;
            run.push(number);
            if ends_run {
                break;
            }
        }

        let is_spelled_digits = run.len() >= 3 && run.iter().all(RunNumber::is_single_digit);
        if !is_spelled_digits && let Some(article) = run.iter().position(|n| n.is_article) {
            run.truncate(article);
        }
        // "no one two days ago": the pronoun is not part of the run.
        if run.len() > 1
            && run[0].is_one()
            && context::is_pronoun_one(self.previous(run[0].start), self.code)
        {
            run.truncate(1);
        }
        run
    }

    /// The number that starts at `word`.
    pub fn number(&self, word: usize) -> Option<RunNumber> {
        let end = self.words.end(word);
        let parse = |end, parser| {
            parse_number(word, end, self.words, self.tokens, self.code, Some(parser))
                .map(|number| number.words)
        };
        let mut parsed = parse(end, self.parser);
        if let Some(number) = &parsed {
            let after = word + number.consumed_words;
            if number.is_ordinal() && number.consumed_words > 1 {
                // "twenty first-class seats": "first" belongs to the word
                // behind the hyphen.
                let ordinal = self.words.tokens[after - 1];
                if self.is_hyphen(ordinal + 1)
                    && self.words.joins_next(after - 1)
                    && !self.is_hyphen(ordinal - 1)
                {
                    parsed = parse(after - 1, self.parser);
                }
            } else if self.code == "en"
                && self.previous(word) == Some("between")
                && !self.ends_range(after, end)
            {
                // "between one hundred and one thousand": the "and" separates
                // two numbers.
                let parser = LatinParser {
                    parse: english::parse_before_and,
                    ..self.parser
                };
                parsed = parse(end, parser);
            }
        }

        let index = self.words.tokens[word];
        if let Some(words) = parsed {
            if words.consumed_words == 1
                && self
                    .preserved_standalone_words
                    .contains(&self.tokens[index].text.to_lowercase())
            {
                return None;
            }
            let parser = Some(self.parser);
            let words =
                if is_scale_after_digits(index, word, self.words, self.tokens, self.code, parser) {
                    ParsedWords::unchanged(words.consumed_words)
                } else {
                    words
                };
            return Some(RunNumber {
                start: word,
                end: word + words.consumed_words,
                words,
                is_article: false,
            });
        }

        let text = self.words.normalized[word].as_str();
        let is_article = context::is_article_one(text, self.code);
        (is_article || context::is_one(text, self.code)).then(|| RunNumber {
            words: ParsedWords::number("1".to_owned(), 1),
            start: word,
            end: word + 1,
            is_article,
        })
    }

    /// The value of a single word, such as 2 for "two" and for "2".
    fn value_of(&self, word: &str) -> Option<u64> {
        word.parse().ok().or_else(|| {
            (self.parser.parse)(&[word.to_owned()]).and_then(|parsed| parsed.magnitude())
        })
    }

    /// Whether the "and" of "between … and …" is still to come behind the
    /// number that ends at `after`, as in "between one hundred and fifty
    /// dollars and …".
    fn ends_range(&self, after: usize, end: usize) -> bool {
        (after..end.min(after + 4)).any(|word| {
            self.words.normalized[word] == "and"
                && (word == after
                    || self
                        .text_after(self.words.tokens[word])
                        .is_some_and(|next| self.value_of(next).is_some()))
        })
    }

    /// Whether numbers side by side still make sense as separate digits. Two
    /// of them are ambiguous: "nineteen eighty four" is a year, "two ten
    /// minute calls" are two calls. Longer runs are codes and phone numbers.
    fn is_readable_run(&self, run: &[RunNumber], around: &Surroundings) -> bool {
        if run.len() > 2 || run.iter().any(|n| n.words.kind == Kind::DigitSequence) {
            return true;
        }
        if run.iter().all(RunNumber::is_single_digit) {
            return !run.iter().any(RunNumber::is_one);
        }
        let (Some(first), Some(second)) = (run[0].words.magnitude(), run[1].words.magnitude())
        else {
            return false;
        };
        if run[1].words.is_ordinal() {
            return false;
        }
        // "zehn-zwanzig Euro" is a range. In English a hyphen also joins
        // years and times, as "nineteen-eighty".
        let is_range = self.is_hyphen(self.words.tokens[run[1].start] - 1)
            && first < second
            && (self.code != "en" || first >= 100);
        is_range || context::is_clock_time(first, second, around, self.code)
    }

    /// Whether a number on its own stays spelled out.
    fn keeps_words(&self, number: &RunNumber, around: &Surroundings) -> bool {
        let value_of = |word: &str| self.value_of(word);
        let normalized = &self.words.normalized;
        if number.words.is_ordinal() {
            return context::keeps_ordinal(
                &normalized[number.end - 1],
                number.is_single_word(),
                around,
            );
        }
        if number.is_one() {
            return !context::counts_one(around, self.code, &value_of);
        }
        let Some(value) = number.words.magnitude() else {
            return context::keeps_decimal(&number.words.value, around, self.code);
        };
        let word = number
            .is_single_word()
            .then(|| normalized[number.start].as_str());
        context::keeps_cardinal(value, word, around, self.code, &value_of)
    }

    fn is_hyphen(&self, token: usize) -> bool {
        self.tokens
            .get(token)
            .is_some_and(|token| matches!(token.text.as_str(), "-" | "\u{2011}"))
    }

    /// The word before `word` that only a space or hyphen separates from it.
    fn previous(&self, word: usize) -> Option<&'a str> {
        let previous = word.checked_sub(1)?;
        self.words
            .joins_next(previous)
            .then(|| self.words.normalized[previous].as_str())
    }

    /// The word, or the digits, at `token`.
    fn text(&self, token: usize) -> Option<&'a str> {
        match self.words.of_token.get(token)? {
            Some(word) => Some(self.words.normalized[*word].as_str()),
            None => (self.tokens[token].kind == TokenKind::Digit)
                .then(|| self.tokens[token].text.as_str()),
        }
    }

    fn is_connector(&self, token: usize) -> bool {
        self.tokens
            .get(token)
            .is_some_and(|token| is_word_connector(&token.text))
    }

    /// The text before `token` that only a space or hyphen separates from it.
    fn text_before(&self, token: usize) -> Option<&'a str> {
        let previous = token.checked_sub(2)?;
        self.is_connector(token - 1)
            .then(|| self.text(previous))
            .flatten()
    }

    /// The text after `token` that only a space or hyphen separates from it.
    fn text_after(&self, token: usize) -> Option<&'a str> {
        self.is_connector(token + 1)
            .then(|| self.text(token + 2))
            .flatten()
    }

    /// The word at `token` when the token at `comma` between it and the
    /// number is one.
    fn across_comma(&self, comma: Option<usize>, token: Option<usize>) -> Option<&'a str> {
        let separator = self.tokens.get(comma?)?;
        let text = self.text(token?)?;
        (separator.text.trim() == ",").then_some(text)
    }

    /// The words around the ones from `start` to `end`.
    fn surroundings(&self, start: usize, end: usize) -> Surroundings<'a> {
        let first = self.words.tokens[start];
        let last = self.words.tokens[end - 1];
        let previous = self.text_before(first);
        let next = self.text_after(last);
        let mut letters = self.tokens[first].text.chars();
        Surroundings {
            before_previous: previous.and_then(|_| self.text_before(first - 2)),
            previous,
            next,
            after_next: next.and_then(|_| self.text_after(last + 2)),
            previous_across_comma: self.across_comma(first.checked_sub(1), first.checked_sub(2)),
            next_across_comma: self.across_comma(Some(last + 1), Some(last + 2)),
            is_capitalized_inside_sentence: end == start + 1
                && previous.is_some()
                && letters.next().is_some_and(char::is_uppercase)
                && !letters.any(char::is_uppercase),
            follows_number: start > 0 && self.last_number_end == Some(start - 1),
        }
    }
}
