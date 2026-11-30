//! The plugin catalog behind Discover Plugins: loading the feed, and what
//! each row shows and offers. Nothing here touches the window, so the tests
//! can check it with the fixture feed.

mod feed;
mod rows;

pub use feed::{Cache, LoadError, Loaded, load, load_cached, url};
pub use rows::{
    Context, Counts, FUNCTIONS, Filter, Hosting, Offer, Row, counts, function_options, rows,
    short_version, updates,
};
