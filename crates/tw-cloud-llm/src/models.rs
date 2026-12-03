//! The models a service lists, kept in the plugin's data folder as the
//! macOS plugins keep them in their settings (`fetchedLLMModels`), so that
//! the app can list them without the API key.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::Error;

/// After this long the list is fetched again, as on macOS.
const LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
/// After a failed fetch, the requests of the next hour do not try again.
const RETRY: Duration = Duration::from_secs(60 * 60);
const FILE: &str = "llm-models.json";

/// A model as the service lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedModel {
    pub id: String,
    pub name: String,
}

#[derive(Default)]
struct Kept {
    models: Vec<FetchedModel>,
    fetched_at: Option<SystemTime>,
    /// A fetch runs.
    fetching: bool,
    /// The last fetch failed; none before this time.
    retry_at: Option<SystemTime>,
}

/// The fetched list, shared with the thread that fetches it.
#[derive(Default)]
pub(crate) struct Cache {
    file: Option<PathBuf>,
    kept: Arc<Mutex<Kept>>,
}

impl Cache {
    /// The list kept in `dir`, if any.
    pub fn load(dir: PathBuf) -> Self {
        let file = dir.join(FILE);
        let kept = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .map(|json| Kept {
                models: json["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| {
                        let id = m["id"].as_str()?.trim();
                        (!id.is_empty()).then(|| FetchedModel {
                            id: id.to_owned(),
                            name: m["name"].as_str().unwrap_or(id).to_owned(),
                        })
                    })
                    .collect(),
                fetched_at: json["fetchedAt"]
                    .as_u64()
                    .map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s)),
                fetching: false,
                retry_at: None,
            })
            .unwrap_or_default();
        Self {
            file: Some(file),
            kept: Arc::new(Mutex::new(kept)),
        }
    }

    pub fn models(&self) -> Vec<FetchedModel> {
        self.kept
            .lock()
            .map(|kept| kept.models.clone())
            .unwrap_or_default()
    }

    /// Starts `fetch` on a thread of its own when the list is missing or old
    /// and no fetch runs. A failed fetch keeps the list there is.
    pub fn refresh_if_stale<F>(&self, fetch: F)
    where
        F: FnOnce() -> Option<Result<Vec<FetchedModel>, Error>> + Send + 'static,
    {
        let Some(file) = self.file.clone() else {
            return;
        };
        {
            let Ok(mut kept) = self.kept.lock() else {
                return;
            };
            let fresh = kept
                .fetched_at
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .is_some_and(|age| age < LIFETIME);
            let waiting = kept.retry_at.is_some_and(|at| SystemTime::now() < at);
            if fresh || kept.fetching || waiting {
                return;
            }
            kept.fetching = true;
        }
        let kept = Arc::clone(&self.kept);
        std::thread::spawn(move || {
            let fetched = fetch();
            let Ok(mut kept) = kept.lock() else {
                return;
            };
            kept.fetching = false;
            match fetched {
                Some(Ok(models)) if !models.is_empty() => {
                    let now = SystemTime::now();
                    save(&file, &models, now);
                    kept.models = models;
                    kept.fetched_at = Some(now);
                }
                Some(Err(error)) => {
                    eprintln!("The model list could not be fetched: {error}");
                    kept.retry_at = Some(SystemTime::now() + RETRY);
                }
                // A service without a list, or an empty one: not again.
                _ => kept.fetched_at = Some(SystemTime::now()),
            }
        });
    }

    #[cfg(test)]
    pub fn wait(&self) {
        while self.kept.lock().is_ok_and(|kept| kept.fetching) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn save(file: &std::path::Path, models: &[FetchedModel], at: SystemTime) {
    let seconds = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let json = json!({
        "fetchedAt": seconds,
        "models": models.iter().map(|m| json!({"id": m.id, "name": m.name})).collect::<Vec<_>>(),
    });
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            let partial = file.with_extension("json.part");
            std::fs::write(&partial, json.to_string())?;
            std::fs::rename(&partial, file)
        });
    if let Err(error) = written {
        eprintln!("The model list could not be saved: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn waits_an_hour_after_a_failed_fetch() {
        let dir = std::env::temp_dir().join(format!("tw-cloud-llm-retry-{}", std::process::id()));
        let cache = Cache::load(dir.clone());
        let calls = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let calls = Arc::clone(&calls);
            cache.refresh_if_stale(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                Some(Err(Error::network("offline")))
            });
            cache.wait();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(cache.models().is_empty());
        assert!(!dir.join(FILE).exists());
    }
}
