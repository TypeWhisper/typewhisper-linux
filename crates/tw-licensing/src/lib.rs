//! TypeWhisper's licenses on Linux: commercial licenses and supporter keys,
//! sold through Polar, as in the macOS and Windows apps.
//!
//! A key is activated once per device and user, and validated again now and
//! then. [`polar`] talks to Polar, [`licenses`] keeps the status between
//! checks, [`model`] knows the plans, [`retirements`] keeps the activations
//! that a new key replaced until Polar ended them. The crate does no I/O of
//! its own beyond the requests; the app keeps the keys in the keyring and the
//! status in its settings.

pub mod clock;
pub mod licenses;
pub mod model;
pub mod polar;
pub mod retirements;

pub use licenses::{Checked, Licenses, Record};
pub use model::{CommercialTier, Entitlement, Kind, Status, SupporterTier, masked_key};
pub use polar::{Client, Credential, Device, Error, Transport, Validation};
pub use retirements::{Asked, Left, Pass, Retirements};

/// Why a key could not be activated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivationError {
    Polar(Error),
    /// The key is valid, but for nothing TypeWhisper sells.
    Unrecognized,
    /// Polar does not grant the key.
    NotGranted,
}

impl std::fmt::Display for ActivationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ActivationError::Polar(error) => error.fmt(f),
            ActivationError::Unrecognized => f.write_str("not a TypeWhisper license"),
            ActivationError::NotGranted => f.write_str("the license is not granted"),
        }
    }
}

impl std::error::Error for ActivationError {}

impl ActivationError {
    /// Whether the key may activate after a pass over this device's
    /// activations that wait to be ended: Polar refused it, as it does for a
    /// key on as many devices as its plan allows, and one of them may be an
    /// activation this device left behind.
    pub fn retry_after_retiring(&self) -> bool {
        matches!(self, ActivationError::Polar(Error::NotPermitted))
    }
}

/// A key activated on this device: what to store in the keyring and what it
/// gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activated {
    pub credential: Credential,
    pub entitlement: Entitlement,
}

/// Activates `key` on this device and validates the new activation to learn
/// what it gives. When the validation fails or the key gives nothing
/// TypeWhisper knows, the activation is ended again, so it does not hold one
/// of the key's devices; if Polar does not end it, it goes into `left` for
/// the app to end later. Blocks until Polar answered.
pub fn activate<T: Transport>(
    client: &Client<T>,
    key: &str,
    device: &Device,
    left: &mut Retirements,
) -> Result<Activated, ActivationError> {
    let key = key.trim();
    let activation_id = client
        .activate(key, device)
        .map_err(ActivationError::Polar)?;
    let credential = Credential {
        key: key.to_owned(),
        activation_id,
    };
    let result = client
        .validate(&credential)
        .map_err(ActivationError::Polar)
        .and_then(|validation| {
            if !validation.granted() {
                return Err(ActivationError::NotGranted);
            }
            validation
                .entitlement()
                .ok_or(ActivationError::Unrecognized)
        });
    match result {
        Ok(entitlement) => Ok(Activated {
            credential,
            entitlement,
        }),
        Err(error) => {
            match client.deactivate(&credential) {
                Ok(()) | Err(Error::NotFound) => {}
                Err(rollback) => {
                    eprintln!(
                        "typewhisper: license: the new activation stays in Polar: {rollback}"
                    );
                    left.add(credential);
                }
            }
            Err(error)
        }
    }
}

/// What entering a key came to, see [`enter_key`].
#[derive(Debug)]
pub struct Entered {
    pub outcome: Outcome,
    /// The kind of the stored key that was entered again, whose activation
    /// Polar no longer knows: the app forgets it.
    pub gone: Option<Kind>,
    /// Activations that a failed try could not give back, for the app to
    /// keep in its list. The flow asked Polar for them, so they are in
    /// `asked`.
    pub left: Retirements,
    /// The pass over the activations that wait to be ended, when Polar
    /// refused the key; the list it was given has changed.
    pub pass: Option<Pass>,
    /// The activations this flow asked Polar to end, which its later passes
    /// do not ask again.
    pub asked: Asked,
}

/// What came of a key entered on License.
#[derive(Debug)]
pub enum Outcome {
    /// The key is stored on this device already, so its activation was
    /// validated again instead of taking another of the key's devices, as on
    /// macOS. The app applies the answer as a check of `kind`.
    Checked {
        kind: Kind,
        credential: Credential,
        result: Result<Validation, Error>,
    },
    /// A new activation, or why there is none.
    Activated(Result<Activated, ActivationError>),
}

/// What entering `key` on License does, without the keyring: the app reads
/// `stored`, the keys this device holds, and `waiting`, the activations to
/// end, beforehand, and saves the list afterwards; `None` for a list that
/// could not be read.
///
/// A key that is stored already is validated rather than activated again;
/// only if Polar no longer knows its activation, it is activated anew. When
/// Polar refuses the key, as it does for one on as many devices as its plan
/// allows, a pass over `waiting` asks for the key's own activations first,
/// and once Polar ended one of them, the key gets one more try. Blocks until
/// Polar answered.
pub fn enter_key<T: Transport>(
    client: &Client<T>,
    key: &str,
    device: &Device,
    stored: &[(Kind, Credential)],
    waiting: Option<&mut Retirements>,
) -> Entered {
    let key = key.trim();
    let mut gone = None;
    if let Some((kind, credential)) = stored.iter().find(|(_, c)| c.key.trim() == key) {
        match client.validate(credential) {
            Err(Error::NotFound) => gone = Some(*kind),
            result => {
                return Entered {
                    outcome: Outcome::Checked {
                        kind: *kind,
                        credential: credential.clone(),
                        result,
                    },
                    gone,
                    left: Retirements::default(),
                    pass: None,
                    asked: Asked::new(),
                };
            }
        }
    }
    let mut left = Retirements::default();
    let mut asked = Asked::new();
    let mut pass = None;
    let mut result = activate(client, key, device, &mut left);
    if let Some(waiting) = waiting
        && result
            .as_ref()
            .is_err_and(ActivationError::retry_after_retiring)
    {
        let in_use: Vec<&str> = stored
            .iter()
            .map(|(_, c)| c.activation_id.as_str())
            .collect();
        let freed = waiting.free(client, key, &in_use, &mut asked);
        if freed.freed > 0 {
            result = activate(client, key, device, &mut left);
        }
        pass = Some(freed);
    }
    // Their rollback asked Polar once already.
    asked.extend(left.activation_ids().map(str::to_owned));
    Entered {
        outcome: Outcome::Activated(result),
        gone,
        left,
        pass,
        asked,
    }
}
