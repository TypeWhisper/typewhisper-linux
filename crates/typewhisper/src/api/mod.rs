//! The local HTTP API of the macOS and Windows apps, for the command line
//! tool and other local tools: the same routes, answers and files, on
//! 127.0.0.1:8978. It is off until the user turns it on under Advanced.
//!
//! This module knows nothing of the app: [`server`] takes the connections and
//! hands the requests that pass its checks to the app, which answers them in
//! `app::http_api`.

pub mod discovery;
pub mod http;
pub mod peer;
pub mod server;
