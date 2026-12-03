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
pub use retirements::{Left, Pass, Retirements};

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
