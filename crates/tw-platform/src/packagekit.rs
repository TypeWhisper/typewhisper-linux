//! PackageKit on the system bus: installs and removes TypeWhisper's plugin
//! packages from the app, the way GNOME Software and Discover install
//! software, without a terminal.
//!
//! Each call is one PackageKit transaction. The transaction's hint
//! `interactive=true` lets PackageKit ask polkit to show the desktop's
//! password dialog; without it, polkit refuses at once. Installs pass
//! `ONLY_TRUSTED`, so PackageKit installs only packages whose signature the
//! system trusts.
//!
//! PackageKit up to 1.4 names its service `org.freedesktop.PackageKit`;
//! its development branch renames it to `org.freedesktop.packagekit1`,
//! which no distribution ships yet.

use std::collections::HashMap;
use std::sync::LazyLock;

use futures_util::StreamExt;
use futures_util::lock::Mutex;

use crate::zbus::{self, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant};

const SERVICE: &str = "org.freedesktop.PackageKit";
const PATH: &str = "/org/freedesktop/PackageKit";
const INTERFACE: &str = "org.freedesktop.PackageKit";
const TRANSACTION: &str = "org.freedesktop.PackageKit.Transaction";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const BUS: &str = "org.freedesktop.DBus";

/// Installs and removals of this process, one at a time. A removal checks
/// in a simulation what it would take along; another change between that
/// and the removal could make it take more, such as the app once the last
/// other plugin is gone.
static CHANGES: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

// PkFilterEnum, as bits: 1 << value.
const FILTER_NONE: u64 = 1 << 1;
const FILTER_INSTALLED: u64 = 1 << 2;
const FILTER_NOT_INSTALLED: u64 = 1 << 3;
const FILTER_NEWEST: u64 = 1 << 16;
const FILTER_ARCH: u64 = 1 << 18;

// PkTransactionFlagEnum, as bits.
const ONLY_TRUSTED: u64 = 1 << 1;
const SIMULATE: u64 = 1 << 2;

// PkExitEnum.
const EXIT_SUCCESS: u32 = 1;
const EXIT_CANCELLED: u32 = 3;
const EXIT_KEY_REQUIRED: u32 = 4;
const EXIT_CANCELLED_PRIORITY: u32 = 9;

// PkStatusEnum.
const STATUS_WAIT: u32 = 1;
const STATUS_WAITING_FOR_LOCK: u32 = 30;
const STATUS_WAITING_FOR_AUTH: u32 = 31;

/// Percentage when PackageKit does not know it.
const PERCENTAGE_UNKNOWN: u32 = 101;

// PkSigTypeEnum.
const SIG_TYPE_GPG: u32 = 1;

/// A package as PackageKit names it: `name;version;arch;data`, where data is
/// the repository, or `installed` (with the repository after a colon on
/// some backends) for an installed package.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PackageId(String);

impl PackageId {
    /// Reads a package ID; it has four fields and a name.
    pub fn parse(text: &str) -> Option<Self> {
        let fields: Vec<&str> = text.split(';').collect();
        (fields.len() == 4 && !fields[0].is_empty()).then(|| Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn field(&self, index: usize) -> &str {
        self.0.split(';').nth(index).unwrap_or_default()
    }

    pub fn name(&self) -> &str {
        self.field(0)
    }

    pub fn version(&self) -> &str {
        self.field(1)
    }

    pub fn arch(&self) -> &str {
        self.field(2)
    }

    /// The repository, or `installed…` for an installed package.
    pub fn data(&self) -> &str {
        self.field(3)
    }
}

/// Which packages [`PackageKit::resolve`] finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// The installed packages of the names.
    Installed,
    /// The newest version of each name for this computer's architecture
    /// that is not installed.
    Available,
}

impl Filter {
    fn bits(self) -> u64 {
        match self {
            Filter::Installed => FILTER_INSTALLED,
            Filter::Available => FILTER_NOT_INSTALLED | FILTER_ARCH | FILTER_NEWEST,
        }
    }
}

/// A package repository the system knows, from `GetRepoList`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    pub id: String,
    pub description: String,
    pub enabled: bool,
}

/// Whether one of `repositories` is TypeWhisper's and switched on. The
/// backends name a repository differently: dnf and zypper by the ID in its
/// file (`typewhisper`), apt by its address or file, so the name may be in
/// the ID or the description.
pub fn has_typewhisper_repository(repositories: &[Repository]) -> bool {
    repositories.iter().any(|repo| {
        repo.enabled
            && [&repo.id, &repo.description]
                .iter()
                .any(|text| text.to_ascii_lowercase().contains("typewhisper"))
    })
}

/// Where a transaction is, for the row that shows it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Progress {
    /// The desktop asks for the password.
    Authorizing,
    /// It waits for another transaction or the package manager's lock.
    Waiting,
    /// It runs; with the fraction done, from 0 to 1, when PackageKit knows.
    Working(Option<f64>),
}

/// Why a transaction failed, in the kinds the app tells apart. The details
/// are PackageKit's words, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// There is no PackageKit on the system bus.
    Unavailable(String),
    /// The user dismissed the password dialog, or polkit refused.
    NotAuthorized,
    /// The transaction was cancelled.
    Cancelled,
    /// Another program holds the package manager.
    Busy,
    /// No repository has the package.
    NotFound,
    /// The repository could not be reached.
    Network(String),
    /// The repository's signing key is not trusted yet. PackageKit installs
    /// it with [`PackageKit::trust_key`].
    KeyRequired(KeyRequest),
    /// Removing the packages would remove these other packages too, such
    /// as the app itself when the package manager installed it only for a
    /// plugin.
    WouldRemove(Vec<String>),
    /// Anything else.
    Failed(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Unavailable(details) => write!(f, "PackageKit is not available: {details}"),
            Failure::NotAuthorized => f.write_str("not authorized"),
            Failure::Cancelled => f.write_str("cancelled"),
            Failure::Busy => f.write_str("the package manager is busy"),
            Failure::NotFound => f.write_str("the package was not found"),
            Failure::Network(details) => write!(f, "network: {details}"),
            Failure::KeyRequired(key) => write!(
                f,
                "the key {} ({}) of {} is not trusted",
                key.key_id, key.fingerprint, key.repository
            ),
            Failure::WouldRemove(others) => {
                write!(f, "removing it would also remove {}", others.join(", "))
            }
            Failure::Failed(details) => f.write_str(details),
        }
    }
}

/// A repository key PackageKit asks to trust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRequest {
    pub package_id: String,
    pub repository: String,
    pub key_id: String,
    pub fingerprint: String,
}

impl KeyRequest {
    /// Whether the key is the one with `fingerprint`, with spaces and case
    /// ignored. Only the full fingerprint counts, from the request's
    /// fingerprint or, if a backend puts it there, its key ID: anyone can
    /// make a key with the same short ID.
    pub fn is_key(&self, fingerprint: &str) -> bool {
        let clean = |text: &str| -> String {
            text.chars()
                .filter(|c| !c.is_whitespace())
                .map(|c| c.to_ascii_uppercase())
                .collect()
        };
        let wanted = clean(fingerprint);
        wanted.len() >= 40
            && [&self.fingerprint, &self.key_id]
                .into_iter()
                .any(|given| clean(given) == wanted)
    }
}

/// The kind of a PackageKit error code, from PkErrorEnum.
fn failure(code: u32, details: String) -> Failure {
    match code {
        // NO_NETWORK, PACKAGE_DOWNLOAD_FAILED, REPO_NOT_AVAILABLE,
        // NO_MORE_MIRRORS_TO_TRY, CANNOT_FETCH_SOURCES.
        2 | 10 | 37 | 43 | 64 => Failure::Network(details),
        // PACKAGE_NOT_FOUND, PACKAGE_NOT_INSTALLED.
        7 | 8 => Failure::NotFound,
        // TRANSACTION_CANCELLED, CANCELLED_PRIORITY.
        17 | 65 => Failure::Cancelled,
        // CANNOT_GET_LOCK, LOCK_REQUIRED.
        26 | 67 => Failure::Busy,
        // NOT_AUTHORIZED.
        48 => Failure::NotAuthorized,
        _ => Failure::Failed(details),
    }
}

impl From<zbus::Error> for Failure {
    fn from(error: zbus::Error) -> Self {
        // polkit's refusal of the method call itself.
        if let zbus::Error::MethodError(name, _, _) = &error
            && name.as_str().ends_with(".Refused")
        {
            return Failure::NotAuthorized;
        }
        Failure::Failed(error.to_string())
    }
}

impl From<zbus::fdo::Error> for Failure {
    fn from(error: zbus::fdo::Error) -> Self {
        Failure::Failed(error.to_string())
    }
}

/// The names of the packages a simulated removal of `asked` reports
/// besides them.
fn also_removed(asked: &[PackageId], reported: &[(u32, PackageId)]) -> Vec<String> {
    let mut others: Vec<String> = reported
        .iter()
        .map(|(_, id)| id.name())
        .filter(|name| !asked.iter().any(|a| a.name() == *name))
        .map(str::to_owned)
        .collect();
    others.sort();
    others.dedup();
    others
}

/// What one transaction reported.
#[derive(Debug, Default)]
struct Report {
    packages: Vec<(u32, PackageId)>,
    repositories: Vec<Repository>,
    error: Option<(u32, String)>,
    key: Option<KeyRequest>,
    exit: Option<u32>,
}

impl Report {
    fn result(self) -> Result<Self, Failure> {
        match self.exit {
            Some(EXIT_SUCCESS) => Ok(self),
            Some(EXIT_KEY_REQUIRED) if self.key.is_some() => {
                Err(Failure::KeyRequired(self.key.expect("checked")))
            }
            exit => match self.error {
                Some((code, details)) => Err(failure(code, details)),
                None if matches!(exit, Some(EXIT_CANCELLED | EXIT_CANCELLED_PRIORITY)) => {
                    Err(Failure::Cancelled)
                }
                None => Err(Failure::Failed(format!(
                    "the transaction ended with exit code {}",
                    exit.map_or("none".to_owned(), |e| e.to_string())
                ))),
            },
        }
    }
}

/// The progress PackageKit reports through its properties.
#[derive(Debug, Clone, Copy, Default)]
struct Watched {
    status: u32,
    percentage: Option<u32>,
}

impl Watched {
    fn progress(self) -> Progress {
        match self.status {
            STATUS_WAITING_FOR_AUTH => Progress::Authorizing,
            STATUS_WAIT | STATUS_WAITING_FOR_LOCK => Progress::Waiting,
            _ => Progress::Working(
                self.percentage
                    .filter(|p| *p <= 100)
                    .map(|p| f64::from(p) / 100.0),
            ),
        }
    }
}

/// A connection to PackageKit.
pub struct PackageKit {
    connection: zbus::Connection,
    /// The locale for PackageKit's messages, such as `de_DE.UTF-8`.
    locale: Option<String>,
}

impl PackageKit {
    /// Connects to the system bus. Fails where PackageKit is neither
    /// running nor startable on demand.
    pub async fn connect() -> Result<Self, Failure> {
        let unavailable = |error: &dyn std::fmt::Display| Failure::Unavailable(error.to_string());
        let connection = zbus::Connection::system()
            .await
            .map_err(|e| unavailable(&e))?;
        let bus = zbus::fdo::DBusProxy::new(&connection)
            .await
            .map_err(|e| unavailable(&e))?;
        let name = SERVICE.try_into().map_err(|e| unavailable(&e))?;
        let running = bus
            .name_has_owner(name)
            .await
            .map_err(|e| unavailable(&e))?;
        if !running {
            let activatable = bus
                .list_activatable_names()
                .await
                .map_err(|e| unavailable(&e))?;
            if !activatable.iter().any(|n| n.as_str() == SERVICE) {
                return Err(Failure::Unavailable(format!("{SERVICE} is not on the bus")));
            }
        }
        // The bus can start PackageKit only if its service may run: a masked
        // unit is still listed. Reading a property starts it.
        connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(PROPERTIES),
                "Get",
                &(INTERFACE, "VersionMajor"),
            )
            .await
            .map_err(|e| Failure::Unavailable(format!("{SERVICE} does not start: {e}")))?;
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()));
        Ok(Self { connection, locale })
    }

    /// The backend, such as `apt`, `dnf5` or `zypp`.
    pub async fn backend(&self) -> Option<String> {
        let reply = self
            .connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(PROPERTIES),
                "Get",
                &(INTERFACE, "BackendName"),
            )
            .await
            .ok()?;
        let value: OwnedVariant = reply.body().deserialize().ok()?;
        <&str>::try_from(&value).ok().map(str::to_owned)
    }

    /// The packages of `names` that `filter` finds.
    pub async fn resolve(&self, names: &[&str], filter: Filter) -> Result<Vec<PackageId>, Failure> {
        let report = self
            .transaction(false, "Resolve", &(filter.bits(), names), |_| {})
            .await?
            .result()?;
        Ok(report
            .packages
            .into_iter()
            .map(|(_, id)| id)
            .filter(|id| names.contains(&id.name()))
            .collect())
    }

    /// The repositories the system knows. Some backends, such as Fedora's
    /// dnf5, keep the list they read when PackageKit started; [`refresh`]
    /// reads it again.
    ///
    /// [`refresh`]: Self::refresh
    pub async fn repositories(&self) -> Result<Vec<Repository>, Failure> {
        let report = self
            .transaction(false, "GetRepoList", &(FILTER_NONE,), |_| {})
            .await?
            .result()?;
        Ok(report.repositories)
    }

    /// Reads the repositories' package lists again, as `apt update` does.
    /// Unless `interactive`, PackageKit fails where polkit would ask for a
    /// password. Without `force`, dnf keeps lists it does not consider
    /// expired yet, by default for 48 hours, so a package released since
    /// stays unknown.
    pub async fn refresh(
        &self,
        interactive: bool,
        force: bool,
        progress: impl FnMut(Progress),
    ) -> Result<(), Failure> {
        self.transaction(interactive, "RefreshCache", &(force,), progress)
            .await?
            .result()
            .map(drop)
    }

    /// Installs the packages, if their signatures are trusted.
    pub async fn install(
        &self,
        packages: &[PackageId],
        progress: impl FnMut(Progress),
    ) -> Result<(), Failure> {
        let ids: Vec<&str> = packages.iter().map(PackageId::as_str).collect();
        let _change = CHANGES.lock().await;
        self.transaction(true, "InstallPackages", &(ONLY_TRUSTED, ids), progress)
            .await?
            .result()
            .map(drop)
    }

    /// Removes the packages, and nothing else. A plugin package has no
    /// dependents, but dnf removes the dependencies that only it needed,
    /// which can be the app. A simulation tells first, and then nothing is
    /// removed. The check covers changes made by this process only: a
    /// package manager run elsewhere between the simulation and the removal
    /// can still make the removal take more.
    pub async fn remove(
        &self,
        packages: &[PackageId],
        progress: impl FnMut(Progress),
    ) -> Result<(), Failure> {
        let ids: Vec<&str> = packages.iter().map(PackageId::as_str).collect();
        // Held until the removal is done, so that the simulation still holds.
        let _change = CHANGES.lock().await;
        let simulated = self
            .transaction(
                false,
                "RemovePackages",
                &(SIMULATE, &ids, false, false),
                |_| {},
            )
            .await?
            .result()?;
        let others = also_removed(packages, &simulated.packages);
        if !others.is_empty() {
            return Err(Failure::WouldRemove(others));
        }
        self.transaction(
            true,
            "RemovePackages",
            &(0u64, &ids, false, false),
            progress,
        )
        .await?
        .result()
        .map(drop)
    }

    /// Trusts the repository key that an install asked for. Only for a key
    /// the caller checked, see [`KeyRequest::is_key`].
    pub async fn trust_key(&self, key: &KeyRequest) -> Result<(), Failure> {
        self.transaction(
            true,
            "InstallSignature",
            &(SIG_TYPE_GPG, key.key_id.as_str(), key.package_id.as_str()),
            |_| {},
        )
        .await?
        .result()
        .map(drop)
    }

    /// Runs one transaction: creates it, listens to it, starts `method` and
    /// collects what it reports until it finishes.
    async fn transaction<B>(
        &self,
        interactive: bool,
        method: &str,
        body: &B,
        mut progress: impl FnMut(Progress),
    ) -> Result<Report, Failure>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        let connection = &self.connection;
        let path: OwnedObjectPath = connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(INTERFACE),
                "CreateTransaction",
                &(),
            )
            .await?
            .body()
            .deserialize()?;
        // The service runs now, so it has an owner. Signals carry the
        // owner's unique name, not the well-known one.
        let owner = zbus::fdo::DBusProxy::new(connection)
            .await?
            .get_name_owner(SERVICE.try_into()?)
            .await?;
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(owner.as_str())
            .path(path.as_str())
            .build()?;
        let signals = MessageStream::for_match_rule(rule, connection, None).await?;
        // PackageKit may stop before the transaction finishes, as when it
        // crashes; its signals then never come.
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(BUS)
            .interface(BUS)
            .member("NameOwnerChanged")
            .arg(0, SERVICE)
            .build()?;
        let owners = MessageStream::for_match_rule(rule, connection, None).await?;
        let mut messages = futures_util::stream::select(signals, owners);
        let mut hints = vec![
            format!("interactive={interactive}"),
            "background=false".to_owned(),
        ];
        if let Some(locale) = &self.locale {
            hints.push(format!("locale={locale}"));
        }
        connection
            .call_method(
                Some(SERVICE),
                &path,
                Some(TRANSACTION),
                "SetHints",
                &(hints,),
            )
            .await?;
        connection
            .call_method(Some(SERVICE), &path, Some(TRANSACTION), method, body)
            .await?;
        let mut report = Report::default();
        let mut watched = Watched::default();
        while let Some(message) = messages.next().await {
            let Ok(message) = message else { continue };
            let header = message.header();
            let interface = header.interface().map(|i| i.as_str().to_owned());
            let Some(member) = header.member().map(|m| m.as_str().to_owned()) else {
                continue;
            };
            let body = message.body();
            match (interface.as_deref(), member.as_str()) {
                (Some(TRANSACTION), "Package") => {
                    if let Ok((info, id, _summary)) = body.deserialize::<(u32, String, String)>()
                        && let Some(id) = PackageId::parse(&id)
                    {
                        report.packages.push((info, id));
                    }
                }
                (Some(TRANSACTION), "RepoDetail") => {
                    if let Ok((id, description, enabled)) =
                        body.deserialize::<(String, String, bool)>()
                    {
                        report.repositories.push(Repository {
                            id,
                            description,
                            enabled,
                        });
                    }
                }
                (Some(TRANSACTION), "ErrorCode") => {
                    if let Ok((code, details)) = body.deserialize::<(u32, String)>() {
                        report.error = Some((code, details));
                    }
                }
                (Some(TRANSACTION), "RepoSignatureRequired") => {
                    if let Ok((package_id, repository, _url, _user, key_id, fingerprint, _, _)) =
                        body.deserialize::<(String, String, String, String, String, String, String, u32)>()
                    {
                        report.key = Some(KeyRequest {
                            package_id,
                            repository,
                            key_id,
                            fingerprint,
                        });
                    }
                }
                (Some(TRANSACTION), "Finished") => {
                    if let Ok((exit, _runtime)) = body.deserialize::<(u32, u32)>() {
                        report.exit = Some(exit);
                    }
                    break;
                }
                // The transaction went away without saying how it ended.
                (Some(TRANSACTION), "Destroy") => break,
                (Some(BUS), "NameOwnerChanged") => {
                    if let Ok((_name, old, _new)) = body.deserialize::<(String, String, String)>()
                        && old == owner.as_str()
                    {
                        // What it changed before is unknown.
                        return Err(Failure::Failed(
                            "PackageKit stopped before the transaction finished".to_owned(),
                        ));
                    }
                }
                (Some(PROPERTIES), "PropertiesChanged") => {
                    let Ok((changed_interface, changed, _)) =
                        body.deserialize::<(String, HashMap<String, OwnedVariant>, Vec<String>)>()
                    else {
                        continue;
                    };
                    if changed_interface != TRANSACTION {
                        continue;
                    }
                    let number = |key: &str| changed.get(key).and_then(|v| u32::try_from(v).ok());
                    if let Some(status) = number("Status") {
                        watched.status = status;
                    }
                    if let Some(percentage) = number("Percentage") {
                        watched.percentage =
                            (percentage != PERCENTAGE_UNKNOWN).then_some(percentage);
                    }
                    if changed.contains_key("Status") || changed.contains_key("Percentage") {
                        progress(watched.progress());
                    }
                }
                _ => {}
            }
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_package_ids() {
        let id = PackageId::parse("typewhisper-plugin-groq;0.1.0-1;arm64;typewhisper").unwrap();
        assert_eq!(id.name(), "typewhisper-plugin-groq");
        assert_eq!(id.version(), "0.1.0-1");
        assert_eq!(id.arch(), "arm64");
        assert_eq!(id.data(), "typewhisper");
        let installed =
            PackageId::parse("typewhisper-plugin-groq;0.1.0-1;aarch64;installed:typewhisper")
                .unwrap();
        assert_eq!(installed.data(), "installed:typewhisper");
        assert!(PackageId::parse("typewhisper-plugin-groq;0.1.0").is_none());
        assert!(PackageId::parse(";0.1.0;arm64;").is_none());
    }

    #[test]
    fn finds_the_typewhisper_repository_by_id_or_description() {
        let repo = |id: &str, description: &str, enabled: bool| Repository {
            id: id.into(),
            description: description.into(),
            enabled,
        };
        assert!(has_typewhisper_repository(&[
            repo("fedora", "Fedora 45", true),
            repo("typewhisper", "TypeWhisper", true),
        ]));
        assert!(has_typewhisper_repository(&[repo(
            "/etc/apt/sources.list.d/typewhisper.sources:0",
            "https://packages.typewhisper.com/apt stable/main",
            true
        )]));
        assert!(has_typewhisper_repository(&[repo(
            "deb:1",
            "https://packages.TypeWhisper.com/apt stable/main",
            true
        )]));
        assert!(!has_typewhisper_repository(&[repo(
            "typewhisper",
            "TypeWhisper",
            false
        )]));
        assert!(!has_typewhisper_repository(&[repo(
            "updates",
            "Fedora 45 - Updates",
            true
        )]));
    }

    #[test]
    fn tells_where_a_transaction_is() {
        let watched = |status, percentage| Watched { status, percentage }.progress();
        assert_eq!(
            watched(STATUS_WAITING_FOR_AUTH, Some(0)),
            Progress::Authorizing
        );
        assert_eq!(watched(STATUS_WAITING_FOR_LOCK, None), Progress::Waiting);
        assert_eq!(watched(STATUS_WAIT, None), Progress::Waiting);
        // Downloading at 40 percent.
        assert_eq!(watched(8, Some(40)), Progress::Working(Some(0.4)));
        assert_eq!(watched(9, None), Progress::Working(None));
        assert_eq!(watched(9, Some(250)), Progress::Working(None));
    }

    #[test]
    fn sorts_errors_into_the_kinds_the_app_names() {
        assert_eq!(failure(48, "x".into()), Failure::NotAuthorized);
        assert_eq!(failure(26, "x".into()), Failure::Busy);
        assert_eq!(failure(67, "x".into()), Failure::Busy);
        assert_eq!(failure(8, "x".into()), Failure::NotFound);
        assert_eq!(failure(17, "x".into()), Failure::Cancelled);
        assert_eq!(
            failure(2, "offline".into()),
            Failure::Network("offline".into())
        );
        assert_eq!(
            failure(31, "unsigned".into()),
            Failure::Failed("unsigned".into())
        );
    }

    #[test]
    fn a_finished_transaction_succeeds_or_says_why_not() {
        let report = |exit, error: Option<(u32, &str)>, key: bool| Report {
            exit,
            error: error.map(|(code, text)| (code, text.to_owned())),
            key: key.then(|| KeyRequest {
                package_id: "p;1;aarch64;typewhisper".into(),
                repository: "typewhisper".into(),
                key_id: "B2FC73865BAEE879".into(),
                fingerprint: String::new(),
            }),
            ..Report::default()
        };
        assert!(report(Some(EXIT_SUCCESS), None, false).result().is_ok());
        assert_eq!(
            report(Some(2), Some((48, "no")), false)
                .result()
                .unwrap_err(),
            Failure::NotAuthorized
        );
        assert_eq!(
            report(Some(EXIT_CANCELLED), None, false)
                .result()
                .unwrap_err(),
            Failure::Cancelled
        );
        assert!(matches!(
            report(Some(EXIT_KEY_REQUIRED), Some((31, "key")), true).result(),
            Err(Failure::KeyRequired(_))
        ));
        assert!(matches!(
            report(None, None, false).result(),
            Err(Failure::Failed(_))
        ));
    }

    #[test]
    fn names_what_a_removal_would_take_along() {
        let id = |text: &str| PackageId::parse(text).unwrap();
        let groq = id("typewhisper-plugin-groq;0.1.0-1;aarch64;installed:typewhisper");
        let app = id("typewhisper;0.1.0-1;aarch64;installed:typewhisper");
        // PkInfoEnum REMOVING is 13.
        assert!(also_removed(std::slice::from_ref(&groq), &[(13, groq.clone())]).is_empty());
        assert_eq!(
            also_removed(
                std::slice::from_ref(&groq),
                &[(13, groq.clone()), (13, app.clone()), (13, app)]
            ),
            ["typewhisper"]
        );
    }

    #[test]
    fn recognises_a_key_only_by_its_full_fingerprint() {
        let fingerprint = "9C82 972F 21B6 E2AC E6D5  3A3D B2FC 7386 5BAE E879";
        let key = |key_id: &str, fingerprint: &str| KeyRequest {
            package_id: String::new(),
            repository: String::new(),
            key_id: key_id.into(),
            fingerprint: fingerprint.into(),
        };
        assert!(key("", "9c82972f21b6e2ace6d53a3db2fc73865baee879").is_key(fingerprint));
        assert!(key("9C82972F21B6E2ACE6D53A3DB2FC73865BAEE879", "").is_key(fingerprint));
        assert!(
            key(
                "B2FC73865BAEE879",
                "9C82972F21B6E2ACE6D53A3DB2FC73865BAEE879"
            )
            .is_key(fingerprint)
        );
        // A short ID can belong to any key.
        assert!(!key("B2FC73865BAEE879", "").is_key(fingerprint));
        assert!(!key("5BAEE879", "").is_key(fingerprint));
        assert!(!key("", "1C82972F21B6E2ACE6D53A3DB2FC73865BAEE879").is_key(fingerprint));
        assert!(!key("", "").is_key(fingerprint));
        assert!(!key("", "").is_key(""));
    }
}
