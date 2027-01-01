//! `NumberWordContext` of the macOS app: decides from the sentence whether a
//! number word counts something or is an ordinary word.
//!
//! A spelled-out number is always correct, a digit in place of "no one" is
//! not. So where the sentence leaves room for doubt, the word stays. All apps
//! test these rules with the same list of cases (`number-words.json`).

use super::dutch;

/// The words around a number expression as the parser of the language expects
/// them. A word is `None` when punctuation or the end of the text comes
/// first.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Surroundings<'a> {
    pub before_previous: Option<&'a str>,
    pub previous: Option<&'a str>,
    pub next: Option<&'a str>,
    pub after_next: Option<&'a str>,
    /// The words directly behind a comma, as in "eins, zwei, drei".
    pub previous_across_comma: Option<&'a str>,
    pub next_across_comma: Option<&'a str>,
    /// Written with one capital letter although the sentence did not start
    /// with it, as in "die Elf".
    pub is_capitalized_inside_sentence: bool,
    /// Whether `before_previous` ends a number, as in "one hundred and two
    /// hundred" but not in "a hundred and twenty".
    pub follows_number: bool,
    /// Whether `before_previous` ends a clock time, as in "at one thirty or
    /// two fifteen".
    pub follows_clock_time: bool,
    /// Whether "from" and an hour stand in front, as in "from nine to five
    /// thirty".
    pub ends_range_from_hour: bool,
    /// Whether a month stands in front, as in "June nineteen eighty four".
    pub follows_month: bool,
}

/// The value of a single word, such as 2 for "two".
pub(super) type ValueOf<'a> = &'a dyn Fn(&str) -> Option<u64>;

fn is_any(word: Option<&str>, words: &[&str]) -> bool {
    word.is_some_and(|word| words.contains(&word))
}

/// Words for 1 that are pronouns or idioms as often as numbers.
pub(super) fn is_one(word: &str, code: &str) -> bool {
    match code {
        "en" => word == "one",
        "de" => word == "eins",
        "es" => word == "uno",
        "nl" => word == dutch::NUMERAL_ONE,
        "pl" => word == "jeden",
        _ => false,
    }
}

/// Articles that only read as 1 in the middle of a run of digits, such as a
/// phone number.
pub(super) fn is_article_one(word: &str, code: &str) -> bool {
    matches!((code, word), ("fr", "un") | ("nl", "een"))
}

/// "no one", "this one", "the last one": the word stands for a person or
/// thing.
pub(super) fn is_pronoun_one(previous: Option<&str>, code: &str) -> bool {
    code == "en" && is_any(previous, WORDS_BEFORE_PRONOUN_ONE)
}

const WORDS_BEFORE_PRONOUN_ONE: &[&str] = &[
    "no",
    "any",
    "every",
    "each",
    "some",
    "which",
    "whichever",
    "what",
    "another",
    "other",
    "this",
    "that",
    "these",
    "those",
    "the",
    "a",
    "an",
    "my",
    "your",
    "his",
    "her",
    "its",
    "our",
    "their",
    "last",
    "next",
    "only",
    "first",
    "second",
    "third",
    "same",
    "right",
    "wrong",
    "new",
    "old",
    "big",
    "small",
    "good",
    "bad",
    "best",
    "better",
    "loved",
    "not",
    "or",
];

/// Whether a lone "one" or "eins" is clearly a number.
pub(super) fn counts_one(around: &Surroundings, code: &str, value_of: ValueOf) -> bool {
    if !matches!(code, "en" | "de") || is_pronoun_one(around.previous, code) {
        return false;
    }
    let is_other_number = |word: Option<&str>| word.and_then(value_of).is_some_and(|v| v != 1);

    // "one, two, three" and "three, two, one"
    if around.next_across_comma.and_then(value_of) == Some(2)
        || matches!(around.previous_across_comma.and_then(value_of), Some(0 | 2))
    {
        return true;
    }

    if code == "de" {
        // "eins bis zehn", "zwei zu eins", but not "eins zu eins" and "eins
        // oder zwei".
        let links = &["bis", "zu", "und", "plus", "minus", "mal"];
        return is_any(around.previous, GERMAN_LABELS)
            || (is_any(around.next, links) && is_other_number(around.after_next))
            || (is_any(around.previous, links) && is_other_number(around.before_previous));
    }

    if is_any(around.next, ENGLISH_UNITS) {
        return true;
    }
    // "one am", but not "I for one am" or "which one am I"
    if around.next == Some("am") {
        return around.previous != Some("for") && around.after_next != Some("i");
    }
    if is_any(around.previous, ENGLISH_LABELS) {
        // "the version one would expect"
        return !is_any(around.next, VERBS_AFTER_PRONOUN_ONE);
    }
    let operators = &["plus", "minus", "times"];
    if (is_any(around.next, operators) && is_other_number(around.after_next))
        || (is_any(around.previous, operators) && is_other_number(around.before_previous))
    {
        return true;
    }
    // "ten to one"
    if around.previous == Some("to")
        && around.next.is_none()
        && is_other_number(around.before_previous)
    {
        return true;
    }
    if !is_other_number(around.after_next) {
        return false;
    }
    if around.previous == Some("between") {
        return around.next == Some("and");
    }
    is_any(around.next, &["to", "through"])
        && (around.previous.is_none() || is_any(around.previous, WORDS_BEFORE_RANGE))
}

const ENGLISH_LABELS: &[&str] = &[
    "chapter",
    "page",
    "number",
    "step",
    "part",
    "section",
    "volume",
    "phase",
    "episode",
    "season",
    "level",
    "version",
    "question",
    "option",
    "item",
    "figure",
    "table",
    "slide",
    "lesson",
    "round",
    "line",
    "room",
    "gate",
    "grade",
    "stage",
    "unit",
    "exercise",
    "paragraph",
    "article",
    "appendix",
    "act",
    "scene",
    "channel",
    "track",
    "type",
];

const VERBS_AFTER_PRONOUN_ONE: &[&str] = &[
    "can", "cannot", "could", "should", "would", "will", "may", "might", "must", "needs", "wants",
    "gets", "expects", "uses", "sees",
];

const ENGLISH_UNITS: &[&str] = &[
    "percent",
    "dollar",
    "euro",
    "cent",
    "billion",
    "trillion",
    "degree",
    "kilometer",
    "kilometre",
    "meter",
    "metre",
    "centimeter",
    "centimetre",
    "millimeter",
    "millimetre",
    "kilogram",
    "gram",
    "liter",
    "litre",
    "megabyte",
    "gigabyte",
    "terabyte",
    // "one o'clock", "one pm"
    "o",
    "pm",
];

const WORDS_BEFORE_RANGE: &[&str] = &[
    "from", "of", "about", "around", "in", "within", "takes", "take",
];

const GERMAN_LABELS: &[&str] = &[
    "kapitel",
    "seite",
    "nummer",
    "schritt",
    "teil",
    "version",
    "abschnitt",
    "punkt",
    "stufe",
    "phase",
    "folge",
    "staffel",
    "band",
    "option",
    "frage",
    "tabelle",
    "abbildung",
    "folie",
    "lektion",
    "runde",
    "zeile",
    "raum",
    "zimmer",
    "gleis",
    "level",
    "typ",
    "klasse",
    "aufgabe",
    "ubung",
    "paragraph",
    "artikel",
    "anhang",
    "akt",
    "szene",
    "kanal",
    "formel",
    "platz",
    "liga",
    "tor",
    "ziffer",
];

/// "at one point five people left", where "one point" is no decimal. "at one
/// point five percent" is one.
pub(super) fn keeps_decimal(value: &str, around: &Surroundings, code: &str) -> bool {
    code == "en"
        && value.starts_with("1.")
        && around.previous == Some("at")
        && around.next.is_some()
        && !is_any(around.next, ENGLISH_UNITS)
        && !is_any(around.next, &["million", "times", "x"])
}

/// Whether a word counts hundreds, thousands or more, as "tausend" in "17
/// tausend".
pub(super) fn is_scale(word: &str, value: Option<u64>) -> bool {
    let is_power_of_ten =
        |value: u64| value >= 100 && value.checked_ilog10().map(|n| 10u64.pow(n)) == Some(value);
    SCALES.contains(&word) || value.is_some_and(is_power_of_ten)
}

/// Whether a number behind this word belongs to the digits in front of it, as
/// in "3 hundred fifty" and "3 virgule cinq".
pub(super) fn continues_digits(word: &str) -> bool {
    SCALES.contains(&word)
        || matches!(
            word,
            "point" | "komma" | "virgule" | "coma" | "punto" | "przecinek"
        )
}

const SCALES: &[&str] = &[
    "hundred",
    "thousand",
    "million",
    "billion",
    "trillion",
    "hundert",
    "tausend",
    "millionen",
    "milliarde",
    "milliarden",
    "billionen",
    "cent",
    "cents",
    "mille",
    "millions",
    "milliard",
    "milliards",
    "billions",
    "cien",
    "ciento",
    "cientos",
    "mil",
    "millon",
    "millones",
    "billon",
    "billones",
    "honderd",
    "duizend",
    "miljoen",
    "miljard",
    "biljoen",
    "sto",
    "tysiąc",
    "tysiące",
    "tysięcy",
    "milion",
    "miliony",
    "milionów",
    "miliard",
    "miliardy",
    "miliardów",
];

/// The "oh" in "eleven oh five" and "nineteen oh five".
pub(super) fn is_spoken_zero(word: &str) -> bool {
    matches!(word, "oh" | "o")
}

/// Whether two numbers can be an hour and minutes. `has_spoken_zero` tells
/// that "oh" stands in front of the minute, as in "eleven oh five".
pub(super) fn is_hour_and_minute(
    hour: u64,
    minute: u64,
    has_spoken_zero: bool,
    around: &Surroundings,
    value_of: ValueOf,
) -> bool {
    let minutes = if has_spoken_zero { 1..=9 } else { 10..=59 };
    if !(1..=12).contains(&hour) || !minutes.contains(&minute) {
        return false;
    }
    if is_before_half_of_day(around) {
        return true;
    }
    let number_after_next = around.after_next.and_then(value_of);
    match around.next {
        // "at two ten by twelve inches"
        Some("by") => number_after_next.is_none(),
        // "at seven thirty for eight people", but not "at two fifty for two
        // bottles" or "at two fifty for a coffee"
        Some("for") => match number_after_next {
            Some(number) if minute == 30 => number > 1,
            _ => {
                matches!(minute, 15 | 30 | 45)
                    && is_any(
                        around.after_next,
                        &["breakfast", "brunch", "lunch", "dinner"],
                    )
            }
        },
        _ => stands_alone(around),
    }
}

/// "at one thirty", "five fifteen pm", but not "at two fifty a share" or
/// "priced at five fifty".
pub(super) fn is_clock_time(around: &Surroundings) -> bool {
    if is_before_half_of_day(around) {
        return true;
    }
    if is_amount(around) {
        return false;
    }
    // "at one thirty or two fifteen", "from nine thirty until eleven fifteen"
    let continues_clock_time =
        around.follows_clock_time && is_any(around.previous, &["and", "or", "to", "until", "till"]);
    if around.ends_range_from_hour || continues_clock_time {
        return true;
    }
    match around.previous {
        Some("at" | "by" | "until" | "till") => !around.follows_number,
        // "we arrived around nine twenty", but not "he weighs around two
        // thirty"
        Some("around") => is_any(around.before_previous, VERBS_BEFORE_CLOCK_TIME),
        _ => false,
    }
}

/// "from one thirty to …"
pub(super) fn starts_clock_range(around: &Surroundings) -> bool {
    around.previous == Some("from")
        && !is_amount(around)
        && is_any(around.next, &["to", "until", "till"])
}

const VERBS_BEFORE_CLOCK_TIME: &[&str] = &[
    "arrive", "arrives", "arrived", "arriving", "meet", "meets", "met", "wake", "woke",
];

/// "in nineteen eighty four", "June twenty twenty six", but not "in twenty
/// twenty minute sessions". `has_spoken_zero` tells that "oh" stands in front
/// of the year, as in "nineteen oh five".
pub(super) fn is_year(
    century: u64,
    year: u64,
    has_spoken_zero: bool,
    around: &Surroundings,
    value_of: ValueOf,
) -> bool {
    let years = if has_spoken_zero { 1..=9 } else { 10..=99 };
    (17..=20).contains(&century)
        && years.contains(&year)
        && (stands_alone(around) || is_any(around.next, &["for", "during", "under"]))
        && is_before_year(year, around)
        // "in twenty thirty or forty minutes"
        && (!is_any(around.next, &["and", "or", "to", "by", "for"])
            || around.after_next.and_then(value_of).is_none())
}

fn is_before_year(year: u64, around: &Surroundings) -> bool {
    if around.follows_month {
        return true;
    }
    match around.previous {
        Some("in" | "since" | "year") => true,
        // "the summer of nineteen sixty nine", "the end of twenty twenty six"
        Some("of") => is_any(around.before_previous, WORDS_BEFORE_OF_YEAR),
        // "by twenty thirty" is also an amount or a time, "by nineteen eighty
        // four" is not.
        Some("by") => year >= 60 && !is_amount(around) && !around.follows_number,
        _ => false,
    }
}

const WORDS_BEFORE_OF_YEAR: &[&str] = &[
    "spring",
    "summer",
    "autumn",
    "winter",
    "beginning",
    "start",
    "middle",
    "end",
    "january",
    "february",
    "april",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// Whether nothing is counted: the sentence ends or goes on with a word that
/// no number stands in front of.
pub(super) fn stands_alone(around: &Surroundings) -> bool {
    around.next.is_none() || is_any(around.next, WORDS_AFTER_CLOCK_TIME_OR_YEAR)
}

pub(super) fn is_before_half_of_day(around: &Surroundings) -> bool {
    is_any(around.next, &["am", "pm"])
}

/// "sold at two fifty", "up by one fifty", "prices from two fifty"
fn is_amount(around: &Surroundings) -> bool {
    precedes_amount(around.before_previous)
}

pub(super) fn precedes_amount(word: Option<&str>) -> bool {
    is_any(word, WORDS_BEFORE_AMOUNT)
}

const WORDS_BEFORE_AMOUNT: &[&str] = &[
    "price",
    "prices",
    "priced",
    "cost",
    "costs",
    "sell",
    "sells",
    "sold",
    "selling",
    "buy",
    "bought",
    "buying",
    "trade",
    "trades",
    "traded",
    "trading",
    "valued",
    "listed",
    "look",
    "looks",
    "looking",
    "looked",
    "fares",
    "fees",
    "rates",
    "up",
    "down",
    "off",
    "over",
    "under",
    "increase",
    "increased",
    "increases",
    "rise",
    "rises",
    "rose",
    "grew",
    "fell",
    "falls",
    "drop",
    "dropped",
    "drops",
    "raise",
    "raised",
    "reduced",
    "lowered",
    "went",
    "goes",
    "jumped",
    "range",
    "ranges",
    "ranging",
    "anywhere",
    "multiplied",
    "divided",
    "weight",
    "weighed",
    "capped",
];

const WORDS_AFTER_CLOCK_TIME_OR_YEAR: &[&str] = &[
    "and",
    "or",
    "but",
    "to",
    "until",
    "till",
    "on",
    "in",
    "at",
    "by",
    "with",
    "without",
    "because",
    "so",
    "if",
    "when",
    "while",
    "where",
    "which",
    "who",
    "that",
    "then",
    "before",
    "after",
    "since",
    "as",
    "instead",
    "please",
    "i",
    "we",
    "you",
    "he",
    "she",
    "it",
    "they",
    "there",
    "the",
    "this",
    "my",
    "our",
    "your",
    "his",
    "her",
    "their",
    "is",
    "was",
    "are",
    "were",
    "will",
    "would",
    "can",
    "could",
    "should",
    "had",
    "has",
    "have",
    "not",
    "just",
    "today",
    "tomorrow",
    "tonight",
    "yesterday",
    "every",
    "sharp",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

/// "acht Uhr dreißig" is a time in front of these words and at the end, "acht
/// Uhr dreißig Leute" is not. `text` is the word as it is written.
pub(super) fn follows_german_clock_time(word: &str, text: &str) -> bool {
    // "klingelt", "gibt", "fällt": a counted noun is capitalized, and an
    // adjective in front of it does not end in t.
    WORDS_AFTER_GERMAN_CLOCK_TIME.contains(&word)
        || (word.ends_with('t')
            && text.starts_with(char::is_lowercase)
            && !WORDS_IN_COUNTS_ENDING_IN_T.contains(&word))
}

/// Units and the adverbs of "dreißig gut gelaunte Gäste".
const WORDS_IN_COUNTS_ENDING_IN_T: &[&str] = &[
    "prozent",
    "watt",
    "kilowatt",
    "megawatt",
    "gigawatt",
    "volt",
    "kilovolt",
    "cent",
    "punkt",
    "blatt",
    "bit",
    "kilobit",
    "megabit",
    "gigabit",
    "gut",
    "leicht",
    "schlecht",
    "schlicht",
    "echt",
    "recht",
    "fast",
    "meist",
    "weit",
    "direkt",
    "absolut",
    "komplett",
    "hochst",
    "ausserst",
    "bekannt",
    "insgesamt",
    "privat",
    "selbst",
];

const WORDS_AFTER_GERMAN_CLOCK_TIME: &[&str] = &[
    "und",
    "oder",
    "aber",
    "bis",
    "am",
    "an",
    "ab",
    "auf",
    "in",
    "im",
    "bei",
    "beim",
    "mit",
    "zu",
    "zum",
    "zur",
    "vor",
    "nach",
    "von",
    "vom",
    "los",
    "statt",
    "da",
    "dann",
    "wenn",
    "weil",
    "dass",
    "sondern",
    "als",
    "ich",
    "du",
    "er",
    "sie",
    "es",
    "wir",
    "ihr",
    "man",
    "der",
    "die",
    "das",
    "den",
    "dem",
    "fur",
    "gegen",
    "ohne",
    "durch",
    "um",
    "wegen",
    "trotz",
    "seit",
    "wahrend",
    "bevor",
    "nachdem",
    "sobald",
    "falls",
    "ob",
    "obwohl",
    "denn",
    "doch",
    "also",
    "damit",
    "hier",
    "dort",
    "schon",
    "wieder",
    "immer",
    "wo",
    "was",
    "wer",
    "ein",
    "eine",
    "einen",
    "einem",
    "einer",
    "kein",
    "keine",
    "keinen",
    "jeden",
    "jede",
    "jedes",
    "mein",
    "meine",
    "meinen",
    "dein",
    "deine",
    "deinen",
    "seine",
    "seinen",
    "unser",
    "unsere",
    "unseren",
    "mich",
    "mir",
    "dich",
    "dir",
    "uns",
    "euch",
    "sich",
    "ihn",
    "ihm",
    "ihnen",
    "alle",
    "alles",
    "wurde",
    "wurden",
    "hatte",
    "hatten",
    "konnte",
    "konnten",
    "wollte",
    "wollten",
    "sollte",
    "sollten",
    "musste",
    "mussten",
    "darf",
    "durfen",
    "will",
    "wollen",
    "gab",
    "ging",
    "gingen",
    "gehen",
    "kam",
    "kamen",
    "kommen",
    "fing",
    "fangen",
    "begann",
    "beginnen",
    "fuhr",
    "fuhren",
    "fahren",
    "starten",
    "startete",
    "endete",
    "fiel",
    "klingelte",
    "stand",
    "stehen",
    "rief",
    "traf",
    "trafen",
    "ist",
    "war",
    "sind",
    "waren",
    "wird",
    "werden",
    "hat",
    "habe",
    "haben",
    "kann",
    "konnen",
    "muss",
    "mussen",
    "soll",
    "sollen",
    "geht",
    "kommt",
    "beginnt",
    "startet",
    "fahrt",
    "treffen",
    "sein",
    "nicht",
    "noch",
    "heute",
    "morgen",
    "ubermorgen",
    "gestern",
    "morgens",
    "vormittags",
    "mittags",
    "nachmittags",
    "abends",
    "nachts",
    "fruh",
    "montags",
    "dienstags",
    "mittwochs",
    "donnerstags",
    "freitags",
    "samstags",
    "sonntags",
];

/// "May" and "March" are also verbs, so only the capitalized form counts.
/// `text` is the word as it is written.
pub(super) fn is_month(word: &str, text: &str) -> bool {
    ENGLISH_MONTHS.contains(&word)
        && (!matches!(word, "may" | "march") || text.starts_with(char::is_uppercase))
}

/// A word of a day, such as "first" or both words of "twenty-first".
pub(super) fn is_day_of_month(word: &str) -> bool {
    DAYS_OF_MONTH.contains(&word)
}

const DAYS_OF_MONTH: &[&str] = &[
    "first",
    "second",
    "third",
    "fourth",
    "fifth",
    "sixth",
    "seventh",
    "eighth",
    "ninth",
    "tenth",
    "eleventh",
    "twelfth",
    "thirteenth",
    "fourteenth",
    "fifteenth",
    "sixteenth",
    "seventeenth",
    "eighteenth",
    "nineteenth",
    "twentieth",
    "thirtieth",
    "twenty",
    "thirty",
];

/// Whether an English ordinal stays spelled out in this sentence.
pub(super) fn keeps_ordinal(last_word: &str, is_single_word: bool, around: &Surroundings) -> bool {
    let follows_article = is_any(around.previous, &["a", "an"]);
    // "a tenth of the price"
    if is_single_word {
        return follows_article;
    }
    // "a thirty second timer" is 30 seconds, "her thirty-second birthday" the
    // 32nd.
    last_word == "second"
        && !is_any(around.next, WORDS_AFTER_ORDINAL_SECOND)
        && !is_any(around.next, ENGLISH_MONTHS)
        && !is_any(around.previous, ENGLISH_MONTHS)
        && (around.next.is_some() || follows_article)
}

const WORDS_AFTER_ORDINAL_SECOND: &[&str] = &[
    "of",
    "birthday",
    "anniversary",
    "century",
    "floor",
    "street",
    "avenue",
    "president",
    "amendment",
    "place",
    "edition",
    "annual",
    "congress",
    "chapter",
    "element",
    "row",
    "day",
    "week",
    "psalm",
];

const ENGLISH_MONTHS: &[&str] = &[
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// Whether a number other than 1 stays spelled out in this sentence. `word`
/// is the number when it is a single word.
pub(super) fn keeps_cardinal(
    value: u64,
    word: Option<&str>,
    around: &Surroundings,
    code: &str,
    value_of: ValueOf,
) -> bool {
    // "one or two", "ein oder zwei"
    if value == 2 {
        let (ones, links) = alternatives(code);
        if is_any(around.previous, links) && is_any(around.before_previous, ones) {
            return true;
        }
    }

    match (code, word) {
        ("en", _) => {
            // "two thirds", "the nineteen eighties", "the two of us"
            is_any(around.next, ENGLISH_FRACTIONS_AND_DECADES)
                // "a hundred and twenty" has no digit form here, so its end
                // must not get one either.
                || (around.previous == Some("and")
                    && !around.follows_number
                    && is_any(around.before_previous, &["hundred", "thousand", "million"]))
                || (around.previous == Some("the")
                    && around.next == Some("of")
                    && is_any(around.after_next, &["us", "you", "them"]))
        }
        // "die Elf", "mehrere Hundert", "die Million"
        ("de", _)
            if around.is_capitalized_inside_sentence && !is_any(around.previous, GERMAN_LABELS) =>
        {
            true
        }
        ("de", Some("tausend")) => around.next == Some("dank"),
        ("de", Some("null")) => is_any(around.next, &["ahnung", "bock", "problemo"]),
        // "gib acht", "hab acht auf dich", but not "gib acht Euro"
        ("de", Some("acht")) => {
            is_any(
                around.previous,
                &["gib", "gebt", "gab", "geben", "hab", "habt"],
            ) && (around.next.is_none() || is_any(around.next, &["auf", "dass"]))
        }
        // "les deux" also means "both", "neuf" also "new", "mille mercis"
        ("fr", Some("deux")) => around.previous == Some("les"),
        ("fr", Some("mille")) => is_any(around.next, &["mercis", "excuses"]),
        ("fr", Some("neuf")) => {
            let is_listed = [around.previous_across_comma, around.next_across_comma]
                .into_iter()
                .any(|word| word.and_then(value_of).is_some());
            !is_listed && (around.next.is_none() || is_any(around.next, FRENCH_WORDS_AFTER_NEW))
        }
        // "los dos" also means "both", "a las dos" is a time
        ("es", Some("dos")) => {
            around.previous == Some("los")
                || (around.previous == Some("las") && around.before_previous != Some("a"))
        }
        ("es", Some("mil")) => around.next == Some("gracias"),
        ("nl", Some("duizend")) => around.next == Some("dank"),
        ("nl", Some("acht")) => {
            is_any(around.previous, &["geef", "geeft", "geven", "sla", "slaat"])
                && (around.next.is_none() || is_any(around.next, &["op", "dat"]))
        }
        // The birthday song.
        ("pl", Some("sto")) => around.next == Some("lat"),
        _ => false,
    }
}

/// The words for 1 and "or" in front of a 2 that stays, as in "one or two".
fn alternatives(code: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match code {
        "en" => (&["one"], &["or"]),
        "de" => (
            &["ein", "eine", "einen", "einem", "einer", "eins"],
            &["oder"],
        ),
        "fr" => (&["un", "une"], &["ou"]),
        "es" => (&["un", "uno", "una"], &["o"]),
        "nl" => (&["een", dutch::NUMERAL_ONE], &["of"]),
        "pl" => (
            &["jeden", "jedna", "jedno", "jedną"],
            &["lub", "albo", "czy"],
        ),
        _ => (&[], &[]),
    }
}

const ENGLISH_FRACTIONS_AND_DECADES: &[&str] = &[
    "thirds",
    "quarters",
    "fourths",
    "fifths",
    "sixths",
    "sevenths",
    "eighths",
    "ninths",
    "tenths",
    "hundredths",
    "thousandths",
    "twenties",
    "thirties",
    "forties",
    "fifties",
    "sixties",
    "seventies",
    "eighties",
    "nineties",
];

const FRENCH_WORDS_AFTER_NEW: &[&str] = &[
    "et", "ou", "de", "a", "pour", "est", "qui", "que", "dans", "avec", "mais", "sur", "en",
    "chez", "au", "par", "sans",
];

/// Ordinary words of a language that a parser of another language reads as a
/// number, such as English "once" (Spanish 11) and Polish "ten" ("this").
/// They matter when a text is tried in several languages.
pub(super) fn ordinary_words(code: &str) -> &'static [&'static str] {
    match code {
        "en" => &[
            "once", "elf", "cent", "mille", "mil", "million", "seize", "sept", "null", "dos",
            "tres",
        ],
        "de" => &["cent", "mille", "once", "mil", "dos"],
        "fr" => &["once", "mil", "dos", "tres", "très", "nul", "elf"],
        "es" => &["ten", "once"],
        "nl" => &["ten", "onze", "cent", "mille", "null"],
        "pl" => &["ten", "one", "elf", "cent", "mil"],
        _ => &[],
    }
}
