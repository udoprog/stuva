//! Logging, which is captured from every crate in use and shown through the
//! [`Ui`].

use core::fmt::{self, Write};

use because::Context as _;
use tracing::field::{Field, Visit};
use tracing::{Dispatch, Event, Level, Subscriber};
use tracing_log::NormalizeEvent;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

use crate::cli::Opts;
use crate::error::{self, Result};
use crate::hint;
use crate::system::System;
use crate::ui::{Line, Tone, Ui};

/// What is logged unless `RUST_LOG` is set, by how many times `-v` is given.
const FILTERS: &[&str] = &[
    "warn,stuva=info",
    "info,stuva=debug",
    "debug,stuva=trace",
    "trace",
];

/// Start capturing everything that is logged by this process, including by
/// crates which use `log` rather than `tracing`.
pub fn log_globally(opts: &Opts, system: &System, ui: &Ui) -> Result<()> {
    subscriber(opts, system, ui)?
        .try_init()
        .context(error::Message::Logging)
}

/// A subscriber which shows what is logged in `ui`, for capturing only what is
/// logged by a single run.
pub fn subscriber(opts: &Opts, system: &System, ui: &Ui) -> Result<Dispatch> {
    let custom = system
        .env
        .var("RUST_LOG")
        .and_then(|filter| EnvFilter::try_new(filter.to_str()?).ok());

    let filter = match custom {
        Some(filter) => filter,
        // Either unset or invalid.
        None => {
            let filter = FILTERS
                .get(usize::from(opts.verbose))
                .or(FILTERS.last())
                .copied()
                .unwrap_or_default();
            EnvFilter::try_new(filter).context(error::Message::Logging)?
        }
    };

    let layer = UiLayer { ui: ui.clone() }.with_filter(filter);
    Ok(Dispatch::new(tracing_subscriber::registry().with(layer)))
}

struct UiLayer {
    ui: Ui,
}

impl<S> Layer<S> for UiLayer
where
    S: Subscriber,
{
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        // What is logged through `log` has to be translated to find out where
        // it comes from.
        let normalized = event.normalized_metadata();
        let metadata = normalized.as_ref().unwrap_or_else(|| event.metadata());

        let target = metadata.target();

        let tone = match *metadata.level() {
            _ if target == hint::TARGET => Tone::Hint,
            Level::ERROR => Tone::Error,
            Level::WARN => Tone::Warn,
            Level::INFO => Tone::Info,
            Level::DEBUG => Tone::Debug,
            Level::TRACE => Tone::Trace,
        };

        let ours = target == "stuva" || target.starts_with("stuva::");

        let mut message = Message::default();
        event.record(&mut message);

        self.ui.line(Line {
            tone,
            origin: (!ours).then(|| target.to_owned()),
            text: message.finish(),
        });
    }
}

/// Collects the message of an event, followed by its fields.
#[derive(Default)]
struct Message {
    text: String,
    fields: String,
}

impl Message {
    fn finish(mut self) -> String {
        if self.text.is_empty() {
            return self.fields.trim_start().to_owned();
        }

        self.text.push_str(&self.fields);
        self.text
    }
}

impl Visit for Message {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.text.push_str(value);
        } else {
            self.record_debug(field, &value);
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        // Writing to a string does not fail.
        _ = match field.name() {
            "message" => write!(self.text, "{value:?}"),
            // Added for what is logged through `log`.
            name if name.starts_with("log.") => Ok(()),
            name => write!(self.fields, " {name}={value:?}"),
        };
    }
}
