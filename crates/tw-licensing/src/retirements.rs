//! Activations to end: those that a new key replaced on this device, and
//! one that a failed activation could not give back. Each holds one of its
//! key's devices until Polar has ended it, so the app keeps those Polar did
//! not end in the keyring and tries again later, as the macOS app does for a
//! managed key that changes.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{Client, Credential, Error, Transport};

/// Refusals that a retry does not change; after this many, an activation is
/// given up, as on macOS.
pub const MAX_REJECTIONS: u32 = 3;

/// A pass asks Polar to end at most this many activations, as on macOS.
pub const PER_PASS: usize = 3;

/// The keyring entry of the activations to end, of both kinds, named like
/// the macOS app's Keychain account for them.
pub const ENTRY: &str = "polar-license-retirements";

/// The activations that one flow, such as entering a key, asked Polar to
/// end. No later pass of the same flow asks again for them, as the macOS app
/// keeps its `attempted` set: a refusal counts once, and Polar is not asked
/// again seconds after it answered 429.
pub type Asked = HashSet<String>;

/// The activations to end, in the shape of the macOS app's queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retirements {
    version: u32,
    entries: Vec<Retirement>,
}

/// What a pass over the activations to end did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pass {
    /// Activations that Polar ended or no longer knows.
    pub ended: usize,
    /// Activations of the key a pass frees that Polar ended just now. One it
    /// no longer knew held none of the key's devices.
    pub freed: usize,
    /// The errors of those Polar did not end, kept or given up.
    pub errors: Vec<Error>,
    /// What the list holds now.
    pub left: Left,
}

/// What a pass left in the list, which decides when the next one is due.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Left {
    /// Nothing; no pass is due.
    #[default]
    Nothing,
    /// Activations that Polar did not end.
    Failed,
    /// Activations the pass had no room for.
    Untried,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Retirement {
    #[serde(flatten)]
    credential: Credential,
    #[serde(rename = "rejectedAttempts", default)]
    rejected: u32,
}

impl Default for Retirements {
    fn default() -> Self {
        Self {
            version: 1,
            entries: Vec::new(),
        }
    }
}

impl Retirements {
    /// `None` for an entry that cannot be read, which the app then leaves
    /// alone rather than lose the keys in it.
    pub fn from_json(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The activations, to add them to another list.
    pub fn into_credentials(self) -> Vec<Credential> {
        self.entries.into_iter().map(|e| e.credential).collect()
    }

    /// Adds an activation to end, once.
    pub fn add(&mut self, credential: Credential) {
        if !self
            .entries
            .iter()
            .any(|e| e.credential.activation_id == credential.activation_id)
        {
            self.entries.push(Retirement {
                credential,
                rejected: 0,
            });
        }
    }

    /// Adds the activations of `other` that the list does not hold yet, with
    /// the refusals counted so far.
    pub fn merge(&mut self, other: Retirements) {
        for entry in other.entries {
            if !self.contains(&entry.credential.activation_id) {
                self.entries.push(entry);
            }
        }
    }

    /// Keeps only the activations for which `keep` is true.
    pub fn retain(&mut self, mut keep: impl FnMut(&Credential) -> bool) {
        self.entries.retain(|e| keep(&e.credential));
    }

    /// The IDs of the activations in the list.
    pub fn activation_ids(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .map(|e| e.credential.activation_id.as_str())
    }

    /// Whether the list holds this activation.
    pub fn contains(&self, activation_id: &str) -> bool {
        self.entries
            .iter()
            .any(|e| e.credential.activation_id == activation_id)
    }

    /// Takes an activation out of the list, as when its key stays in use.
    pub fn remove(&mut self, activation_id: &str) {
        self.entries
            .retain(|e| e.credential.activation_id != activation_id);
    }

    /// Asks Polar to end up to [`PER_PASS`] activations. Those `in_use`, the
    /// keys this device holds, only leave the list; those in `asked` stay
    /// for the next pass without a request, and the others asked now join
    /// `asked`. Keeps those Polar did not end for the next pass, after those
    /// it had no room for, and gives one up after [`MAX_REJECTIONS`] refusals
    /// that a retry does not change. Blocks until Polar answered.
    pub fn retire<T: Transport>(
        &mut self,
        client: &Client<T>,
        in_use: &[&str],
        asked: &mut Asked,
    ) -> Pass {
        self.pass(client, None, in_use, asked)
    }

    /// A pass as [`Retirements::retire`] makes it, for a `key` that Polar
    /// would not activate: the activations of `key` come first, and
    /// [`Pass::freed`] counts those Polar ended, after which `key` may
    /// activate. Blocks until Polar answered.
    pub fn free<T: Transport>(
        &mut self,
        client: &Client<T>,
        key: &str,
        in_use: &[&str],
        asked: &mut Asked,
    ) -> Pass {
        self.pass(client, Some(key.trim()), in_use, asked)
    }

    fn pass<T: Transport>(
        &mut self,
        client: &Client<T>,
        key: Option<&str>,
        in_use: &[&str],
        asked: &mut Asked,
    ) -> Pass {
        let of_key = |entry: &Retirement| key.is_some_and(|key| entry.credential.key.trim() == key);
        let mut pass = Pass::default();
        let mut sent = 0;
        let mut untried = Vec::new();
        let mut kept = Vec::new();
        let (mut order, others): (Vec<_>, Vec<_>) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition(of_key);
        order.extend(others);
        for mut entry in order {
            let id = entry.credential.activation_id.as_str();
            if in_use.contains(&id) {
                continue;
            }
            if asked.contains(id) {
                kept.push(entry);
                continue;
            }
            if sent == PER_PASS {
                untried.push(entry);
                continue;
            }
            sent += 1;
            asked.insert(id.to_owned());
            match client.deactivate(&entry.credential) {
                Ok(()) => {
                    pass.ended += 1;
                    if of_key(&entry) {
                        pass.freed += 1;
                    }
                }
                Err(Error::NotFound) => pass.ended += 1,
                Err(error) => {
                    if final_refusal(&error) {
                        entry.rejected += 1;
                    }
                    pass.errors.push(error);
                    if entry.rejected < MAX_REJECTIONS {
                        kept.push(entry);
                    }
                }
            }
        }
        pass.left = if !untried.is_empty() {
            Left::Untried
        } else if !kept.is_empty() {
            Left::Failed
        } else {
            Left::Nothing
        };
        untried.extend(kept);
        self.entries = untried;
        pass
    }
}

/// A refusal that asking again does not change: a 4xx, except those the
/// macOS app treats as passing (401, 403, 404, 408 and 429), so the only
/// copy of a key is not dropped early.
fn final_refusal(error: &Error) -> bool {
    match error {
        Error::Rejected => true,
        Error::Status(status) => {
            (400..500).contains(status) && ![401, 403, 404, 408, 429].contains(status)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::polar::{API_VERSION, Answer};

    /// Answers each deactivation of an activation as listed, 204 otherwise,
    /// and counts the requests.
    struct Polar {
        answers: Vec<(&'static str, Result<Answer, Error>)>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Transport for Polar {
        fn post(&self, url: &str, body: &str) -> Result<Answer, Error> {
            assert!(url.ends_with("/deactivate"), "{url}");
            let body: serde_json::Value = serde_json::from_str(body).unwrap();
            let id = body["activation_id"].as_str().unwrap().to_owned();
            self.asked.lock().unwrap().push(id.clone());
            self.answers
                .iter()
                .find(|(answered, _)| *answered == id)
                .map(|(_, answer)| answer.clone())
                .unwrap_or_else(|| Ok(status(204, "")))
        }
    }

    fn status(status: u16, body: &str) -> Answer {
        Answer {
            status,
            version: Some(API_VERSION.to_owned()),
            body: body.to_owned(),
        }
    }

    fn credential(id: &str) -> Credential {
        Credential {
            key: format!("TYPEWHISPER-{id}"),
            activation_id: id.to_owned(),
        }
    }

    fn client(answers: Vec<(&'static str, Result<Answer, Error>)>) -> Client<Polar> {
        polar(answers).0
    }

    /// The client and the activations it asked Polar to end.
    fn polar(
        answers: Vec<(&'static str, Result<Answer, Error>)>,
    ) -> (Client<Polar>, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let client = Client::with_transport(
            "http://polar.test/v1/customer-portal/license-keys",
            Polar {
                answers,
                asked: Arc::clone(&asked),
            },
        );
        (client, asked)
    }

    #[test]
    fn keeps_an_activation_polar_did_not_end_for_the_next_try() {
        let mut retirements = Retirements::default();
        retirements.add(credential("offline"));
        retirements.add(credential("ended"));
        retirements.add(credential("gone"));
        retirements.add(credential("ended"));
        assert_eq!(retirements.len(), 3);
        let polar = client(vec![
            (
                "offline",
                Err(Error::Network("connection refused".to_owned())),
            ),
            (
                "gone",
                Ok(status(
                    404,
                    r#"{"error":"ResourceNotFound","detail":"Not found"}"#,
                )),
            ),
        ]);
        let pass = retirements.retire(&polar, &[], &mut Asked::new());
        assert_eq!(
            pass.errors,
            [Error::Network("connection refused".to_owned())]
        );
        assert_eq!(pass.ended, 2);
        assert_eq!(pass.left, Left::Failed);
        let kept = Retirements::from_json(&retirements.to_json()).unwrap();
        assert_eq!(kept.entries.len(), 1);
        assert_eq!(kept.entries[0].credential, credential("offline"));

        // Polar answers again.
        let mut retirements = kept;
        let pass = retirements.retire(&client(Vec::new()), &[], &mut Asked::new());
        assert_eq!((pass.ended, pass.left), (1, Left::Nothing));
        assert!(pass.errors.is_empty());
        assert!(retirements.is_empty());
    }

    #[test]
    fn asks_polar_to_end_three_at_a_time() {
        let mut retirements = Retirements::default();
        for id in ["a", "b", "c", "d", "e"] {
            retirements.add(credential(id));
        }
        let (polar, asked) = polar(vec![(
            "a",
            Err(Error::Network("connection refused".to_owned())),
        )]);
        let pass = retirements.retire(&polar, &[], &mut Asked::new());
        assert_eq!(*asked.lock().unwrap(), ["a", "b", "c"]);
        assert_eq!((pass.ended, pass.left), (2, Left::Untried));
        // Those the pass had no room for come first next time.
        let ids: Vec<_> = retirements
            .entries
            .iter()
            .map(|e| e.credential.activation_id.as_str())
            .collect();
        assert_eq!(ids, ["d", "e", "a"]);

        asked.lock().unwrap().clear();
        let pass = retirements.retire(&polar, &[], &mut Asked::new());
        assert_eq!(*asked.lock().unwrap(), ["d", "e", "a"]);
        assert_eq!((pass.ended, pass.left), (2, Left::Failed));
        assert_eq!(retirements.into_credentials(), [credential("a")]);
    }

    #[test]
    fn never_ends_the_activations_in_use() {
        let mut retirements = Retirements::default();
        retirements.add(credential("current"));
        retirements.add(credential("old"));
        retirements.add(credential("supporter"));
        let (polar, asked) = polar(Vec::new());
        let pass = retirements.retire(&polar, &["current", "supporter"], &mut Asked::new());
        assert!(retirements.is_empty());
        assert_eq!(*asked.lock().unwrap(), ["old"]);
        assert_eq!((pass.ended, pass.left), (1, Left::Nothing));
    }

    /// An activation of `key`.
    fn of(key: &str, id: &str) -> Credential {
        Credential {
            key: key.to_owned(),
            activation_id: id.to_owned(),
        }
    }

    #[test]
    fn frees_a_key_with_its_own_activations_first() {
        let mut retirements = Retirements::default();
        for id in ["other1", "other2", "other3"] {
            retirements.add(credential(id));
        }
        retirements.add(of("TYPEWHISPER-MINE", "mine"));
        let (polar, sent) = polar(Vec::new());
        let mut asked = Asked::new();
        let pass = retirements.free(&polar, " TYPEWHISPER-MINE\n", &[], &mut asked);
        assert_eq!(*sent.lock().unwrap(), ["mine", "other1", "other2"]);
        assert_eq!((pass.ended, pass.freed), (3, 1));
        assert_eq!(pass.left, Left::Untried);
        assert_eq!(retirements.into_credentials(), [credential("other3")]);
        let mut ids: Vec<_> = asked.into_iter().collect();
        ids.sort();
        assert_eq!(ids, ["mine", "other1", "other2"]);
    }

    #[test]
    fn frees_nothing_with_another_key_or_an_activation_polar_no_longer_knew() {
        let mut retirements = Retirements::default();
        retirements.add(of("TYPEWHISPER-MINE", "gone"));
        retirements.add(credential("other"));
        let polar = client(vec![(
            "gone",
            Ok(status(
                404,
                r#"{"error":"ResourceNotFound","detail":"Not found"}"#,
            )),
        )]);
        let pass = retirements.free(&polar, "TYPEWHISPER-MINE", &[], &mut Asked::new());
        assert_eq!((pass.ended, pass.freed), (2, 0));
        assert!(retirements.is_empty());
        // A pass for no key frees none.
        retirements.add(of("TYPEWHISPER-MINE", "mine"));
        let pass = retirements.retire(&polar, &[], &mut Asked::new());
        assert_eq!((pass.ended, pass.freed), (1, 0));
    }

    #[test]
    fn asks_once_for_each_activation_in_a_flow() {
        let mut retirements = Retirements::default();
        retirements.add(credential("limited"));
        retirements.add(credential("malformed"));
        retirements.add(credential("later"));
        let (polar, sent) = polar(vec![
            ("limited", Ok(status(429, ""))),
            ("malformed", Ok(status(422, r#"{"detail":[]}"#))),
        ]);
        let mut asked = Asked::new();
        let pass = retirements.free(&polar, "TYPEWHISPER-OTHER", &[], &mut asked);
        assert_eq!(pass.errors, [Error::Status(429), Error::Rejected]);
        assert_eq!(retirements.len(), 2);

        // The same flow's next pass sends neither again, so the 422 counts
        // once and Polar gets no second request right after its 429.
        retirements.add(credential("replaced"));
        sent.lock().unwrap().clear();
        let pass = retirements.retire(&polar, &[], &mut asked);
        assert_eq!(*sent.lock().unwrap(), ["replaced"]);
        assert!(pass.errors.is_empty());
        assert_eq!((pass.ended, pass.left), (1, Left::Failed));
        let rejected: Vec<_> = retirements
            .entries
            .iter()
            .map(|e| (e.credential.activation_id.as_str(), e.rejected))
            .collect();
        assert_eq!(rejected, [("limited", 0), ("malformed", 1)]);

        // A later flow asks again.
        sent.lock().unwrap().clear();
        retirements.retire(&polar, &[], &mut Asked::new());
        assert_eq!(*sent.lock().unwrap(), ["limited", "malformed"]);
    }

    #[test]
    fn merges_lists_with_their_refusals() {
        let mut held = Retirements::default();
        held.add(credential("malformed"));
        held.add(credential("both"));
        let polar = client(vec![("malformed", Ok(status(422, r#"{"detail":[]}"#)))]);
        held.retire(&polar, &[], &mut Asked::new());
        let mut list = Retirements::default();
        list.add(credential("both"));
        list.add(credential("listed"));
        held.add(credential("both"));
        list.merge(held);
        let merged: Vec<_> = list
            .entries
            .iter()
            .map(|e| (e.credential.activation_id.as_str(), e.rejected))
            .collect();
        assert_eq!(merged, [("both", 0), ("listed", 0), ("malformed", 1)]);
        list.retain(|c| c.activation_id != "listed");
        assert_eq!(
            list.activation_ids().collect::<Vec<_>>(),
            ["both", "malformed"]
        );
    }

    #[test]
    fn takes_an_activation_out_of_the_list() {
        let mut retirements = Retirements::default();
        retirements.add(credential("a"));
        retirements.add(credential("b"));
        assert!(retirements.contains("a"));
        retirements.remove("a");
        assert!(!retirements.contains("a"));
        assert_eq!(retirements.into_credentials(), [credential("b")]);
    }

    #[test]
    fn gives_up_after_refusals_a_retry_does_not_change() {
        let mut retirements = Retirements::default();
        retirements.add(credential("malformed"));
        retirements.add(credential("limited"));
        let polar = client(vec![
            ("malformed", Ok(status(422, r#"{"detail":[]}"#))),
            ("limited", Ok(status(429, ""))),
        ]);
        for _ in 1..MAX_REJECTIONS {
            retirements.retire(&polar, &[], &mut Asked::new());
            assert_eq!(retirements.len(), 2);
        }
        retirements.retire(&polar, &[], &mut Asked::new());
        assert_eq!(retirements.len(), 1);
        assert_eq!(retirements.entries[0].credential, credential("limited"));
    }

    #[test]
    fn stores_the_queue_as_the_macos_app_does() {
        let mut retirements = Retirements::default();
        retirements.add(credential("a1"));
        assert_eq!(
            retirements.to_json(),
            r#"{"version":1,"entries":[{"key":"TYPEWHISPER-a1","activationId":"a1","rejectedAttempts":0}]}"#
        );
        // The macOS app also keeps its own counters and times.
        let mac = r#"{"version":1,"entries":[{"key":"K","activationId":"a2","failedAttempts":2,"nextAttemptAt":786000000}]}"#;
        let read = Retirements::from_json(mac).unwrap();
        let expected = Credential {
            key: "K".to_owned(),
            activation_id: "a2".to_owned(),
        };
        assert_eq!(read.entries[0].credential, expected);
        assert_eq!(Retirements::from_json("TYPEWHISPER-ABCD"), None);
    }
}
