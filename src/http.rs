//! The HTTP client.

use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::Client;

/// Construct a client for downloading things.
pub fn client() -> Result<Client> {
    Client::builder()
        .user_agent(concat!("stuva/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        // Downloads take as long as they take, as long as something arrives.
        .read_timeout(Duration::from_secs(60))
        .build()
        .context("setting up the HTTP client")
}
