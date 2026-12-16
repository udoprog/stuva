//! What stuva tells about the work it does, on top of the fanfare scope that the
//! work is done in.

use std::error::Error as _;
use std::fmt;
use std::iter;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use fanfare::{Diagnostic, Scope, Step, Warning};

use crate::blocking::run_blocking;
use crate::error::{self, Error, Result};
use crate::ui::{Line, Theme};

/// How what is done is told.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Telling {
    /// Whether to leave out the details of what is done.
    pub(crate) quiet: bool,
    /// Whether what is done is not really being done.
    pub(crate) dry_run: bool,
}

impl Telling {
    /// Tell that something is done.
    pub(crate) fn done(self, scope: &Scope, text: impl Into<String>) {
        self.done_with(scope, text, Vec::new());
    }

    /// Tell that something is done, followed by the details of it unless those
    /// are not wanted.
    pub(crate) fn done_with(self, scope: &Scope, text: impl Into<String>, details: Vec<Line>) {
        scope.note(self.text(text, details));
    }

    /// What is told about something that is done.
    fn text(self, text: impl Into<String>, details: Vec<Line>) -> String {
        let mut text = text.into();

        if self.dry_run {
            text.insert_str(0, "Dry run: ");
        }

        if !self.quiet {
            for line in details {
                text.push('\n');
                text.push_str(&line.painted(Theme::PLAIN));
            }
        }

        text
    }
}

/// Move on to something else, the extent of which is not known.
pub(crate) fn phase(scope: &Scope, activity: impl fmt::Display) {
    scope.clear_progress();
    scope.activity(activity);
}

/// Counts the progress of what is done in a scope, from any thread.
#[derive(Clone)]
pub(crate) struct Progress {
    scope: Scope,
    done: Arc<AtomicU64>,
    total: Option<u64>,
    started: Instant,
}

impl Progress {
    /// Move on to something that deals with a number of bytes, if it is known.
    pub(crate) fn bytes(scope: &Scope, activity: impl fmt::Display, total: Option<u64>) -> Self {
        scope.activity(activity);
        scope.progress_bytes(0, total);

        Self {
            scope: scope.clone(),
            done: Arc::default(),
            total,
            started: Instant::now(),
        }
    }

    /// Count some progress.
    pub(crate) fn advance(&self, amount: u64) {
        let done = self.done.fetch_add(amount, Ordering::Relaxed);
        self.show(done.saturating_add(amount));
    }

    /// Set the progress, for when it is counted elsewhere.
    pub(crate) fn set(&self, done: u64) {
        self.done.store(done, Ordering::Relaxed);
        self.show(done);
    }

    fn show(&self, done: u64) {
        self.scope.progress_bytes(done, self.total);
    }

    /// The time since this started.
    pub(crate) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

/// Do something which blocks, while counting its progress.
pub(crate) async fn counted<T>(
    progress: &Progress,
    f: impl FnOnce(&dyn Fn(u64)) -> Result<T> + Send + 'static,
) -> Result<T>
where
    T: Send + 'static,
{
    let progress = progress.clone();
    run_blocking(move || f(&|n| progress.advance(n))).await
}

/// End a step with how `result` went, where an error is shown by whatever it is
/// passed on to.
pub(crate) fn end<T>(step: Step, result: Result<T>) -> Result<T> {
    match &result {
        Ok(..) => step.ok(),
        Err(..) => step.fail(),
    }

    result
}

/// Show an error without ending the run, along with what caused it and what
/// can be done about it.
pub(crate) fn error(scope: &Scope, error: &Error) {
    let mut diagnostic = Diagnostic::error(error);
    let mut previous = error.to_string();

    for cause in iter::successors(error.source(), |&cause| cause.source()) {
        let cause = cause.to_string();

        if cause != previous {
            diagnostic = diagnostic.note(&cause);
        }

        previous = cause;
    }

    for hint in error::hints(error) {
        diagnostic = diagnostic.hint(hint);
    }

    scope.emit(diagnostic);
}

/// Warn about an error, with what can be done about it.
pub(crate) fn warn(scope: &Scope, warning: impl fmt::Display, error: &Error) -> Warning {
    let mut warning = scope.warning(warning);

    for hint in error::hints(error) {
        warning = warning.hint(hint);
    }

    warning
}

/// What is to be told, gathered where there is no scope to tell it in: in work
/// that is tried out before it is done for real, or deep in blocking code.
#[derive(Debug, Default)]
#[must_use = "what is gathered is to be told"]
pub(crate) struct Told {
    said: Vec<Said>,
}

#[derive(Debug)]
enum Said {
    Note(String),
    Warning(String, Vec<String>),
}

impl Told {
    /// Something worth keeping, where nothing is wrong.
    pub(crate) fn note(&mut self, note: impl fmt::Display) {
        self.said.push(Said::Note(note.to_string()));
    }

    /// That something is done.
    pub(crate) fn done(&mut self, telling: Telling, text: impl Into<String>) {
        self.said.push(Said::Note(telling.text(text, Vec::new())));
    }

    /// A warning, where the work goes on regardless.
    pub(crate) fn warning(&mut self, warning: impl fmt::Display) {
        self.said
            .push(Said::Warning(warning.to_string(), Vec::new()));
    }

    /// A warning, along with what can be done about it.
    pub(crate) fn hinted(&mut self, warning: impl fmt::Display, hint: impl fmt::Display) {
        let hints = vec![hint.to_string()];
        self.said.push(Said::Warning(warning.to_string(), hints));
    }

    /// A warning about an error, with what can be done about it.
    pub(crate) fn warn(&mut self, warning: impl fmt::Display, error: &Error) {
        let hints = error::hints(error);
        self.said.push(Said::Warning(warning.to_string(), hints));
    }

    /// Add what has been gathered elsewhere.
    pub(crate) fn append(&mut self, mut other: Told) {
        self.said.append(&mut other.said);
    }

    /// Tell all of it in `scope`.
    pub(crate) fn tell(self, scope: &Scope) {
        for said in self.said {
            match said {
                Said::Note(note) => scope.note(note),
                Said::Warning(warning, hints) => {
                    hints
                        .into_iter()
                        .fold(scope.warning(warning), |warning, hint| warning.hint(hint));
                }
            }
        }
    }
}
