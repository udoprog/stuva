//! The HTTP client.

use std::time::Duration;

use because::Context;
use reqwest::Client;

use crate::error::{Message, Result};

/// Construct a client for downloading things. `proxy` is whether to use any
/// that the system is set up to use.
pub fn client(proxy: bool) -> Result<Client> {
    let mut builder = Client::builder()
        .user_agent(concat!("stuva/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        // Downloads take as long as they take, as long as something arrives.
        .read_timeout(Duration::from_secs(60));

    if !proxy {
        builder = builder.no_proxy();
    }

    builder.build().context(Message::HttpClient)
}
