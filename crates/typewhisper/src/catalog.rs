//! The plugin catalog behind Discover Plugins: loading the feed, what each
//! row shows and offers, and the user's plugin folder that downloads fill.
//! Nothing here touches the window, so the tests can check it with the
//! fixture feed and test packages.

#[cfg(feature = "plugin-downloads")]
pub mod download;
mod feed;
pub mod job;
mod rows;
pub mod store;

#[cfg(feature = "plugin-downloads")]
pub use feed::file_path;
pub use feed::{Cache, LoadError, Loaded, load, load_cached, url};
pub use rows::{
    Context, Counts, FUNCTIONS, Filter, Hosting, Offer, Row, counts, function_options, rows,
    short_version, updates,
};
