//! Mistral's chat models for workflows, as the macOS plugin offers them: the
//! models of the account's list, built into one entry per model as macOS
//! builds its catalog, with the efforts Mistral documents per model and the
//! workflow's temperature or the plugin's own. The output limit is the
//! Windows plugin's.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tw_cloud_llm::chat::Chat;
use tw_cloud_llm::{
    Efforts, Error, FetchedModel, Model, REASONING_EFFORTS, Request, Service, Values,
};

/// Mistral's API.
pub const API: &str = "https://api.mistral.ai/v1";
/// The macOS plugin's timeouts for a chat request and for the model list.
const TIMEOUT: Duration = Duration::from_secs(120);
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
/// The macOS output limit of the other plugins; longer texts get the Windows
/// budget, with its room for reasoning.
const MIN_OUTPUT_TOKENS: u32 = 4096;

const LARGE: &str = "mistral-large-4";
const MEDIUM: &str = "mistral-medium-2604";
const SMALL: &str = "mistral-small-2603";
const MINISTRAL_14B: &str = "ministral-14b-2512";
const MINISTRAL_8B: &str = "ministral-8b-2512";
const MINISTRAL_3B: &str = "ministral-3b-2512";

/// The macOS plugin's list until Mistral's own is fetched, most capable
/// first. Mistral Small 4 is the default.
const MODELS: &[Model] = &[
    Model {
        id: LARGE,
        name: "Mistral Large 4",
    },
    Model {
        id: SMALL,
        name: "Mistral Small 4",
    },
    Model {
        id: MINISTRAL_14B,
        name: "Ministral 3 14B",
    },
    Model {
        id: MINISTRAL_8B,
        name: "Ministral 3 8B",
    },
    Model {
        id: MINISTRAL_3B,
        name: "Ministral 3 3B",
    },
];

/// The chat models the macOS plugin names itself, in the order it offers
/// them before the others.
const KNOWN: &[(&str, &str)] = &[
    (LARGE, "Mistral Large 4"),
    (MEDIUM, "Mistral Medium 3.5"),
    (SMALL, "Mistral Small 4"),
    (MINISTRAL_14B, "Ministral 3 14B"),
    (MINISTRAL_8B, "Ministral 3 8B"),
    (MINISTRAL_3B, "Ministral 3 3B"),
];

/// Retired chat IDs that the macOS plugin saved, and the dated models the
/// list names as their predecessors, with the model that took over.
const MIGRATIONS: &[(&str, &str)] = &[
    ("mistral-large-latest", LARGE),
    ("mistral-large-2512", LARGE),
    ("mistral-large-2411", LARGE),
    ("mistral-large-2407", LARGE),
    ("mistral-large-2402", LARGE),
    ("mistral-large-4-0", LARGE),
    ("mistral-small-latest", SMALL),
    ("mistral-small-2506", SMALL),
    ("mistral-small-2503", SMALL),
    ("mistral-small-2501", SMALL),
    ("mistral-small-2409", SMALL),
    ("mistral-small-2402", SMALL),
    ("pixtral-12b-2409", MINISTRAL_14B),
    ("pixtral-large-2411", MINISTRAL_14B),
    ("pixtral-large-latest", MINISTRAL_14B),
    ("ministral-14b-latest", MINISTRAL_14B),
    ("ministral-8b-latest", MINISTRAL_8B),
    ("ministral-8b-2410", MINISTRAL_8B),
    ("ministral-3b-latest", MINISTRAL_3B),
    ("ministral-3b-2410", MINISTRAL_3B),
];

fn migration(id: &str) -> Option<&'static str> {
    MIGRATIONS
        .iter()
        .find(|(old, _)| *old == id)
        .map(|(_, new)| *new)
}

/// The `reasoning_effort` levels a model takes, fastest first, as Mistral
/// documents them. Large 4 thinks at `high` unless asked for less; Small 4
/// and Medium 3.5 do not think without an effort, as with `none`. Ministral 3
/// refuses the field.
fn efforts(model: &str) -> Efforts {
    if model.starts_with(LARGE) {
        Efforts {
            ids: &["low", "medium", "high"],
            service_default: Some("high"),
        }
    } else if model.starts_with(SMALL) || model.starts_with("mistral-medium-") {
        Efforts {
            ids: &["none", "high"],
            service_default: Some("none"),
        }
    } else {
        Efforts {
            ids: &[],
            service_default: None,
        }
    }
}

/// Mistral's chat models; tests point them at a local stand-in.
#[derive(Clone)]
pub struct MistralModels {
    api: String,
}

impl Default for MistralModels {
    fn default() -> Self {
        Self::at(API)
    }
}

impl MistralModels {
    pub fn at(api: &str) -> Self {
        Self {
            api: api.trim_end_matches('/').to_owned(),
        }
    }
}

impl Service for MistralModels {
    fn plugin_id(&self) -> &'static str {
        crate::PLUGIN_ID
    }

    /// The ID the macOS plugin saves in workflows.
    fn provider_id(&self) -> &'static str {
        "mistral"
    }

    fn name(&self) -> &'static str {
        "Mistral AI"
    }

    fn models(&self) -> &'static [Model] {
        MODELS
    }

    fn default_model(&self) -> &'static str {
        SMALL
    }

    fn successor(&self, model: &str) -> Option<&'static str> {
        migration(model)
    }

    fn efforts(&self, model: &str) -> Efforts {
        efforts(model)
    }

    /// The effort chosen for the model in the plugin's settings, else its
    /// fastest, as on macOS and Windows.
    fn saved_effort<'a>(&self, settings: &'a Values, model: &str) -> Option<&'a str> {
        let ids = efforts(model).ids;
        settings
            .get(REASONING_EFFORTS)
            .and_then(|saved| saved.get(model))
            .and_then(Value::as_str)
            .filter(|saved| ids.contains(saved))
            .or_else(|| ids.first().copied())
    }

    fn timeout(&self) -> Duration {
        TIMEOUT
    }

    fn fetch_models(&self, api_key: &str) -> Option<Result<Vec<FetchedModel>, Error>> {
        let authorization = format!("Bearer {api_key}");
        let listed = tw_cloud_llm::get_json(
            &format!("{}/models", self.api),
            &[("Authorization", &authorization)],
            LIST_TIMEOUT,
        );
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Some(listed.map(|json| chat_models(&json, now)))
    }

    fn send(&self, request: &Request<'_>) -> Result<String, Error> {
        let tokens = tw_cloud_llm::output_token_budget(request.system_prompt, request.user_text)
            .max(MIN_OUTPUT_TOKENS)
            + tw_cloud_llm::REASONING_RESERVE_TOKENS;
        Chat {
            url: &format!("{}/chat/completions", self.api),
            api_key: request.api_key,
            model: request.model,
            system_prompt: request.system_prompt,
            user_text: request.user_text,
            temperature: request.temperature,
            // `none` is the same as no effort, which the macOS plugin sends.
            reasoning_effort: request.effort.filter(|e| *e != "none"),
            max_tokens: Some(("max_tokens", tokens)),
            service: "Mistral",
            timeout: request.timeout,
            ..Chat::default()
        }
        .send()
    }
}

/// The entries of Mistral's list that describe one model: the list repeats a
/// model once per alias, and each entry names the others.
struct Group<'a> {
    entry: &'a Value,
    ids: Vec<String>,
}

/// The chat models of Mistral's list, `GET /v1/models`, as the macOS plugin
/// builds its catalog: one entry per model, without retired models, models
/// this plugin replaces with another, transcription models and models for
/// code, OCR, moderation or audio. `now` is in seconds since 1970. An empty
/// result keeps the plugin's own list.
fn chat_models(json: &Value, now: u64) -> Vec<FetchedModel> {
    let entries: Vec<&Value> = json["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["id"].is_string() && !retired(entry, now))
        .collect();
    let mut models: Vec<FetchedModel> = grouped(&entries)
        .iter()
        .filter(|group| {
            let can = |name: &str| group.entry["capabilities"][name].as_bool() == Some(true);
            !can("audio_transcription") && !can("audio_transcription_realtime")
        })
        .filter(|group| offered_chat_model(group) && !superseded(&group.ids))
        .map(|group| {
            let id = canonical_id(group);
            let name = display_name(&id, group.entry);
            FetchedModel::new(id, name)
        })
        .collect();
    models.sort_by(|a, b| {
        let known = |id: &str| KNOWN.iter().position(|(known, _)| *known == id);
        match (known(&a.id), known(&b.id)) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => natural_order(&a.name, &b.name),
        }
    });
    models
}

/// Entries that name each other as aliases, as one group each.
fn grouped<'a>(entries: &[&'a Value]) -> Vec<Group<'a>> {
    let mut groups: Vec<Group<'a>> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for entry in entries {
        let mut ids: Vec<String> = vec![entry["id"].as_str().unwrap_or_default().to_owned()];
        ids.extend(
            entry["aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        match ids.iter().find_map(|id| index.get(id).copied()) {
            Some(at) => {
                for id in ids {
                    if !groups[at].ids.contains(&id) {
                        groups[at].ids.push(id);
                    }
                }
                for id in &groups[at].ids {
                    index.insert(id.clone(), at);
                }
            }
            None => {
                let mut unique: Vec<String> = Vec::with_capacity(ids.len());
                for id in ids {
                    if !unique.contains(&id) {
                        unique.push(id);
                    }
                }
                let ids = unique;
                for id in &ids {
                    index.insert(id.clone(), groups.len());
                }
                groups.push(Group { entry, ids });
            }
        }
    }
    groups
}

/// A model Mistral retires on or before `now`.
fn retired(entry: &Value, now: u64) -> bool {
    let Some(date) = entry["deprecation"].as_str().filter(|d| !d.is_empty()) else {
        return false;
    };
    date.get(..10)
        .and_then(day_starts_at)
        .is_some_and(|retires| retires <= now)
}

/// The start of a `YYYY-MM-DD` day in UTC, in seconds since 1970.
fn day_starts_at(date: &str) -> Option<u64> {
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    u64::try_from(days * 86_400).ok()
}

/// A chat model that writes text, not one for code, OCR, moderation or
/// audio input, as the macOS plugin offers them.
fn offered_chat_model(group: &Group<'_>) -> bool {
    let can = |name: &str| group.entry["capabilities"][name].as_bool() == Some(true);
    can("completion_chat")
        && ![
            "audio",
            "ocr",
            "moderation",
            "completion_fim",
            "classification",
        ]
        .iter()
        .any(|name| can(name))
        && !group.ids.iter().any(|id| {
            ["labs-", "codestral", "devstral"]
                .iter()
                .any(|prefix| id.starts_with(prefix))
        })
}

/// A model with a fixed ID that the plugin replaces with another model. A
/// `-latest` alias moves on, so it retires nothing.
fn superseded(ids: &[String]) -> bool {
    ids.iter().any(|id| {
        !id.ends_with("-latest")
            && migration(id).is_some_and(|replacement| !ids.iter().any(|i| i == replacement))
    })
}

/// A fixed ID rather than a `-latest` alias: the plugin's own if it knows the
/// model, else the newest dated one, else the one Mistral calls the model,
/// else the longest.
fn canonical_id(group: &Group<'_>) -> String {
    if let Some((known, _)) = KNOWN
        .iter()
        .find(|(id, _)| group.ids.iter().any(|i| i.as_str() == *id))
    {
        return (*known).to_owned();
    }
    let fixed: Vec<&String> = group
        .ids
        .iter()
        .filter(|id| !id.ends_with("-latest"))
        .collect();
    if let Some(dated) = fixed.iter().filter(|id| dated(id)).max() {
        return (*dated).clone();
    }
    if let Some(name) = group.entry["name"]
        .as_str()
        .filter(|name| fixed.iter().any(|id| id.as_str() == *name))
    {
        return name.to_owned();
    }
    fixed
        .iter()
        .max_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
        .map_or_else(
            || group.entry["id"].as_str().unwrap_or_default().to_owned(),
            |id| (*id).clone(),
        )
}

/// An ID that ends in a date or version of four digits, such as `-2512`.
fn dated(id: &str) -> bool {
    id.len() > 5
        && id.as_bytes()[id.len() - 5] == b'-'
        && id[id.len() - 4..].bytes().all(|b| b.is_ascii_digit())
}

/// The plugin's name for a model it knows; else a short description, since
/// Mistral names chat models by their ID; else the ID.
fn display_name(id: &str, entry: &Value) -> String {
    if let Some((_, name)) = KNOWN.iter().find(|(known, _)| *known == id) {
        return (*name).to_owned();
    }
    entry["description"]
        .as_str()
        .map(str::trim)
        .filter(|d| !d.is_empty() && d.chars().count() <= 40 && !d.contains(','))
        .map_or_else(
            || id.to_owned(),
            |d| d.strip_suffix('.').unwrap_or(d).to_owned(),
        )
}

/// Names in the order Finder sorts them: without case, and numbers by value.
fn natural_order(a: &str, b: &str) -> Ordering {
    fn runs(text: &str) -> Vec<(bool, String)> {
        let mut runs: Vec<(bool, String)> = Vec::new();
        for c in text.to_lowercase().chars() {
            let digit = c.is_ascii_digit();
            match runs.last_mut() {
                Some((last, run)) if *last == digit => run.push(c),
                _ => runs.push((digit, c.to_string())),
            }
        }
        runs
    }
    let (a_runs, b_runs) = (runs(a), runs(b));
    for (x, y) in a_runs.iter().zip(&b_runs) {
        let order = match (x, y) {
            ((true, x), (true, y)) => {
                let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                x.len().cmp(&y.len()).then_with(|| x.cmp(y))
            }
            ((_, x), (_, y)) => x.cmp(y),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    a_runs.len().cmp(&b_runs.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 1 December 2026.
    const NOW: u64 = 1_796_083_200;

    fn chat(id: &str, aliases: &[&str]) -> Value {
        json!({"id": id, "name": id, "aliases": aliases,
               "capabilities": {"completion_chat": true}})
    }

    #[test]
    fn reads_a_day_in_utc() {
        assert_eq!(day_starts_at("1970-01-01"), Some(0));
        assert_eq!(day_starts_at("2026-12-01"), Some(NOW));
        assert_eq!(day_starts_at("2026-13-01"), None);
        assert_eq!(day_starts_at("soon"), None);
    }

    #[test]
    fn builds_one_entry_per_model_as_the_macos_catalog_does() {
        let mut medium = chat("mistral-medium-2604", &["mistral-medium-latest"]);
        medium["capabilities"]["reasoning"] = json!(true);
        let listed = json!({"data": [
            chat("mistral-small-latest", &["mistral-small-2603"]),
            chat("mistral-small-2603", &["mistral-small-latest"]),
            chat("mistral-large-4-0", &["mistral-large-4", "mistral-large-latest"]),
            medium,
            chat("ministral-8b-2512", &["ministral-8b-latest"]),
            // Superseded by Ministral 3 8B, which the list also has.
            chat("ministral-8b-2410", &[]),
            // Retired.
            {"id": "mistral-small-2506", "aliases": [], "deprecation": "2026-11-30T00:00:00Z",
             "capabilities": {"completion_chat": true}},
            // Not retired yet.
            {"id": "open-mistral-nemo-2407", "name": "open-mistral-nemo", "aliases": ["open-mistral-nemo"],
             "description": "Our best multilingual open source model.", "deprecation": "2027-03-01",
             "capabilities": {"completion_chat": true}},
            {"id": "magistral-medium-latest", "name": "magistral-medium-2509",
             "aliases": ["magistral-medium-2509", "magistral-medium-2507"],
             "description": "Thinking model, frontier class, for complex tasks.",
             "capabilities": {"completion_chat": true}},
            {"id": "model-10", "description": "Model 10", "capabilities": {"completion_chat": true}},
            {"id": "model-9", "description": "Model 9.", "capabilities": {"completion_chat": true}},
            {"id": "codestral-2508", "capabilities": {"completion_chat": true, "completion_fim": true}},
            {"id": "devstral-medium-2507", "capabilities": {"completion_chat": true}},
            {"id": "labs-mistral-small-creative", "capabilities": {"completion_chat": true}},
            {"id": "mistral-ocr-2512", "capabilities": {"completion_chat": true, "ocr": true}},
            {"id": "mistral-moderation-2411", "capabilities": {"completion_chat": true, "moderation": true}},
            {"id": "voxtral-small-2507", "capabilities": {"completion_chat": true, "audio": true}},
            {"id": "voxtral-mini-transcribe-3-0", "capabilities": {"audio_transcription": true}},
            {"id": "mistral-embed", "capabilities": {"completion_chat": false}}
        ]});
        let models = chat_models(&listed, NOW);
        let shown: Vec<(&str, &str)> = models
            .iter()
            .map(|m| (m.id.as_str(), m.name.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("mistral-large-4", "Mistral Large 4"),
                ("mistral-medium-2604", "Mistral Medium 3.5"),
                ("mistral-small-2603", "Mistral Small 4"),
                ("ministral-8b-2512", "Ministral 3 8B"),
                ("magistral-medium-2509", "magistral-medium-2509"),
                ("model-9", "Model 9"),
                ("model-10", "Model 10"),
                (
                    "open-mistral-nemo-2407",
                    "Our best multilingual open source model"
                ),
            ]
        );
        // A list without chat models keeps the plugin's own.
        assert!(chat_models(&json!({"data": [{"id": "mistral-embed"}]}), NOW).is_empty());
    }

    #[test]
    fn knows_the_efforts_mistral_documents() {
        assert_eq!(efforts("mistral-large-4").ids, ["low", "medium", "high"]);
        assert_eq!(efforts("mistral-small-2603").ids, ["none", "high"]);
        assert_eq!(efforts("mistral-medium-latest").ids, ["none", "high"]);
        assert!(efforts("ministral-8b-2512").ids.is_empty());
        let models = MistralModels::default();
        let settings: Values = serde_json::from_value(
            json!({"reasoningEfforts": {"mistral-large-4": "high", "mistral-small-2603": "medium"}}),
        )
        .unwrap();
        assert_eq!(
            models.saved_effort(&settings, "mistral-large-4"),
            Some("high")
        );
        // One the model does not take counts as none chosen: the fastest.
        assert_eq!(
            models.saved_effort(&settings, "mistral-small-2603"),
            Some("none")
        );
        assert_eq!(
            models.saved_effort(&Values::new(), "mistral-large-4"),
            Some("low")
        );
        assert_eq!(models.saved_effort(&settings, "ministral-3b-2512"), None);
    }

    #[test]
    fn sorts_names_as_finder_does() {
        let mut names = ["Model 10", "model 9", "Alpha", "Model 9b"];
        names.sort_by(|a, b| natural_order(a, b));
        assert_eq!(names, ["Alpha", "model 9", "Model 9b", "Model 10"]);
    }
}
