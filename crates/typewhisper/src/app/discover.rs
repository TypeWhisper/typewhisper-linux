//! Discover Plugins: loads the catalog when the page opens, shows what each
//! plugin offers here, and counts the installed plugins' updates in the
//! sidebar and on their pages, as on macOS.
//!
//! The Flatpak downloads plugins into its data folder, see `installer`. A
//! build without the Cargo feature `plugin-downloads`, as for Flathub,
//! offers the Flatpak add-ons instead: "Install…" opens GNOME Software or
//! Discover on the add-on, "Copy Command" gives the `flatpak` command.
//! Flatpak mounts add-ons when a sandbox starts, so the page asks a new
//! sandbox which add-ons it would have whenever the window comes back, and
//! offers to restart in one. Native installs get the plugins' packages
//! through PackageKit from TypeWhisper's repository, see `packages`; without
//! PackageKit, or on Arch Linux, the rows show the package manager's command.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use tw_platform::i18n::{self, n_, tr, tr_with};
use tw_platform::packagekit::{Failure, PackageKit, has_typewhisper_repository};
use tw_plugin_catalog::{
    Catalog, Entry, Host, Installation, Locality, Route, SystemFacts, Version,
};
use tw_plugin_host::Origin;

use super::{App, Phase, installer, packages};
use crate::catalog::{self, Cache, LoadError, Loaded, Offer, Row};
use crate::pages::discover::{Action, Banner, BannerButton};
use crate::pages::plugin::PackageRemoval;
use crate::pages::plugin::{Update, UpdateOffer};
use crate::restart;
use crate::sandbox::{self, SoftwareCenter, software_center};
use crate::window::{self, Mark};

/// The page loads the catalog again when it opens after this long.
const FRESH_FOR: Duration = Duration::from_secs(5 * 60);
/// After a failure, sooner, but not each time the page opens.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// Coming back to the window asks a new sandbox again after this long.
const PROBE_PAUSE: Duration = Duration::from_secs(2);
/// Brand icons are small pictures.
const MOST_ICON_BYTES: u64 = 512 * 1024;

pub(super) struct Discover {
    host: Host,
    url: String,
    cache: Option<Cache>,
    catalog: Option<Catalog>,
    /// The catalog is the cached copy from then, as the server failed.
    stale: Option<SystemTime>,
    /// When the server last gave the catalog.
    fetched_at: Option<SystemTime>,
    /// Why there is no catalog.
    error: Option<LoadError>,
    loading: bool,
    loaded_at: Option<Instant>,
    /// Add-ons a new sandbox has and this one does not.
    new_addons: BTreeSet<String>,
    probing: bool,
    probed_at: Option<Instant>,
    /// The plugin's page to open once the plugins' pages exist.
    pending_page: PendingPage,
    icons: Icons,
    /// A restart is starting the new sandbox.
    restarting: bool,
    /// The catalog's newer versions of installed plugins, for their pages.
    updates: HashMap<String, Update>,
    /// Whether PackageKit installs packages here, for a native install.
    package_kit: PackageKitState,
    checking_package_kit: bool,
    package_kit_checked_at: Option<Instant>,
    /// The next check reads the package lists again if TypeWhisper's
    /// repository is missing: once after the app starts and after the setup
    /// commands were shown.
    reread_repositories: bool,
}

/// What a native install knows about PackageKit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum PackageKitState {
    /// Not asked yet, or not a native install.
    #[default]
    Unknown,
    /// Not on this system: the rows show the commands.
    Missing,
    /// PackageKit installs packages; `repository` tells whether TypeWhisper's
    /// repository is set up and on.
    Ready { repository: bool },
}

impl Discover {
    pub(super) fn new() -> Self {
        // A Flathub build switches the downloads off and takes the add-ons.
        let downloads = cfg!(feature = "plugin-downloads");
        let installation = Installation::detect(&SystemFacts::read(downloads));
        let host = Host {
            version: host_version(env!("CARGO_PKG_VERSION")),
            protocol_version: tw_plugin_protocol::PROTOCOL_VERSION,
            architecture: tw_plugin_catalog::current_architecture().to_owned(),
            installation,
        };
        let cache = Cache::open()
            .inspect_err(|error| eprintln!("typewhisper: plugin catalog cache: {error}"))
            .ok();
        Self {
            host,
            url: catalog::url(),
            cache,
            catalog: None,
            stale: None,
            fetched_at: None,
            error: None,
            loading: false,
            loaded_at: None,
            new_addons: BTreeSet::new(),
            probing: false,
            probed_at: None,
            pending_page: PendingPage::default(),
            icons: Icons::default(),
            restarting: false,
            updates: HashMap::new(),
            package_kit: PackageKitState::Unknown,
            checking_package_kit: false,
            package_kit_checked_at: None,
            reread_repositories: true,
        }
    }
}

/// The app's version as the catalog compares it: the numbers before a
/// suffix such as `-rc.1` or `+build.5`, which the catalog's versions do
/// not have. A version without such numbers counts as the lowest, so the
/// page offers no plugin that asks for a newer app than this may be.
fn host_version(text: &str) -> Version {
    let numbers = text.split(['-', '+']).next().unwrap_or(text);
    Version::parse(numbers).unwrap_or_else(|error| {
        eprintln!("typewhisper: the app's version: {error}");
        Version::parse("0").expect("0 is a catalog version")
    })
}

/// Where the catalog comes from.
#[cfg(feature = "plugin-downloads")]
pub(super) fn url(app: &App) -> String {
    app.discover.borrow().url.clone()
}

/// Which brand icons the page asked for. One that failed is asked again
/// once the catalog loaded from the server again, not at every refresh.
#[derive(Default)]
struct Icons {
    asked: BTreeSet<String>,
    failed: BTreeSet<String>,
}

impl Icons {
    /// The addresses among `urls` not asked for yet, which count as asked
    /// from now on.
    fn take_new(&mut self, urls: impl IntoIterator<Item = String>) -> Vec<String> {
        urls.into_iter()
            .filter(|url| self.asked.insert(url.clone()))
            .collect()
    }

    fn failed(&mut self, url: &str) {
        self.failed.insert(url.to_owned());
    }

    /// The server answers again, so the failed icons may load now.
    fn retry_failed(&mut self) {
        for url in std::mem::take(&mut self.failed) {
            self.asked.remove(&url);
        }
    }
}

/// A restart is starting the new sandbox; the app quits once it has.
pub(super) fn restarting(app: &App) -> bool {
    app.discover.borrow().restarting
}

/// A restart would end a dictation, the delivery of its text or a
/// transcription from Recovery.
fn may_restart(phase: Phase, busy: bool, recovering: bool) -> bool {
    phase == Phase::Idle && !busy && !recovering
}

pub(super) fn start(app: &Rc<App>, restart_page: Option<&str>) {
    let page = &app.ui.discover;
    page.connect_action(glib::clone!(
        #[weak]
        app,
        move |action| act(&app, action)
    ));
    page.connect_banner_button(glib::clone!(
        #[weak]
        app,
        move |button| match button {
            BannerButton::Retry => load(&app),
            BannerButton::SetUp => show_setup(&app),
        }
    ));
    page.retry.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| load(&app)
    ));
    app.ui.window.window.connect_is_active_notify(glib::clone!(
        #[weak]
        app,
        move |window| {
            if window.is_active() && app.ui.window.showing(window::DISCOVER_PLUGINS) {
                probe(&app);
                check_package_kit(&app);
            }
        }
    ));
    // The plugins' pages need to know how a package is removed.
    check_package_kit(app);
    // A plugin's page is there once the plugins are found, unless the user
    // picks another page meanwhile.
    if let Some(page) = restart_page.filter(|page| window::plugin_of(page).is_some()) {
        show_plugin_page(app, page);
    }
    app.ui.window.connect_picked(glib::clone!(
        #[weak]
        app,
        move |_| forget_pending_page(&app)
    ));
    // The copy is enough for the sidebar's updates; the server is asked
    // when the page opens.
    let (url, cache) = {
        let discover = app.discover.borrow();
        (
            discover.url.clone(),
            discover.cache.as_ref().map(|c| c.dir()),
        )
    };
    glib::spawn_future_local(glib::clone!(
        #[weak]
        app,
        async move {
            let cached = gio::spawn_blocking(move || {
                let cache = cache.map(Cache::at);
                catalog::load_cached(&url, cache.as_ref())
            })
            .await
            .ok()
            .flatten();
            let mut discover = app.discover.borrow_mut();
            if discover.catalog.is_none()
                && let Some(catalog) = cached
            {
                discover.catalog = Some(catalog);
                drop(discover);
                refresh(&app);
            }
        }
    ));
}

/// Discover Plugins opened. It asks the server again after a while, and
/// sooner after a failure; Retry asks at once.
pub(super) fn shown(app: &Rc<App>) {
    let due = {
        let discover = app.discover.borrow();
        let failed = discover.stale.is_some() || discover.error.is_some();
        let wait = if failed { RETRY_AFTER } else { FRESH_FOR };
        !discover.loading && discover.loaded_at.is_none_or(|at| at.elapsed() > wait)
    };
    if due {
        load(app);
    } else {
        refresh(app);
    }
    probe(app);
    check_package_kit(app);
}

/// Asks PackageKit whether it is there and whether TypeWhisper's repository
/// is set up, for a native install. The answer can change while the app
/// runs, as when the user sets up the repository in a terminal, so the page
/// asks again when it opens or the window comes back, after a pause.
fn check_package_kit(app: &Rc<App>) {
    let reread = {
        let mut discover = app.discover.borrow_mut();
        let native = matches!(discover.host.installation, Installation::Native(_));
        let rested = discover
            .package_kit_checked_at
            .is_none_or(|at| at.elapsed() > PROBE_PAUSE);
        if !native || discover.checking_package_kit || !rested {
            return;
        }
        discover.checking_package_kit = true;
        discover.reread_repositories
    };
    glib::spawn_future_local(glib::clone!(
        #[weak]
        app,
        async move {
            let (state, error) = match PackageKit::connect().await {
                Ok(kit) => match typewhisper_repository(&kit, reread).await {
                    Ok((repository, reread)) => {
                        if reread {
                            app.discover.borrow_mut().reread_repositories = false;
                        }
                        (PackageKitState::Ready { repository }, None)
                    }
                    Err(error) => (
                        PackageKitState::Ready { repository: true },
                        Some(format!("reading the package repositories: {error}")),
                    ),
                },
                Err(error) => (PackageKitState::Missing, Some(error.to_string())),
            };
            let changed = {
                let mut discover = app.discover.borrow_mut();
                discover.checking_package_kit = false;
                discover.package_kit_checked_at = Some(Instant::now());
                std::mem::replace(&mut discover.package_kit, state) != state
            };
            // Each check asks again; the log has the error once.
            if changed {
                if let Some(error) = error {
                    eprintln!("typewhisper: {error}");
                }
                refresh(&app);
            }
        }
    ));
}

/// Whether TypeWhisper's repository is set up and on, and whether the
/// package lists were read again for it. PackageKit may still know only the
/// repositories from when it started, so with `reread` a missing repository
/// makes it read them again, without asking for a password.
async fn typewhisper_repository(kit: &PackageKit, reread: bool) -> Result<(bool, bool), Failure> {
    if has_typewhisper_repository(&kit.repositories().await?) {
        return Ok((true, false));
    }
    if !reread {
        return Ok((false, false));
    }
    if let Err(error) = kit.refresh(false, false, |_| {}).await {
        eprintln!("typewhisper: reading the package lists: {error}");
    }
    Ok((has_typewhisper_repository(&kit.repositories().await?), true))
}

/// The plugins are found and have their pages.
pub(super) fn plugins_found(app: &Rc<App>) {
    refresh(app);
    let page = app.discover.borrow_mut().pending_page.found();
    if let Some(page) = page {
        show_plugin_page(app, &page);
    }
}

/// Opens the plugin's page `page`, or Discover Plugins when there is no such
/// plugin. Before the plugins are found, the page opens once they are.
pub(super) fn show_plugin_page(app: &Rc<App>, page: &str) {
    let exists = app.ui.window.has_page(page);
    let shown = app.discover.borrow_mut().pending_page.request(page, exists);
    if let Some(shown) = shown {
        app.ui.window.show(&shown);
    }
}

/// Another page was asked for, and a plugin's page no longer opens once the
/// plugins are found.
pub(super) fn forget_pending_page(app: &App) {
    app.discover.borrow_mut().pending_page.forget();
}

/// A plugin's page asked for before the plugins were found, after a restart
/// or with `--page`.
#[derive(Debug, Default)]
struct PendingPage {
    page: Option<String>,
    /// The plugins were found, and have their pages.
    found: bool,
}

impl PendingPage {
    /// The page that a request for the plugin's page `page` shows: the page
    /// if it `exists`, Discover Plugins once the plugins are found without
    /// it, and none before, when the page waits for the plugins. A request
    /// takes the place of a page that waits.
    fn request(&mut self, page: &str, exists: bool) -> Option<String> {
        self.page = None;
        if exists {
            Some(page.to_owned())
        } else if self.found {
            Some(window::DISCOVER_PLUGINS.to_owned())
        } else {
            self.page = Some(page.to_owned());
            None
        }
    }

    /// The plugins are found: the page that waits for them, if any.
    fn found(&mut self) -> Option<String> {
        self.found = true;
        self.page.take()
    }

    fn forget(&mut self) {
        self.page = None;
    }
}

/// Asks the server for the catalog; the page shows the copy meanwhile.
fn load(app: &Rc<App>) {
    let (url, cache) = {
        let mut discover = app.discover.borrow_mut();
        if discover.loading {
            return;
        }
        discover.loading = true;
        (
            discover.url.clone(),
            discover.cache.as_ref().map(|c| c.dir()),
        )
    };
    if app.discover.borrow().catalog.is_none() {
        app.ui.discover.show_loading();
    }
    glib::spawn_future_local(glib::clone!(
        #[weak]
        app,
        async move {
            let loaded = gio::spawn_blocking(move || {
                let cache = cache.map(Cache::at);
                catalog::load(&url, cache.as_ref())
            })
            .await
            .unwrap_or_else(|_| Loaded::Failed(LoadError::Network("the loader crashed".into())));
            loaded_catalog(&app, loaded);
        }
    ));
}

fn loaded_catalog(app: &Rc<App>, loaded: Loaded) {
    {
        let mut discover = app.discover.borrow_mut();
        discover.loading = false;
        discover.loaded_at = Some(Instant::now());
        let (catalog, stale, error) = match loaded {
            Loaded::Fresh(catalog) => {
                discover.icons.retry_failed();
                discover.fetched_at = Some(SystemTime::now());
                (Some(catalog), None, None)
            }
            Loaded::Cached {
                catalog,
                fetched,
                error,
            } => {
                log_failure(&discover.url, &error);
                (Some(catalog), Some(fetched), None)
            }
            Loaded::Failed(error) => {
                log_failure(&discover.url, &error);
                (None, None, Some(error))
            }
        };
        if let Some(catalog) = &catalog {
            for rejected in &catalog.rejected {
                eprintln!("typewhisper: plugin catalog leaves out {rejected}");
            }
        }
        // A failure without a copy keeps a catalog shown before, such as
        // the fixture read at startup.
        if catalog.is_some() || discover.catalog.is_none() {
            discover.catalog = catalog;
            discover.stale = stale;
            discover.error = error;
        } else if error.is_some() {
            let now = SystemTime::now();
            discover.stale = Some(kept_since(discover.stale, discover.fetched_at, now));
        }
    }
    refresh(app);
    probe(app);
}

/// The date of the catalog that stays after a failure without a copy: that
/// of the copy if it is one, else when the server last gave it. A catalog
/// read at startup has no date, so it counts from `now`.
fn kept_since(
    stale: Option<SystemTime>,
    fetched_at: Option<SystemTime>,
    now: SystemTime,
) -> SystemTime {
    stale.or(fetched_at).unwrap_or(now)
}

/// One line per attempt.
fn log_failure(url: &str, error: &LoadError) {
    eprintln!("typewhisper: plugin catalog {url}: {error}");
}

fn error_text(error: &LoadError) -> String {
    match error {
        LoadError::Address => tr("The catalog's address must start with https:// or file://."),
        LoadError::Status(status) => tr_with(
            "The server answered with error {status}.",
            &[("status", &status.to_string())],
        ),
        LoadError::Network(message) | LoadError::File(message) => message.clone(),
        LoadError::Feed(message) => {
            tr_with("The catalog is damaged: {error}", &[("error", message)])
        }
    }
}

/// The installed plugins and their versions.
fn installed(app: &App) -> HashMap<String, Option<Version>> {
    app.state
        .borrow()
        .plugins
        .iter()
        .map(|plugin| {
            (
                plugin.manifest.id.clone(),
                Version::parse(&plugin.manifest.version).ok(),
            )
        })
        .collect()
}

/// Shows the catalog as it is now, on the page and in the sidebar.
pub(super) fn refresh(app: &Rc<App>) {
    let installed = installed(app);
    let discover = app.discover.borrow();
    let page = &app.ui.discover;
    let Some(catalog) = &discover.catalog else {
        mark_updates(app, &[]);
        if let Some(error) = &discover.error {
            page.show_error(&error_text(error));
        }
        return;
    };
    let context = catalog::Context {
        host: &discover.host,
        installed: &installed,
        new_addons: &discover.new_addons,
        user_installation: sandbox::user_installation(),
        package_kit: matches!(discover.package_kit, PackageKitState::Ready { .. }),
    };
    let rows = managed_rows(app, catalog::rows(catalog, &context));
    // A plugin of a development folder is the developer's to update.
    let updatable: HashMap<String, Option<Version>> = app
        .state
        .borrow()
        .plugins
        .iter()
        .filter(|plugin| plugin.origin != Origin::Development)
        .map(|plugin| {
            (
                plugin.manifest.id.clone(),
                installed[&plugin.manifest.id].clone(),
            )
        })
        .collect();
    let updates = catalog::updates(catalog, &discover.host, &updatable);
    let counts = catalog::counts(&rows, installed.len(), updates.len());
    let offers = update_offers(app, catalog, &discover.host, &updates);
    let banner = banner(&discover);
    let package_form = package_form(&discover.host.installation);
    let icons: Vec<String> = rows
        .iter()
        .filter_map(|row| row.entry.icon_url.clone())
        .collect();
    drop(discover);
    app.discover.borrow_mut().updates = offers;
    page.show_rows(rows, &counts, &i18n::message_languages(), &package_form);
    page.show_banner(banner.as_ref());
    mark_updates(app, &updates);
    show_jobs(app);
    // Only the page needs them, so the app asks the web for nothing before.
    if app.ui.window.showing(window::DISCOVER_PLUGINS) {
        load_icons(app, icons);
    }
}

/// The rows as the managed settings allow them: a plugin they refuse, or
/// any plugin while they refuse plugin downloads, says why in place of its
/// offer.
fn managed_rows(app: &App, rows: Vec<Row>) -> Vec<Row> {
    rows.into_iter()
        .map(|mut row| {
            if row.offer.is_available()
                && row.offer != Offer::Restart
                && let Some(refusal) = refusal(app, &row.entry)
            {
                row.offer = Offer::Refused(refusal.text());
            }
            row
        })
        .collect()
}

/// Why the managed settings do not let the user install this plugin.
fn refusal(app: &App, entry: &Entry) -> Option<crate::managed::Refusal> {
    let restrictions = app.restrictions();
    let locality = match entry.locality {
        Locality::Local => "local",
        Locality::Cloud => "cloud",
        Locality::Configurable => "configurable",
    };
    restrictions
        .plugin(&entry.id, locality, &entry.categories)
        .or_else(|| restrictions.plugin_downloads())
}

/// How each newer version reaches its plugin, by where the plugin comes
/// from: a plugin from the catalog downloads it, if this build downloads; an
/// add-on gets it with the software updates, a package with the system's.
/// While the managed settings refuse plugin downloads, only the updates
/// that come with the system's remain.
fn update_offers(
    app: &App,
    catalog: &Catalog,
    host: &Host,
    updates: &[(String, Version)],
) -> HashMap<String, Update> {
    let state = app.state.borrow();
    let refused = app.restrictions().plugin_downloads().is_some();
    updates
        .iter()
        .filter_map(|(id, version)| {
            let plugin = state.plugins.iter().find(|p| &p.manifest.id == id)?;
            let route = catalog.get(id)?.route(host).ok()?;
            let offer = update_offer(plugin.origin, &route)?;
            if refused && !matches!(offer, UpdateOffer::Software | UpdateOffer::System) {
                return None;
            }
            let update = Update {
                version: catalog::short_version(version),
                offer,
            };
            Some((id.clone(), update))
        })
        .collect()
}

/// How the newer version reaches a plugin from where it comes from and the
/// way this installation gets the catalog's plugins. A copy in the user's
/// plugin folder is only downloaded again where the app downloads; where
/// the plugin comes as an add-on or a package, that one takes over, as the
/// higher version wins.
fn update_offer(origin: Origin, route: &Route) -> Option<UpdateOffer> {
    Some(match (origin, route) {
        (Origin::Development, _) => return None,
        (Origin::AddOn, _) => UpdateOffer::Software,
        (Origin::Package, _) => UpdateOffer::System,
        (Origin::Catalog, Route::Download(_)) => UpdateOffer::Download,
        (Origin::Catalog, Route::FlatpakAddon { .. }) => UpdateOffer::AddOn,
        (Origin::Catalog, Route::Package { .. } | Route::Aur { .. }) => UpdateOffer::Command,
    })
}

/// Shows the downloads that run or failed in their rows and on the
/// plugins' pages, and the plugins that are about to be removed.
pub(super) fn show_jobs(app: &App) {
    let jobs = installer::jobs(app);
    app.ui.discover.show_jobs(&jobs);
    let discover = app.discover.borrow();
    for page in app.plugin_pages.borrow().iter() {
        page.show_update(discover.updates.get(&page.id), jobs.get(&page.id).copied());
        page.show_busy(installer::busy(app, &page.id));
        page.show_package_removal(package_removal(&discover, &page.id));
    }
}

/// How the page of the plugin `id` removes its package, once the catalog
/// names the package: through PackageKit, or with a command.
fn package_removal(discover: &Discover, id: &str) -> PackageRemoval {
    let package = discover
        .catalog
        .as_ref()
        .and_then(|catalog| catalog.get(id))
        .and_then(|entry| entry.package.as_ref());
    let Some(package) = package else {
        return PackageRemoval::Unknown;
    };
    match discover.package_kit {
        PackageKitState::Ready { .. } => PackageRemoval::PackageKit,
        _ if discover
            .host
            .installation
            .remove_command(&package.name)
            .is_some() =>
        {
            PackageRemoval::Command
        }
        _ => PackageRemoval::Unknown,
    }
}

/// The count on Discover Plugins and an arrow at each plugin with an update.
fn mark_updates(app: &App, updates: &[(String, Version)]) {
    let window = &app.ui.window;
    let note = match updates.len() {
        0 => None,
        1 => Some(tr("1 update")),
        n => Some(tr_with("{count} updates", &[("count", &n.to_string())])),
    };
    let mark = match updates.len() {
        0 => Mark::None,
        n => Mark::Count(n),
    };
    window.mark(window::DISCOVER_PLUGINS, mark, note.as_deref());
    for plugin in app.state.borrow().plugins.iter() {
        let id = &plugin.manifest.id;
        let update = updates.iter().find(|(updated, _)| updated == id);
        match update {
            Some((_, version)) => {
                let note = tr_with(
                    "Version {version} is available.",
                    &[("version", &version.to_string())],
                );
                window.mark(&window::plugin_page(id), Mark::Update, Some(&note));
            }
            None => window.mark(&window::plugin_page(id), Mark::None, None),
        }
    }
}

/// At most one note above the list: an old copy first, as it has Retry.
fn banner(discover: &Discover) -> Option<Banner> {
    if let Some(fetched) = discover.stale {
        return Some(Banner {
            text: tr_with(
                "Showing the plugin list from {date}. TypeWhisper could not reach the catalog.",
                &[("date", &date(fetched))],
            ),
            button: Some(BannerButton::Retry),
        });
    }
    if let (Installation::Native(_), PackageKitState::Ready { repository: false }) =
        (&discover.host.installation, discover.package_kit)
    {
        return Some(Banner {
            text: tr(
                "Plugins come from TypeWhisper's package repository, which is not set up on this computer.",
            ),
            button: Some(BannerButton::SetUp),
        });
    }
    let text = match discover.host.installation {
        Installation::FlatpakAddons => Some(match software_center() {
            SoftwareCenter::GnomeSoftware => {
                tr("Plugins install through GNOME Software and update with TypeWhisper.")
            }
            SoftwareCenter::Discover => {
                tr("Plugins install through Discover and update with TypeWhisper.")
            }
            SoftwareCenter::Either => tr(
                "Plugins install through GNOME Software or Discover and update with TypeWhisper.",
            ),
        }),
        // PackageKit installs them from the rows, once it answered.
        Installation::Native(_) => match discover.package_kit {
            PackageKitState::Missing => Some(tr("Install plugins with your package manager.")),
            PackageKitState::Unknown | PackageKitState::Ready { .. } => None,
        },
        Installation::ArchLinux => Some(tr("On Arch Linux, plugins come from the AUR.")),
        Installation::Unsupported => {
            Some(tr("TypeWhisper has no plugin packages for this system."))
        }
        Installation::FlatpakDownloads { .. } => None,
    };
    text.map(|text| Banner { text, button: None })
}

/// What a row without a build for this installation says.
fn package_form(installation: &Installation) -> String {
    match installation {
        Installation::FlatpakDownloads { .. } | Installation::FlatpakAddons => {
            tr("Not available as Flatpak")
        }
        Installation::ArchLinux => tr("Not available in the AUR"),
        Installation::Native(_) | Installation::Unsupported => tr("Not available as a package"),
    }
}

/// The date of the copy, in the app's language.
fn date(time: SystemTime) -> String {
    let seconds = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    glib::DateTime::from_unix_local(seconds)
        .and_then(|date| date.format(&tr(DATE_FORMAT)))
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

/// A date such as "Nov 28, 2026", in GLib's format; translations keep the
/// month a number where GLib would name it in the system's language.
const DATE_FORMAT: &str = n_("%b %-d, %Y");

fn act(app: &Rc<App>, action: Action) {
    // The page offers none of these for a refused plugin; the managed
    // settings may have changed since it showed.
    if let Action::Install(row)
    | Action::Download(row)
    | Action::InstallPackage(row)
    | Action::CopyCommand(row) = &action
        && let Some(refusal) = refusal(app, &row.entry)
    {
        app.notice(&refusal.text());
        refresh(app);
        return;
    }
    match action {
        Action::Install(row) => open_in_software(app, &row),
        Action::Download(row) => download(app, &row.entry),
        Action::InstallPackage(row) => install_package(app, &row),
        Action::Cancel(row) => installer::cancel(app, &row.entry.id),
        Action::CopyCommand(row) => {
            if let Some(command) = command(&row) {
                show_command(
                    app,
                    &tr_with("Install {plugin}", &[("plugin", &row.entry.name)]),
                    &command,
                    &tr("Run this in a terminal, then restart TypeWhisper."),
                );
            }
        }
        Action::Restart(row) => restart_with_addon(app, &row),
        Action::Details(url) => open_uri(app, &url, |_| {}),
    }
}

/// Installs a plugin's package from its row, or, without TypeWhisper's
/// repository, tells how to set it up first.
fn install_package(app: &Rc<App>, row: &Row) {
    let Offer::Package { name } = &row.offer else {
        return;
    };
    let repository = !matches!(
        app.discover.borrow().package_kit,
        PackageKitState::Ready { repository: false }
    );
    if repository {
        packages::install(app, &row.entry.id, &row.entry.name, name);
    } else {
        show_setup(app);
    }
}

/// Shows the commands that set up TypeWhisper's package repository.
fn show_setup(app: &Rc<App>) {
    let Installation::Native(manager) = app.discover.borrow().host.installation else {
        return;
    };
    // Once the commands ran, the window comes back and the next check
    // finds the repository.
    app.discover.borrow_mut().reread_repositories = true;
    show_command(
        app,
        &tr("Set Up TypeWhisper's Repository"),
        &manager.setup_commands().join("\n"),
        &tr(
            "Run these commands in a terminal. Plugins then install from here and update with your system.",
        ),
    );
}

/// Uninstalls a plugin's package from its page, through PackageKit, with
/// `data` also its models, settings and API key.
pub(super) fn uninstall_package(
    app: &Rc<App>,
    plugin: &tw_plugin_host::InstalledPlugin,
    data: bool,
) {
    let package = {
        let discover = app.discover.borrow();
        discover
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.get(&plugin.manifest.id))
            .and_then(|entry| entry.package.as_ref())
            .map(|package| package.name.clone())
    };
    if let Some(package) = package {
        packages::uninstall(app, plugin, &package, data);
    }
}

/// Whether PackageKit removes a plugin's package from its page.
pub(super) fn removes_packages(app: &App) -> bool {
    matches!(
        app.discover.borrow().package_kit,
        PackageKitState::Ready { .. }
    )
}

fn command(row: &Row) -> Option<String> {
    match &row.offer {
        Offer::AddOn { command, .. } | Offer::Command(command) => Some(command.clone()),
        _ => None,
    }
}

fn open_uri(app: &App, uri: &str, done: impl FnOnce(Result<(), glib::Error>) + 'static) {
    gtk::UriLauncher::new(uri).launch(Some(&app.ui.window.window), gio::Cancellable::NONE, done);
}

/// Downloads a plugin from its row: the route this installation takes for
/// it, which the row offered.
fn download(app: &Rc<App>, entry: &tw_plugin_catalog::Entry) {
    let route = entry.route(&app.discover.borrow().host);
    match route {
        #[cfg(feature = "plugin-downloads")]
        Ok(Route::Download(download)) => installer::install(app, entry, &download, false),
        route => eprintln!("typewhisper: {} has no download here: {route:?}", entry.id),
    }
}

/// Updates an installed plugin from the catalog, from its page.
pub(super) fn update(app: &Rc<App>, id: &str) {
    let entry = app
        .discover
        .borrow()
        .catalog
        .as_ref()
        .and_then(|catalog| catalog.get(id).cloned());
    let Some(entry) = entry else {
        return;
    };
    if let Some(refusal) = app.restrictions().plugin_downloads() {
        app.notice(&refusal.text());
        refresh(app);
        return;
    }
    let route = entry.route(&app.discover.borrow().host);
    match route {
        #[cfg(feature = "plugin-downloads")]
        Ok(Route::Download(download)) => installer::install(app, &entry, &download, true),
        route => eprintln!("typewhisper: {id} has no download here: {route:?}"),
    }
}

/// What the software center is opened for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Install,
    Update,
    Remove,
}

/// Opens an installed plugin's add-on in GNOME Software or Discover, from
/// its page, to update or remove it.
pub(super) fn open_software(
    app: &Rc<App>,
    plugin: &tw_plugin_host::InstalledPlugin,
    purpose: Purpose,
) {
    let extension = sandbox::addon_of(&plugin.dir).or_else(|| {
        let discover = app.discover.borrow();
        let entry = discover.catalog.as_ref()?.get(&plugin.manifest.id)?;
        entry.flatpak.as_ref()?.extension.clone()
    });
    let Some(extension) = extension else {
        return;
    };
    // A copy in the user's plugin folder gets the newer version by
    // installing the add-on.
    let purpose = if purpose == Purpose::Update && sandbox::addon_of(&plugin.dir).is_none() {
        Purpose::Install
    } else {
        purpose
    };
    let verb = match purpose {
        Purpose::Install => "install",
        Purpose::Update => "update",
        Purpose::Remove => "uninstall",
    };
    let user = if sandbox::user_installation() {
        "--user "
    } else {
        ""
    };
    let command = format!("flatpak {verb} {user}{extension}");
    open_addon(
        app,
        &extension,
        &plugin.manifest.name,
        Some(command),
        purpose,
    );
}

/// Shows the command that installs the newer version of a plugin whose copy
/// in the user's plugin folder the package manager does not update, from
/// its page. The package's higher version then takes over.
pub(super) fn show_update_command(app: &Rc<App>, plugin: &tw_plugin_host::InstalledPlugin) {
    let command = {
        let discover = app.discover.borrow();
        discover
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.get(&plugin.manifest.id))
            .and_then(|entry| entry.route(&discover.host).ok())
            .and_then(|route| route.command())
    };
    if let Some(command) = command {
        show_command(
            app,
            &tr_with("Update {plugin}", &[("plugin", &plugin.manifest.name)]),
            &command,
            &tr("Run this in a terminal, then restart TypeWhisper."),
        );
    }
}

/// Shows the command that removes a plugin's system package, from its page.
pub(super) fn show_remove_command(app: &Rc<App>, plugin: &tw_plugin_host::InstalledPlugin) {
    let command = {
        let discover = app.discover.borrow();
        discover
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.get(&plugin.manifest.id))
            .and_then(|entry| entry.package.as_ref())
            .and_then(|package| discover.host.installation.remove_command(&package.name))
    };
    if let Some(command) = command {
        show_command(
            app,
            &tr_with("Uninstall {plugin}", &[("plugin", &plugin.manifest.name)]),
            &command,
            &tr("Run this in a terminal, then restart TypeWhisper."),
        );
    }
}

/// Opens the add-on in the software center through the OpenURI portal.
fn open_in_software(app: &Rc<App>, row: &Row) {
    let Offer::AddOn { extension, .. } = &row.offer else {
        return;
    };
    open_addon(
        app,
        extension,
        &row.entry.name,
        command(row),
        Purpose::Install,
    );
}

/// Opens the add-on `extension` in the software center through the OpenURI
/// portal. On KDE Plasma it opens TypeWhisper's page, which lists the
/// add-ons: whether Discover finds an add-on by its own ID is not known. If
/// neither opens, `command` does the same in a terminal.
fn open_addon(
    app: &Rc<App>,
    extension: &str,
    name: &str,
    command: Option<String>,
    purpose: Purpose,
) {
    let discover = matches!(software_center(), SoftwareCenter::Discover);
    let id = if discover { crate::APP_ID } else { extension };
    let name = name.to_owned();
    open_uri(
        app,
        &format!("appstream://{id}"),
        glib::clone!(
            #[weak]
            app,
            move |opened| match opened {
                Ok(()) if discover && purpose == Purpose::Install => app.notice_long(&tr_with(
                    "In Discover, open Add-ons and install {plugin}.",
                    &[("plugin", &name)],
                )),
                Ok(()) if discover => app.notice_long(&tr_with(
                    "In Discover, open Add-ons to find {plugin}.",
                    &[("plugin", &name)],
                )),
                Ok(()) => {}
                Err(error) => {
                    eprintln!("typewhisper: opening the software center: {error}");
                    if let Some(command) = command {
                        let heading = match purpose {
                            Purpose::Install => tr_with("Install {plugin}", &[("plugin", &name)]),
                            Purpose::Update => tr_with("Update {plugin}", &[("plugin", &name)]),
                            Purpose::Remove => tr_with("Uninstall {plugin}", &[("plugin", &name)]),
                        };
                        show_command(
                            &app,
                            &heading,
                            &command,
                            &tr(
                                "GNOME Software or Discover could not open the add-on. Run this in a terminal instead, then restart TypeWhisper.",
                            ),
                        );
                    }
                }
            }
        ),
    );
}

/// Shows a command with a button that copies it.
fn show_command(app: &Rc<App>, heading: &str, command: &str, body: &str) {
    // Selectable for the mouse; the focus goes to the buttons, so the whole
    // command does not start out selected.
    let text = gtk::Label::builder()
        .label(command)
        .selectable(true)
        .focusable(false)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["monospace"])
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(10)
        .margin_end(10)
        .build();
    let frame = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    frame.add_css_class("card");
    frame.append(&text);
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .extra_child(&frame)
        .default_response("copy")
        .close_response("close")
        .build();
    dialog.add_responses(&[("close", &tr("Close")), ("copy", &tr("Copy"))]);
    dialog.set_response_appearance("copy", adw::ResponseAppearance::Suggested);
    let command = command.to_owned();
    dialog.connect_response(
        Some("copy"),
        glib::clone!(
            #[weak]
            app,
            move |_, _| {
                app.ui.window.window.clipboard().set_text(&command);
                app.notice(&tr("Command copied."));
            }
        ),
    );
    dialog.present(Some(&app.ui.window.window));
}

/// Asks a new sandbox which add-ons it would have, if a row offers one.
fn probe(app: &Rc<App>) {
    if !sandbox::in_flatpak() {
        return;
    }
    {
        let mut discover = app.discover.borrow_mut();
        let offers_addons = matches!(
            discover.host.installation,
            Installation::FlatpakAddons | Installation::FlatpakDownloads { .. }
        ) && discover.catalog.as_ref().is_some_and(|catalog| {
            catalog.plugins.iter().any(|entry| {
                entry
                    .flatpak
                    .as_ref()
                    .is_some_and(|f| f.extension.is_some())
            })
        });
        let rested = discover
            .probed_at
            .is_none_or(|at| at.elapsed() > PROBE_PAUSE);
        if discover.probing || !offers_addons || !rested {
            return;
        }
        discover.probing = true;
    }
    let Some(bus) = app
        .ui
        .window
        .window
        .application()
        .and_then(|a| a.dbus_connection())
    else {
        app.discover.borrow_mut().probing = false;
        return;
    };
    glib::spawn_future_local(glib::clone!(
        #[weak]
        app,
        async move {
            let found = sandbox::addons_in_new_sandbox(&bus).await;
            let changed = {
                let mut discover = app.discover.borrow_mut();
                discover.probing = false;
                discover.probed_at = Some(Instant::now());
                match found {
                    Ok(found) => {
                        let mounted = sandbox::mounted_addons();
                        let new: BTreeSet<String> = found.difference(&mounted).cloned().collect();
                        let changed = new != discover.new_addons;
                        discover.new_addons = new;
                        changed
                    }
                    Err(error) => {
                        eprintln!("typewhisper: asking a new sandbox for its add-ons: {error}");
                        false
                    }
                }
            };
            if changed {
                refresh(&app);
            }
        }
    ));
}

/// Starts the app again in a new sandbox, which has the new add-on, on the
/// plugin's page.
fn restart_with_addon(app: &Rc<App>, row: &Row) {
    let idle = {
        let state = app.state.borrow();
        may_restart(state.phase, state.busy, state.recovering.is_some())
    };
    if !idle {
        app.notice(&tr("Restart TypeWhisper once the dictation is done."));
        return;
    }
    // Quitting would drop a download and leave a removal half done.
    if !installer::idle(app) {
        app.toast(&tr(
            "A plugin is being installed or removed. Restart once that is done.",
        ));
        return;
    }
    let Some(application) = app.ui.window.window.application() else {
        return;
    };
    let Some(bus) = application.dbus_connection() else {
        return;
    };
    // A second press would start a second app.
    if std::mem::replace(&mut app.discover.borrow_mut().restarting, true) {
        return;
    }
    let page = window::plugin_page(&row.entry.id);
    glib::spawn_future_local(glib::clone!(
        #[weak]
        app,
        async move {
            let started = match tw_platform::executable() {
                Ok(program) => {
                    sandbox::start_in_new_sandbox(
                        &bus,
                        &program,
                        &[(restart::PAGE_VARIABLE, &page)],
                    )
                    .await
                }
                Err(error) => Err(error.to_string()),
            };
            match started {
                // The new app waits until this one has left the bus, see
                // `restart::wait_for_previous`, and dictation is refused
                // meanwhile, see `restarting`.
                Ok(()) => application.quit(),
                Err(error) => {
                    app.discover.borrow_mut().restarting = false;
                    app.notice(&tr_with(
                        "TypeWhisper could not restart: {error}",
                        &[("error", &error)],
                    ));
                }
            }
        }
    ));
}

/// Loads the brand icons of the catalog, from the cache folder or the web.
fn load_icons(app: &Rc<App>, urls: Vec<String>) {
    let (urls, dir) = {
        let mut discover = app.discover.borrow_mut();
        let Some(dir) = discover
            .cache
            .as_ref()
            .map(|cache| cache.dir().join("icons"))
        else {
            return;
        };
        (discover.icons.take_new(urls), dir)
    };
    for url in urls {
        let dir = dir.clone();
        glib::spawn_future_local(glib::clone!(
            #[weak]
            app,
            async move {
                let fetched = {
                    let (url, dir) = (url.clone(), dir.clone());
                    gio::spawn_blocking(move || fetch_icon(&url, &dir))
                        .await
                        .unwrap_or_else(|_| Err("the loader crashed".into()))
                };
                let decoded = fetched.and_then(|bytes| {
                    gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).map_err(|error| {
                        // Not a picture GTK reads: the next try fetches it anew.
                        forget_icon(&url, &dir);
                        error.to_string()
                    })
                });
                match decoded {
                    Ok(texture) => app.ui.discover.add_icon(&url, &texture),
                    Err(error) => {
                        eprintln!("typewhisper: plugin icon {url}: {error}");
                        app.discover.borrow_mut().icons.failed(&url);
                    }
                }
            }
        ));
    }
}

/// Where the icon from `url` is cached.
fn icon_path(url: &str, dir: &std::path::Path) -> std::path::PathBuf {
    dir.join(format!("{:016x}", fnv1a(url.as_bytes())))
}

fn forget_icon(url: &str, dir: &std::path::Path) {
    let path = icon_path(url, dir);
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("typewhisper: removing {}: {error}", path.display());
    }
}

/// The icon's bytes, from the cache folder or over HTTPS.
fn fetch_icon(url: &str, dir: &std::path::Path) -> Result<Vec<u8>, String> {
    let path = icon_path(url, dir);
    if let Ok(bytes) = std::fs::read(&path) {
        return Ok(bytes);
    }
    if !url.starts_with("https://") {
        return Err("not an https:// address".into());
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into();
    let bytes = agent
        .get(url)
        .call()
        .and_then(|mut response| {
            response
                .body_mut()
                .with_config()
                .limit(MOST_ICON_BYTES)
                .read_to_vec()
        })
        .map_err(|error| error.to_string())?;
    tw_platform::files::create_private_folder(dir).map_err(|e| e.to_string())?;
    tw_platform::files::write_private(&path, &bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// A stable name for a cached file: FNV-1a over the address.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugins_page_waits_for_the_plugins_unless_another_page_is_asked_for() {
        let groq = "plugin:com.typewhisper.groq";
        let mut pending = PendingPage::default();
        assert_eq!(pending.request(groq, false), None);
        assert_eq!(pending.found(), Some(groq.to_owned()));

        // Another page asked for meanwhile wins.
        let mut pending = PendingPage::default();
        assert_eq!(pending.request(groq, false), None);
        pending.forget();
        assert_eq!(pending.found(), None);

        // So does a later plugin's page.
        let mut pending = PendingPage::default();
        assert_eq!(pending.request(groq, false), None);
        assert_eq!(pending.request("plugin:other", false), None);
        assert_eq!(pending.found(), Some("plugin:other".to_owned()));

        // Once the plugins are found, a page opens at once.
        assert_eq!(pending.request(groq, true), Some(groq.to_owned()));
        assert_eq!(
            pending.request("plugin:missing", false),
            Some(window::DISCOVER_PLUGINS.to_owned())
        );
        assert_eq!(pending.found(), None);
    }

    #[test]
    fn asks_for_each_icon_once_and_for_failed_ones_after_a_load() {
        let mut icons = Icons::default();
        let urls = |list: &[&str]| list.iter().map(|u| (*u).to_owned()).collect::<Vec<_>>();
        assert_eq!(icons.take_new(urls(&["a", "b", "a"])), urls(&["a", "b"]));
        assert!(icons.take_new(urls(&["a", "b"])).is_empty());
        icons.failed("b");
        // A refresh alone does not ask again, so an offline page does not
        // try at every refresh.
        assert!(icons.take_new(urls(&["a", "b"])).is_empty());
        icons.retry_failed();
        assert_eq!(icons.take_new(urls(&["a", "b", "c"])), urls(&["b", "c"]));
        icons.retry_failed();
        assert!(icons.take_new(urls(&["b"])).is_empty());
    }

    #[test]
    fn forgets_a_cached_icon_that_does_not_load() {
        let dir = std::env::temp_dir().join(format!("tw-icons-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let url = "https://example.org/logo.svg";
        std::fs::write(icon_path(url, &dir), b"not a picture").unwrap();
        assert_eq!(fetch_icon(url, &dir).unwrap(), b"not a picture");
        forget_icon(url, &dir);
        assert!(!icon_path(url, &dir).exists());
        // Forgetting twice is fine; without the file only HTTPS is asked.
        forget_icon(url, &dir);
        assert!(fetch_icon("http://example.org/logo.svg", &dir).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn restarts_only_while_nothing_dictates() {
        assert!(may_restart(Phase::Idle, false, false));
        assert!(!may_restart(Phase::Recording, false, false));
        assert!(!may_restart(Phase::Transcribing, false, false));
        // The text of the last dictation is still on its way.
        assert!(!may_restart(Phase::Idle, true, false));
        // A recording from Recovery is being transcribed.
        assert!(!may_restart(Phase::Idle, false, true));
    }

    #[test]
    fn dates_a_kept_catalog_from_when_it_was_fetched() {
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let (copy, fetched, now) = (at(100), at(200), at(300));
        // A catalog the server gave earlier keeps that date, not the time
        // of the failure.
        assert_eq!(kept_since(None, Some(fetched), now), fetched);
        // A copy shown already keeps its own date, at every failure.
        assert_eq!(kept_since(Some(copy), Some(fetched), now), copy);
        assert_eq!(kept_since(Some(copy), None, now), copy);
        // The date of a catalog read at startup is not known.
        assert_eq!(kept_since(None, None, now), now);
    }

    #[test]
    fn reads_the_apps_version_without_its_suffix() {
        let v = |text| Version::parse(text).unwrap();
        assert_eq!(host_version("0.1.0").parts(), &[0, 1, 0]);
        assert_eq!(host_version("0.2.0-rc.1").parts(), &[0, 2, 0]);
        assert_eq!(host_version("0.2.0+build.5").parts(), &[0, 2, 0]);
        assert_eq!(host_version("0.2.0-rc.1+build.5"), v("0.2.0"));
        // Without numbers it is the lowest version, below every plugin's
        // minimum.
        for text in ["", "-rc.1", "next", "1.x"] {
            assert_eq!(host_version(text), v("0"), "{text:?}");
            assert!(host_version(text) < v("0.0.0.1"), "{text:?}");
        }
    }

    #[test]
    fn names_cached_icons_the_same_every_time() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_ne!(
            fnv1a(b"https://example.org/a.svg"),
            fnv1a(b"https://example.org/b.svg")
        );
    }

    #[test]
    fn offers_the_update_that_reaches_the_plugin_here() {
        use tw_plugin_catalog::{Download, PackageManager};
        let download = Route::Download(Download {
            url: "https://github.com/TypeWhisper/typewhisper-linux/releases/download/t/f.zip"
                .into(),
            sha256: "0".repeat(64),
            size: 1,
        });
        let addon = Route::FlatpakAddon {
            extension: "com.typewhisper.TypeWhisper.Plugin.Groq".into(),
        };
        let package = Route::Package {
            name: "typewhisper-plugin-groq".into(),
            manager: PackageManager::Dnf,
        };
        let aur = Route::Aur {
            name: "typewhisper-plugin-groq".into(),
        };
        let offer = |origin, route: &Route| update_offer(origin, route);
        assert_eq!(
            offer(Origin::Catalog, &download),
            Some(UpdateOffer::Download)
        );
        // A copy in the user's folder of a build without downloads gets the
        // add-on, and natively the package, not Software or nothing.
        assert_eq!(offer(Origin::Catalog, &addon), Some(UpdateOffer::AddOn));
        assert_eq!(offer(Origin::Catalog, &package), Some(UpdateOffer::Command));
        assert_eq!(offer(Origin::Catalog, &aur), Some(UpdateOffer::Command));
        for route in [&download, &addon, &package] {
            assert_eq!(offer(Origin::AddOn, route), Some(UpdateOffer::Software));
            assert_eq!(offer(Origin::Package, route), Some(UpdateOffer::System));
            assert_eq!(offer(Origin::Development, route), None);
        }
    }
}
