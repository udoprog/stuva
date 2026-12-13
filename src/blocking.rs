//! Running things which block.

use tokio::task;
use tracing::Dispatch;
use tracing::dispatcher;

use crate::error::Result;

/// Run something on a thread where it is fine to block, which goes for
/// everything that uses a [`Filesystem`]. What it logs ends up in the same
/// place as what is logged by the caller.
///
/// [`Filesystem`]: crate::fs::Filesystem
pub async fn run_blocking<T>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T>
where
    T: Send + 'static,
{
    let dispatch = dispatcher::get_default(Dispatch::clone);
    task::spawn_blocking(move || dispatcher::with_default(&dispatch, f)).await?
}
