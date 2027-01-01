//! The numbers of a text in a Latin-script language, each with the sentence
//! around it.

use std::collections::HashSet;

use super::context::{self, Surroundings};
use super::{
    Kind, LatinParser, MAX_NUMBER_WORDS, ParsedWords, Token, TokenKind, Words, english,
    is_word_connector, parse_number, push_tokens,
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

/// Words that are written as a clock time or year, or that stay as a whole.
struct Spoken {
    text: String,
    /// The word after the last.
    end: usize,
    is_clock_time: bool,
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
    /// The word after the last clock time.
    last_clock_time_end: Option<usize>,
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
            last_clock_time_end: None,
        }
    }

    /// Appends `word`, or the whole run of numbers that starts there, and
    /// returns the token after it.
    pub fn append(&mut self, word: usize, result: &mut String) -> usize {
        let spoken = match self.code {
            "de" => self.german_clock_time(word),
            "en" => self.spoken_zero_pair(word),
            _ => None,
        };
        if let Some(spoken) = spoken {
            return self.append_spoken(&spoken, result);
        }

        let run = self.run(word);
        let (Some(first), Some(last)) = (run.first(), run.last()) else {
            let index = self.words.tokens[word];
            result.push_str(&self.tokens[index].text);
            return index + 1;
        };

        let around = self.surroundings(first.start, last.end);
        if self.is_beside_digits(&run, &around) {
            let end = self.words.tokens[last.end - 1] + 1;
            push_tokens(&self.tokens[self.words.tokens[first.start]..end], result);
            self.last_number_end = Some(last.end);
            return end;
        }
        if let Some(spoken) = self.clock_time_or_year(&run, &around) {
            return self.append_spoken(&spoken, result);
        }

        let converts = |number: &RunNumber| number.words.should_normalize(self.minimum_value);
        let converts_all = if run.len() == 1 {
            converts(first) && !self.keeps_words(first, &around)
        } else {
            // Numbers side by side are written in one way, never as "two 30".
            run.iter().any(converts) && self.is_readable_run(&run)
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

    fn append_spoken(&mut self, spoken: &Spoken, result: &mut String) -> usize {
        result.push_str(&spoken.text);
        self.last_number_end = Some(spoken.end);
        if spoken.is_clock_time {
            self.last_clock_time_end = Some(spoken.end);
        }
        self.words.tokens[spoken.end - 1] + 1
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
        // "no one two days ago": the pronoun is not part of the run, unlike
        // in "the one thirty pm train".
        if run.len() > 1
            && run[0].is_one()
            && context::is_pronoun_one(self.previous(run[0].start), self.code)
            && !context::is_before_half_of_day(
                &self.surroundings(run[0].start, run[run.len() - 1].end),
            )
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
            } else if self.code == "en" && self.previous(word) == Some("between") {
                // "between one hundred and one thousand": the "and" separates
                // two numbers.
                let parser = LatinParser {
                    parse: english::parse_before_and,
                    ..self.parser
                };
                let first = parse(end, parser);
                if let Some(first) = first
                    && first.consumed_words < number.consumed_words
                    && !self.ends_range(word, number, &first)
                {
                    parsed = Some(first);
                }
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

    /// Whether the "and" of "between … and …" is still to come behind
    /// `number`, as in "between one hundred and fifty dollars per night and two
    /// hundred dollars". `first` is the part of `number` before its own "and".
    fn ends_range(&self, word: usize, number: &ParsedWords, first: &ParsedWords) -> bool {
        let after = word + number.consumed_words;
        if self.words.joins_next(after - 1) && self.words.normalized[after] == "and" {
            return true;
        }
        let (Some(first_value), Some(value)) = (first.magnitude(), number.magnitude()) else {
            return false;
        };
        // "fifty" cannot end a range that starts with "one hundred", so any
        // number behind a later "and" does. "One thousand" can, and "between
        // one hundred and one thousand people came and two left" has no other.
        let can_end_range = self
            .number_behind(word + first.consumed_words)
            .is_some_and(|(second, _)| second > first_value);
        // A smaller number ends the range if it counts the same: "between one
        // hundred and fifty thousand dollars a year and twenty thousand
        // dollars". "One thousand people applied and twenty people were
        // accepted" goes on with a new clause.
        let noun = self
            .words
            .joins_next(after - 1)
            .then(|| self.words.normalized[after].as_str());
        let continues_noun = |and: usize| {
            and == after + 1
                || matches!(
                    self.words.normalized[after + 1].as_str(),
                    "a" | "an" | "per" | "each" | "every"
                )
        };
        (after..self.words.run_ends[word]).any(|index| {
            self.words.normalized[index] == "and"
                && self.number_behind(index).is_some_and(|(last, last_noun)| {
                    !can_end_range
                        || last > value
                        || (noun.is_some() && last_noun == noun && continues_noun(index))
                })
        })
    }

    /// The value of the number, in words or digits, right behind `word`, and
    /// what it counts.
    fn number_behind(&self, word: usize) -> Option<(u64, Option<&'a str>)> {
        if !self.words.joins_next(word) {
            let token = self.words.tokens[word];
            let value = self.text_after(token)?.parse().ok()?;
            return Some((value, self.text_after(token + 2)));
        }
        let start = word + 1;
        let end = self.words.end(start);
        let parser = Some(self.parser);
        let number = parse_number(start, end, self.words, self.tokens, self.code, parser)?;
        Some((
            number.words.magnitude()?,
            self.text_after(number.end_index - 1),
        ))
    }

    /// Whether numbers side by side still make sense as separate digits. Two
    /// of them are ambiguous: "nineteen eighty four" may be a year, "two ten
    /// minute calls" are two calls. Longer runs are codes and phone numbers.
    fn is_readable_run(&self, run: &[RunNumber]) -> bool {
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
        self.is_hyphen(self.words.tokens[run[1].start] - 1)
            && first < second
            && (self.code != "en" || first >= 100)
    }

    /// Whether the run belongs to digits beside it, as in "17 tausend", "3
    /// hundred fifty" and "two 10 minute calls". Then it stays spelled out,
    /// because "17 1000" is two numbers.
    fn is_beside_digits(&self, run: &[RunNumber], around: &Surroundings) -> bool {
        let (Some(first), Some(last)) = (run.first(), run.last()) else {
            return false;
        };
        let start = self.words.tokens[first.start];
        let end = self.words.tokens[last.end - 1] + 1;
        let is_digit = |token: usize| {
            self.tokens
                .get(token)
                .is_some_and(|token| token.kind == TokenKind::Digit)
        };
        let first_word = self.words.normalized[first.start].as_str();
        let is_scale = context::is_scale(first_word, self.value_of(first_word));

        // "555 one two three four" is a phone number.
        let is_code = run.len() > 2 || run.iter().any(|n| n.words.kind == Kind::DigitSequence);
        if is_scale && start > 0 {
            // "17Tausend", "die 17. Million" and "17.Million"
            let follows_period = self.tokens[start - 1]
                .text
                .strip_prefix('.')
                .is_some_and(|rest| rest.is_empty() || is_word_connector(rest));
            if is_digit(start - 1) || (follows_period && start > 1 && is_digit(start - 2)) {
                return true;
            }
        } else if is_code {
            return false;
        }

        // "10-zwanzig Euro" is a range, "17-tausend" is not.
        let is_gap = |token: usize| {
            self.is_connector(token)
                && (is_scale || !self.tokens[token].text.contains(['-', '\u{2011}']))
        };
        let mut current = start;
        while current > 1 && is_gap(current - 1) {
            if is_digit(current - 2) {
                return true;
            }
            if !self
                .text(current - 2)
                .is_some_and(context::continues_digits)
            {
                break;
            }
            current -= 2;
        }
        // "December twenty 2026" and "the fifth 10 minute call"
        !is_code
            && !around.follows_month
            && !last.words.is_ordinal()
            && is_gap(end)
            && is_digit(end + 1)
    }

    /// "at one thirty" as 1:30 and "in nineteen eighty four" as 1984, where
    /// the sentence makes that clear.
    fn clock_time_or_year(&self, run: &[RunNumber], around: &Surroundings) -> Option<Spoken> {
        let [first, second] = run else { return None };
        let is_negative = |number: &RunNumber| number.words.value.starts_with('-');
        if self.code != "en" || second.words.is_ordinal() || run.iter().any(is_negative) {
            return None;
        }
        let end = second.end;
        let (first, second) = (first.words.magnitude()?, second.words.magnitude()?);
        let value_of = |word: &str| self.value_of(word);
        if context::is_year(first, second, false, around, &value_of) {
            return Some(Spoken {
                text: format!("{first}{second}"),
                end,
                is_clock_time: false,
            });
        }
        let is_clock_time = second >= self.minimum_value
            && context::is_hour_and_minute(first, second, false, around, &value_of)
            && self.is_clock_time(end, around);
        is_clock_time.then(|| Spoken {
            text: format!("{first}:{second}"),
            end,
            is_clock_time,
        })
    }

    /// Whether the sentence around an hour and minutes that end at `end` makes
    /// them a clock time.
    fn is_clock_time(&self, end: usize, around: &Surroundings) -> bool {
        // "from one thirty to three", but not "from one thirty to three
        // hundred"
        context::is_clock_time(around)
            || (context::starts_clock_range(around)
                && self.words.joins_next(end)
                && self.ends_clock_range(end + 1))
    }

    /// Whether an hour, or an hour and minutes, starts at `word` and nothing
    /// is counted with it.
    fn ends_clock_range(&self, word: usize) -> bool {
        let is_in = |number: &RunNumber, from: u64, to: u64| {
            !number.words.is_ordinal()
                && number
                    .words
                    .magnitude()
                    .is_some_and(|value| (from..=to).contains(&value))
        };
        let Some(hour) = self.number(word).filter(|hour| is_in(hour, 1, 12)) else {
            return false;
        };
        let mut end = hour.end;
        if let Some((_, digit_end)) = self.digit_after_spoken_zero(end) {
            end = digit_end;
        } else if self.words.joins_next(end - 1)
            && let Some(minute) = self.number(end)
        {
            if !is_in(&minute, 10, 59) {
                return false;
            }
            end = minute.end;
        }
        context::stands_alone(&self.surroundings(word, end))
    }

    /// "at eleven oh five" as 11:05 and "in nineteen oh five" as 1905.
    /// Elsewhere, as in "room eleven oh five", all words stay, because "11 oh
    /// 5" is never right.
    fn spoken_zero_pair(&self, word: usize) -> Option<Spoken> {
        let (digit, end) = self.digit_after_spoken_zero(word + 1)?;
        let number = self.number(word)?;
        if number.end != word + 1 || number.words.is_ordinal() {
            return None;
        }
        let first = number.words.magnitude()?;
        let around = self.surroundings(word, end);
        let value_of = |word: &str| self.value_of(word);
        if context::is_year(first, digit, true, &around, &value_of) {
            return Some(Spoken {
                text: format!("{first}0{digit}"),
                end,
                is_clock_time: false,
            });
        }
        // The smallest such time is 1:01, so only "100 and above" keeps it in
        // words.
        if self.minimum_value < 60
            && context::is_hour_and_minute(first, digit, true, &around, &value_of)
            && self.is_clock_time(end, &around)
        {
            return Some(Spoken {
                text: format!("{first}:0{digit}"),
                end,
                is_clock_time: true,
            });
        }
        // "twelve oh five six" is a code.
        if around.next.and_then(value_of).is_some() {
            return None;
        }
        let mut text = String::new();
        push_tokens(
            &self.tokens[self.words.tokens[word]..=self.words.tokens[end - 1]],
            &mut text,
        );
        Some(Spoken {
            text,
            end,
            is_clock_time: false,
        })
    }

    /// The digit of "oh five" when "oh" is the `word` right behind another
    /// one, and the word after it.
    fn digit_after_spoken_zero(&self, word: usize) -> Option<(u64, usize)> {
        let is_spoken_zero = self
            .words
            .normalized
            .get(word)
            .is_some_and(|text| context::is_spoken_zero(text))
            && self.words.joins_next(word - 1)
            && self.words.joins_next(word);
        if !is_spoken_zero {
            return None;
        }
        self.value_of(&self.words.normalized[word + 1])
            .filter(|digit| (1..=9).contains(digit))
            .map(|digit| (digit, word + 2))
    }

    /// "acht Uhr dreißig" as "8:30 Uhr".
    fn german_clock_time(&self, word: usize) -> Option<Spoken> {
        let normalized = &self.words.normalized;
        if normalized.get(word + 1)? != "uhr"
            || !self.words.joins_next(word)
            || !self.words.joins_next(word + 1)
        {
            return None;
        }
        let hour = match normalized[word].as_str() {
            "ein" => 1,
            hour => self.value_of(hour).filter(|&hour| hour < 24)?,
        };
        let mut minute = self.value_of(&normalized[word + 2]);
        let mut end = word + 3;
        // "acht Uhr fünf und zwanzig"
        if self.words.end(word) >= end + 2
            && normalized[end] == "und"
            && let Some(number) = (self.parser.parse)(&normalized[word + 2..end + 2])
            && number.consumed_words == 3
        {
            minute = number.magnitude();
            end += 2;
        }
        let minute = minute.filter(|minute| (1..=59).contains(minute))?;
        if hour.max(minute) < self.minimum_value {
            return None;
        }
        // "acht Uhr dreißig Leute", "acht Uhr zwanzig hungrige Gäste"
        let last = self.words.tokens[end - 1];
        if let Some(next) = self.text_after(last) {
            let next_token = &self.tokens[last + 2];
            if next_token.kind == TokenKind::Digit
                || !context::follows_german_clock_time(next, &next_token.text)
            {
                return None;
            }
        }
        let clock = &self.tokens[self.words.tokens[word + 1]].text;
        Some(Spoken {
            text: format!("{hour}:{minute:02} {clock}"),
            end,
            // Only English goes on from one clock time to the next.
            is_clock_time: false,
        })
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

    /// Whether a month stands in front of the number at `token`, as in "June
    /// nineteen eighty four" and "June twenty-first, nineteen eighty four".
    fn follows_month(&self, token: usize) -> bool {
        let Some(gap) = token.checked_sub(1) else {
            return false;
        };
        let is_comma = self.tokens[gap].text.trim() == ",";
        if !is_comma && !self.is_connector(gap) {
            return false;
        }
        let mut current = token.checked_sub(2);
        for _ in 0..3 {
            let Some((index, word)) = current.and_then(|index| Some((index, self.text(index)?)))
            else {
                return false;
            };
            if context::is_month(word, &self.tokens[index].text) {
                return !is_comma || index + 2 != token;
            }
            if !context::is_day_of_month(word) || index < 2 || !self.is_connector(index - 1) {
                return false;
            }
            current = Some(index - 2);
        }
        false
    }

    /// "from nine to five thirty", but not "prices from two to two fifty"
    fn ends_range_from_hour(&self, token: usize, around: &Surroundings) -> bool {
        let text = |distance| {
            token
                .checked_sub(distance)
                .and_then(|token| self.text(token))
        };
        matches!(around.previous, Some("to" | "until" | "till"))
            && text(6) == Some("from")
            && around
                .before_previous
                .and_then(|hour| self.value_of(hour))
                .is_some_and(|hour| (1..=12).contains(&hour))
            && !context::precedes_amount(text(8))
    }

    /// The words around the ones from `start` to `end`.
    fn surroundings(&self, start: usize, end: usize) -> Surroundings<'a> {
        let first = self.words.tokens[start];
        let last = self.words.tokens[end - 1];
        let previous = self.text_before(first);
        // "p.m."
        let is_abbreviated = self.tokens.get(last + 3).is_some_and(|t| t.text == ".")
            && self.text(last + 4) == Some("m");
        let next = match self.text_after(last) {
            Some("a") if is_abbreviated => Some("am"),
            Some("p") if is_abbreviated => Some("pm"),
            next => next,
        };
        let mut letters = self.tokens[first].text.chars();
        let mut around = Surroundings {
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
            follows_clock_time: start > 0 && self.last_clock_time_end == Some(start - 1),
            ..Default::default()
        };
        if self.code == "en" {
            around.follows_month = self.follows_month(first);
            around.ends_range_from_hour = self.ends_range_from_hour(first, &around);
        }
        around
    }
}
