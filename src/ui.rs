//! Feedback while work is in progress.
//!
//! Transitional: [`Ui`] is a bridge from what stuva reports onto the fanfare
//! [`Scope`] that it is given, until commands are given a scope of their own.
//! Questions and pickers are still asked here, while fanfare leaves the terminal
//! to them.

mod picker;
mod render;
mod theme;

pub use self::picker::{AssetItem, PickedAsset, PickedRelease, ReleaseItem};
pub use self::theme::{Role, Theme};

use std::error::Error as StdError;
use std::fmt;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::iter;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use fanfare::{Data, Diagnostic, Scope, Step, Stream};

use crate::error::{self, Error};

/// What a line that is written tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Warn,
    /// What can be done next.
    Hint,
    /// Something that follows from the line before it, as do those below.
    Detail,
    Created,
    Changed,
    Removed,
    /// Where a part of a diff is.
    Hunk,
    /// What is the same on both sides of a diff.
    Context,
    Insert,
    Delete,
}

/// A line which stays on the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub tone: Tone,
    /// Where it comes from, if it is not from stuva itself.
    pub origin: Option<String>,
    pub text: String,
}

impl Line {
    /// What is written to a terminal, or to something else with a theme that is
    /// plain.
    pub(crate) fn painted(&self, theme: Theme) -> String {
        render::painted(self, theme)
    }
}

/// How far along a task is.
struct Phase {
    /// What is being done, such as `Downloading`.
    verb: &'static str,
    started: Instant,
    /// Whether what is counted are bytes.
    bytes: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A handle to what is shown to the user.
#[derive(Clone)]
pub struct Ui {
    shared: Arc<Shared>,
}

/// Where answers to questions come from.
type Input = Box<dyn BufRead + Send>;

struct Shared {
    scope: Scope,
    /// Where questions are written.
    err: Mutex<Box<dyn Write + Send>>,
    /// Set if there is someone to ask.
    input: Option<Mutex<Input>>,
    /// Whether pickers can be drawn on the terminal.
    interactive: bool,
    /// Whether to leave out the details of what is done.
    quiet: AtomicBool,
    /// Whether what is done is not really being done.
    dry_run: AtomicBool,
    out_theme: Theme,
    err_theme: Theme,
}

impl Ui {
    /// Report to `scope`, asking questions in the terminal if there is one.
    pub fn new(scope: &Scope) -> Self {
        // Questions are written to standard error.
        let asks = io::stdin().is_terminal() && io::stderr().is_terminal();
        let input = asks.then(|| Box::new(BufReader::new(io::stdin())) as Input);

        // Pickers ask the terminal where the cursor is over standard output.
        let interactive = scope.is_live() && io::stdout().is_terminal();

        Self::start(scope, interactive, Box::new(io::stderr()), input)
    }

    /// Report to `scope`, with questions written to `err` and nobody to answer
    /// them.
    pub fn with_output(scope: &Scope, err: impl Write + Send + 'static) -> Self {
        Self::start(scope, false, Box::new(err), None)
    }

    /// The same as [`Ui::with_output`], with the answers to anything that is
    /// asked being read from `input`.
    pub fn with_answers(
        scope: &Scope,
        err: impl Write + Send + 'static,
        input: impl BufRead + Send + 'static,
    ) -> Self {
        Self::start(scope, false, Box::new(err), Some(Box::new(input)))
    }

    fn start(
        scope: &Scope,
        interactive: bool,
        err: Box<dyn Write + Send>,
        input: Option<Input>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                out_theme: Theme::new(scope.is_colored(Stream::Stdout)),
                err_theme: Theme::new(scope.is_colored(Stream::Stderr)),
                scope: scope.clone(),
                err: Mutex::new(err),
                interactive: interactive && input.is_some(),
                input: input.map(Mutex::new),
                quiet: AtomicBool::new(false),
                dry_run: AtomicBool::new(false),
            }),
        }
    }

    /// Choose whether to leave out the details of what is done.
    pub(crate) fn quiet(&self, quiet: bool) {
        self.shared.quiet.store(quiet, Ordering::Relaxed);
    }

    /// Choose whether to tell that what is done is only tried out.
    pub(crate) fn dry_run(&self, dry_run: bool) {
        self.shared.dry_run.store(dry_run, Ordering::Relaxed);
    }

    /// Tell that something is done, followed by the details of it unless those
    /// are not wanted.
    pub(crate) fn done_with(&self, text: impl Into<String>, details: Vec<Line>) {
        self.note(&self.shared.scope, text.into(), details);
    }

    fn note(&self, scope: &Scope, mut text: String, details: Vec<Line>) {
        if self.shared.dry_run.load(Ordering::Relaxed) {
            text.insert_str(0, "Dry run: ");
        }

        if !self.shared.quiet.load(Ordering::Relaxed) {
            for line in details {
                text.push('\n');
                text.push_str(&line.painted(Theme::PLAIN));
            }
        }

        scope.note(text);
    }

    /// Tell what the user can do next.
    pub(crate) fn hint(&self, hint: impl fmt::Display) {
        self.shared.scope.hint(hint);
    }

    /// Warn about an error, with what can be done about it.
    pub(crate) fn warn(&self, warning: impl fmt::Display, error: &Error) {
        let mut warning = self.shared.scope.warning(warning);

        for hint in error::hints(error) {
            warning = warning.hint(hint);
        }
    }

    /// Write the result of a command.
    pub(crate) fn print(&self, text: &str) {
        self.print_bytes(text.as_bytes());
    }

    /// The same for what does not have to be text, such as paths.
    pub(crate) fn print_bytes(&self, data: &[u8]) {
        self.shared.scope.print(Data::new(data));
    }

    /// Whether an interactive TUI prompt can be shown on the terminal.
    pub(crate) fn is_interactive(&self) -> bool {
        self.shared.interactive
    }

    /// Whether answers can be read from interactive input (a terminal or
    /// scripted input stream).
    pub(crate) fn can_ask(&self) -> bool {
        self.shared.input.is_some()
    }

    /// Show an inline TUI picker to select a release asset and confirm an
    /// update pattern. Returns `Ok(None)` if not interactive or cancelled.
    pub(crate) fn pick_asset(
        &self,
        title: &str,
        tag: &str,
        items: &[AssetItem],
        initial_selected: Option<&str>,
    ) -> io::Result<Option<PickedAsset>> {
        if !self.shared.interactive {
            return Ok(None);
        }

        let Some(input) = &self.shared.input else {
            return Ok(None);
        };

        let _guard = lock(input);
        let _terminal = self.shared.scope.interactive().reads_input();
        picker::run(title, tag, items, initial_selected, self.theme())
    }

    /// Show an inline TUI picker to select a release and confirm an update
    /// tag pattern. Returns `Ok(None)` if not interactive or cancelled.
    pub(crate) fn pick_release(
        &self,
        title: &str,
        items: &[ReleaseItem],
        initial_selected: Option<&str>,
    ) -> io::Result<Option<PickedRelease>> {
        if !self.shared.interactive {
            return Ok(None);
        }

        let Some(input) = &self.shared.input else {
            return Ok(None);
        };

        let _guard = lock(input);
        let _terminal = self.shared.scope.interactive().reads_input();
        picker::run_release(title, items, initial_selected, self.theme())
    }

    /// Write plain text to standard error, while nothing else is drawn.
    pub(crate) fn write_err(&self, text: &str) {
        let _terminal = self.shared.scope.interactive();
        let mut err = lock(&self.shared.err);
        _ = err.write_all(text.as_bytes()).and_then(|()| err.flush());
    }

    /// Write the guided GitHub token setup instructions to standard error.
    pub(crate) fn write_login_guide(&self, url: &str) {
        let guide = format_login_guide(url, self.theme());
        self.write_err(&guide);
    }

    /// Prompt for a secret value (such as an API token) without echoing it to
    /// the terminal. In non-interactive test harnesses with scripted input,
    /// reads a line from the configured input stream.
    pub(crate) fn prompt_secret(&self, prompt: &str) -> io::Result<Option<String>> {
        if self.shared.interactive {
            let Some(input) = &self.shared.input else {
                return Ok(None);
            };

            let styled = self.theme().paint(Role::Strong, &sanitize(prompt));

            let _guard = lock(input);
            let _terminal = self.shared.scope.interactive().reads_input();
            return read_secret_tty(&styled, &self.shared.err);
        }

        match self.prompt(|ask| ask(prompt))? {
            Some(answer) => Ok(answer),
            None => Ok(None),
        }
    }

    /// Read a token from standard input (used by `--with-token`).
    pub(crate) fn read_token_stdin(&self) -> io::Result<Option<String>> {
        if let Some(input) = &self.shared.input {
            let mut input = lock(input);
            let mut line = String::new();
            let read = input.read_line(&mut line)?;
            return Ok((read > 0).then(|| line.trim().to_owned()));
        }

        let mut line = String::new();
        let read = io::stdin().lock().read_line(&mut line)?;
        Ok((read > 0).then(|| line.trim().to_owned()))
    }

    /// Ask a question, one at a time. `None` if there is no one to ask, and
    /// anything other than a yes is a no. This blocks.
    pub(crate) fn confirm(&self, question: &str) -> io::Result<Option<bool>> {
        let text = format_confirm(question, self.theme());
        self.prompt(|ask| {
            let answer = ask(&text)?.unwrap_or_default();
            let answer = answer.to_ascii_lowercase();
            Ok(matches!(answer.as_str(), "y" | "yes"))
        })
    }

    /// Ask whether to install a Windows-only archive/release to run through
    /// Wine, one at a time. `None` if there is no one to ask. This blocks.
    pub(crate) fn confirm_windows(&self, what: &str, host: &str) -> io::Result<Option<bool>> {
        let text = format_windows_prompt(what, host, self.theme());
        self.prompt(|ask| {
            let answer = ask(&text)?.unwrap_or_default();
            let answer = answer.to_ascii_lowercase();
            Ok(matches!(answer.as_str(), "y" | "yes"))
        })
    }

    /// Ask whether to give a program the capabilities that are explained by
    /// `lines`. `None` if there is no one to ask, or no answer. This blocks.
    pub(crate) fn confirm_capabilities(
        &self,
        name: &str,
        lines: &[String],
    ) -> io::Result<Option<bool>> {
        let mut text = format!(
            "{} might need capabilities to work, which let it do some of what only root can:\n",
            sanitize(name)
        );

        for line in lines {
            text.push_str(&format!("  {}\n", sanitize(line)));
        }

        text.push_str(
            "Anything that you run can use it to do the same. This is done with sudo, for every version of it.\n",
        );

        let question = format!("Give {name} these capabilities?");
        text.push_str(&format_confirm(&question, self.theme()));

        let answer = self.prompt(|ask| ask(&text))?.flatten();

        Ok(answer.map(|answer| {
            let answer = answer.to_ascii_lowercase();
            matches!(answer.as_str(), "y" | "yes")
        }))
    }

    /// Ask whether to run a command as root, for the capabilities of programs
    /// that the user has chosen before. `None` if there is no one to ask.
    /// Pressing Enter is a yes. This blocks.
    pub(crate) fn confirm_sudo(&self, names: &str, command: &str) -> io::Result<Option<bool>> {
        let text = format_sudo_prompt(names, command, self.theme());

        self.prompt(|ask| {
            let Some(answer) = ask(&text)? else {
                return Ok(false);
            };

            let answer = answer.to_ascii_lowercase();
            Ok(matches!(answer.as_str(), "" | "y" | "yes"))
        })
    }

    /// Leave the terminal to something else for as long as `f` runs.
    pub(crate) fn suspend<T>(&self, f: impl FnOnce() -> T) -> T {
        let _guard = self.shared.input.as_ref().map(lock);
        let _terminal = self.shared.scope.interactive();
        f()
    }

    /// The theme of what is written to standard error, as questions are.
    pub(crate) fn theme(&self) -> Theme {
        self.shared.err_theme
    }

    /// The theme of what is written to standard output, for [`Ui::print`].
    pub(crate) fn out_theme(&self) -> Theme {
        self.shared.out_theme
    }

    /// Ask whether to stow an archive that has no automatically discovered
    /// entrypoints, one at a time. `None` if there is no one to ask. Pressing
    /// Enter or answering `y`/`yes` is a yes; anything else (or EOF) is a no.
    /// This blocks.
    pub(crate) fn confirm_stow(&self, file: &str, package: &str) -> io::Result<Option<bool>> {
        let text = format_stow_prompt(file, package, self.theme());
        self.prompt(|ask| {
            let Some(answer) = ask(&text)? else {
                return Ok(false);
            };
            let answer = answer.to_ascii_lowercase();
            Ok(matches!(answer.as_str(), "" | "y" | "yes"))
        })
    }

    /// Ask for a free-form line of input with an optional warning line above
    /// it. Returns `Ok(None)` if there is no one to ask, or `Ok(Some(text))`
    /// (empty string on blank line or EOF). This blocks.
    pub(crate) fn prompt_line(
        &self,
        warning: Option<&str>,
        prompt: &str,
    ) -> io::Result<Option<String>> {
        let text = format_line_prompt(warning, prompt, self.theme());
        self.prompt(|ask| Ok(ask(&text)?.unwrap_or_default()))
    }

    /// Ask which one out of several it is, which is asked again until it is
    /// answered with one of them. `None` if there is no one to ask, or no
    /// answer. This blocks.
    pub(crate) fn choose(&self, question: &str, items: &[String]) -> io::Result<Option<usize>> {
        let theme = self.theme();
        let mut text = format_choose(question, items, theme);
        let retry = format_choose_prompt(items.len(), theme);

        let answer = self.prompt(|ask| {
            while let Some(answer) = ask(&text)? {
                if answer.is_empty() {
                    break;
                }

                let n = answer.parse::<usize>().ok().and_then(|n| n.checked_sub(1));

                if let Some(n) = n.filter(|n| *n < items.len()) {
                    return Ok(Some(n));
                }

                text.clone_from(&retry);
            }

            Ok(None)
        })?;

        Ok(answer.flatten())
    }

    /// Leave the terminal to `f`, which is given what writes something to it
    /// and reads a line. That is `None` once there is nothing more to read.
    pub(crate) fn prompt<T>(
        &self,
        f: impl FnOnce(&mut dyn FnMut(&str) -> io::Result<Option<String>>) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        let Some(input) = &self.shared.input else {
            return Ok(None);
        };

        let mut input = lock(input);
        let _terminal = self.shared.scope.interactive().reads_input();

        let result = f(&mut |text| {
            {
                let mut err = lock(&self.shared.err);
                write!(err, "{text}").and_then(|()| err.flush())?;
            }

            let mut answer = String::new();
            let read = input.read_line(&mut answer)?;
            Ok((read > 0).then(|| answer.trim().to_owned()))
        });

        result.map(Some)
    }

    /// Show an error without ending the run, along with what caused it and what
    /// can be done about it.
    pub fn error(&self, error: &Error) {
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

        self.shared.scope.emit(diagnostic);
    }

    /// Resolves once the user has asked for the run to stop.
    pub(crate) async fn interrupted(&self) {
        self.shared.scope.interrupt().wait_async().await;
    }

    /// Start a task, which is shown for as long as it is kept around.
    pub(crate) fn task(&self, verb: &'static str, subject: impl Into<String>) -> Task {
        let subject = subject.into();
        let step = self.shared.scope.step(&subject);

        let state = Arc::new(State {
            scope: Scope::clone(&step),
            name: subject.clone(),
            subject: Mutex::new(subject),
            phase: Mutex::new(Phase {
                verb,
                started: Instant::now(),
                bytes: false,
            }),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
        });

        state.show_activity();

        Task {
            ui: self.clone(),
            step: Some(step),
            state,
            failed: AtomicBool::new(false),
        }
    }

    /// Nothing is left to do here, since fanfare leaves the terminal as it was
    /// found once the run is over.
    pub fn close(&self) {}
}

/// The state of a task, shared with what counts its progress.
struct State {
    scope: Scope,
    /// What its step is called.
    name: String,
    subject: Mutex<String>,
    phase: Mutex<Phase>,
    done: AtomicU64,
    /// Zero if it is not known.
    total: AtomicU64,
}

impl State {
    fn show_activity(&self) {
        let verb = lock(&self.phase).verb;
        let subject = lock(&self.subject);

        if *subject == self.name {
            self.scope.activity(verb);
        } else {
            self.scope.activity(format_args!("{verb} {subject}"));
        }
    }

    fn show_progress(&self) {
        let done = self.done.load(Ordering::Relaxed);
        let total = Some(self.total.load(Ordering::Relaxed)).filter(|total| *total > 0);

        if lock(&self.phase).bytes {
            self.scope.progress_bytes(done, total);
        } else {
            let done = usize::try_from(done).unwrap_or(usize::MAX);
            let total = total.map(|total| usize::try_from(total).unwrap_or(usize::MAX));
            self.scope.progress(done, total);
        }
    }
}

/// Something that takes a while, which is a fanfare step.
pub struct Task {
    ui: Ui,
    step: Option<Step>,
    state: Arc<State>,
    failed: AtomicBool,
}

impl Task {
    /// Change who or what the task is about.
    pub fn subject(&self, subject: impl Into<String>) {
        *lock(&self.state.subject) = subject.into();
        self.state.show_activity();
    }

    /// Move on to something else, the extent of which is not known.
    pub fn phase(&self, verb: &'static str) {
        self.enter(verb, 0, false);
        self.state.scope.clear_progress();
    }

    /// Move on to something that deals with a number of things.
    pub fn items(&self, verb: &'static str, total: usize) {
        self.enter(verb, total as u64, false);
        self.state.show_progress();
    }

    /// Move on to something that deals with a number of bytes, which is zero
    /// if it is not known.
    pub fn bytes(&self, verb: &'static str, total: u64) {
        self.enter(verb, total, true);
        self.state.show_progress();
    }

    fn enter(&self, verb: &'static str, total: u64, bytes: bool) {
        {
            let mut phase = lock(&self.state.phase);
            self.state.done.store(0, Ordering::Relaxed);
            self.state.total.store(total, Ordering::Relaxed);

            *phase = Phase {
                verb,
                started: Instant::now(),
                bytes,
            };
        }

        self.state.show_activity();
    }

    /// Count some progress.
    pub fn advance(&self, amount: u64) {
        self.state.done.fetch_add(amount, Ordering::Relaxed);
        self.state.show_progress();
    }

    /// A handle to count progress with from another thread.
    pub fn counter(&self) -> Counter {
        Counter {
            state: self.state.clone(),
        }
    }

    /// Set the progress, for when it is counted elsewhere.
    pub fn set(&self, done: u64) {
        self.state.done.store(done, Ordering::Relaxed);
        self.state.show_progress();
    }

    /// The time since the current phase started.
    pub fn elapsed(&self) -> Duration {
        lock(&self.state.phase).started.elapsed()
    }

    /// Tell that a part of the task is done.
    pub fn done(&self, text: impl Into<String>) {
        self.done_with(text, Vec::new());
    }

    /// Tell that a part of the task is done, followed by the details of it
    /// unless those are not wanted.
    pub fn done_with(&self, text: impl Into<String>, details: Vec<Line>) {
        self.ui.note(&self.state.scope, text.into(), details);
    }

    /// Tell that something has been put in the cache, which it is even if
    /// nothing else is changed.
    pub fn fetched(&self, text: impl Into<String>) {
        self.state.scope.note(text.into());
    }

    /// Tell that the task failed. Why is shown with the error it failed with,
    /// so what is said here goes along with that.
    pub fn failed(&self, text: impl Into<String>) {
        self.state.scope.result(text.into());
        self.failed.store(true, Ordering::Relaxed);
    }
}

/// Counts the progress of a [`Task`].
pub struct Counter {
    state: Arc<State>,
}

impl Counter {
    /// Count some progress.
    pub fn advance(&self, amount: u64) {
        self.state.done.fetch_add(amount, Ordering::Relaxed);
        self.state.show_progress();
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        if let Some(step) = self.step.take() {
            if self.failed.load(Ordering::Relaxed) {
                step.fail();
            } else {
                step.ok();
            }
        }
    }
}

fn read_secret_tty(prompt: &str, err: &Mutex<Box<dyn Write + Send>>) -> io::Result<Option<String>> {
    use ratatui::crossterm::event::{self, Event as KeyEvt, KeyCode, KeyEventKind, KeyModifiers};
    use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};

    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            _ = disable_raw_mode();
        }
    }

    {
        let mut err = lock(err);
        write!(err, "{prompt}")?;
        err.flush()?;
    }

    enable_raw_mode()?;
    let _guard = Guard;

    let mut value = String::new();
    let result = loop {
        if let KeyEvt::Key(key) = event::read()? {
            if key.kind == KeyEventKind::Release {
                continue;
            }

            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

            match key.code {
                KeyCode::Enter => break Some(value.trim().to_owned()),
                KeyCode::Esc => break None,
                KeyCode::Char('c') if ctrl => break None,
                KeyCode::Char('u') if ctrl => value.clear(),
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                    value.push(c);
                }
                _ => {}
            }
        }
    };

    drop(_guard);

    {
        let mut err = lock(err);
        writeln!(err)?;
        err.flush()?;
    }

    Ok(result)
}

/// Format a question, and what it can be answered with.
pub fn format_question(question: &str, answers: &str, theme: Theme) -> String {
    format!(
        "{} {} ",
        theme.paint(Role::Strong, &sanitize(question)),
        theme.paint(Role::Dim, &format!("[{answers}]"))
    )
}

/// Format a line which goes before a question.
fn format_line(tone: Tone, text: String, theme: Theme) -> String {
    let line = Line {
        tone,
        origin: None,
        text,
    };

    format!("{}\n", render::painted(&line, theme))
}

fn format_confirm(question: &str, theme: Theme) -> String {
    format_question(question, "y/N", theme)
}

fn format_sudo_prompt(names: &str, command: &str, theme: Theme) -> String {
    format!(
        "The capabilities of {} are not as chosen, which this changes:\n  {}\n{}",
        sanitize(names),
        sanitize(command),
        format_question("Run it?", "Y/n", theme)
    )
}

fn format_windows_prompt(what: &str, host: &str, theme: Theme) -> String {
    let warning = format!("{what} is for Windows, not {host}");

    format!(
        "{}{}",
        format_line(Tone::Warn, warning, theme),
        format_question("Install it to be run through Wine?", "y/N", theme)
    )
}

fn format_line_prompt(warning: Option<&str>, prompt: &str, theme: Theme) -> String {
    let warning = warning.map(|text| format_line(Tone::Warn, text.to_owned(), theme));
    let prompt = format!("{}:", sanitize(prompt));

    format!(
        "{}{} ",
        warning.unwrap_or_default(),
        theme.paint(Role::Strong, &prompt)
    )
}

fn format_choose_prompt(count: usize, theme: Theme) -> String {
    format_question("Which one is it?", &format!("1-{count}"), theme)
}

fn format_choose(question: &str, items: &[String], theme: Theme) -> String {
    let mut out = format!("{}\n", theme.paint(Role::Strong, &sanitize(question)));

    for (n, item) in (1..).zip(items) {
        let n = theme.paint_mark(Role::Accent, &format!("{n})"));
        out.push_str(&format!("  {n} {}\n", sanitize(item)));
    }

    out.push_str(&format_choose_prompt(items.len(), theme));
    out
}

fn format_login_guide(url: &str, theme: Theme) -> String {
    let strong = |text| theme.paint(Role::Strong, text);
    let dim = |text| theme.paint(Role::Dim, text);
    let step = |text| theme.paint_mark(Role::Accent, text);

    format!(
        "{title} {why}\n\n\
         \x20\x20{one} Open:\n\
         \x20\x20\x20\x20\x20{url}\n\
         \x20\x20{two} Keep {public} selected — no extra\n\
         \x20\x20\x20\x20\x20permissions are needed to list and download public releases.\n\
         \x20\x20\x20\x20\x20{private}\n\
         \x20\x20\x20\x20\x20{contents}\n\
         \x20\x20{three} Set an expiration and click {generate}.\n\
         \x20\x20{four} Paste the token below {hidden}:\n\n",
        title = strong("Create a read-only GitHub token"),
        why = dim("(raises rate limit from 60 to 5,000 req/hr):"),
        one = step("1."),
        url = theme.paint(Role::Link, &sanitize(url)),
        two = step("2."),
        public = strong("\"Public Repositories (read-only)\""),
        private = dim("(For private repos, choose \"Only select repositories\" with"),
        contents = dim("Contents: Read-only.)"),
        three = step("3."),
        generate = strong("\"Generate token\""),
        four = step("4."),
        hidden = dim("(input is hidden)"),
    )
}

/// Format the multi-line stow confirmation prompt for an archive without
/// discovered entrypoints.
fn format_stow_prompt(file: &str, package: &str, theme: Theme) -> String {
    let warning = format!("no entrypoints found in {file}");
    let hint = format!("add them later with `stuva entry add {package} <path>`");

    format!(
        "{}{}{}",
        format_line(Tone::Warn, warning, theme),
        format_line(Tone::Hint, hint, theme),
        format_question("Stow it anyway?", "Y/n", theme)
    )
}

/// Make text from elsewhere safe to write to a terminal.
pub fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\t' => ' ',
            c if c.is_control() => '\u{fffd}',
            c => c,
        })
        .collect()
}

/// Format a number of bytes.
pub fn bytes(n: u64) -> String {
    const UNITS: &[&str] = &["KiB", "MiB", "GiB", "TiB"];

    let mut value = n as f64;
    let mut unit = "B";

    for next in UNITS {
        // What would be rounded up to 1024.
        if value < 1023.95 {
            break;
        }

        value /= 1024.0;
        unit = next;
    }

    if unit == "B" {
        format!("{n} B")
    } else {
        format!("{value:.1} {unit}")
    }
}

/// Format how long something took.
pub fn duration(d: Duration) -> String {
    let secs = d.as_secs();

    match secs {
        0 => format!("{}ms", d.as_millis()),
        1..60 => format!("{:.1}s", d.as_secs_f64()),
        _ => format!("{}m{:02}s", secs / 60, secs % 60),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        Theme, bytes, duration, format_choose, format_confirm, format_line_prompt,
        format_login_guide, format_stow_prompt, format_windows_prompt, sanitize,
    };

    #[test]
    fn formats() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1024), "1.0 KiB");
        assert_eq!(bytes(1024 * 1024 - 1), "1.0 MiB");
        assert_eq!(bytes(5 * 1024 * 1024 / 2), "2.5 MiB");
        assert_eq!(bytes(u64::MAX), "16777216.0 TiB");
        assert_eq!(duration(Duration::from_millis(340)), "340ms");
        assert_eq!(duration(Duration::from_millis(1340)), "1.3s");
        assert_eq!(duration(Duration::from_secs(61)), "1m01s");
        assert_eq!(sanitize("a\x1b[31mb"), "a\u{fffd}[31mb");
    }

    #[test]
    fn stow_prompt_layout() {
        let plain = format_stow_prompt("app-1.0.tar.gz", "app", Theme::PLAIN);
        assert_eq!(
            plain,
            "warning: no entrypoints found in app-1.0.tar.gz\nHint: add them later with `stuva entry add app <path>`\nStow it anyway? [Y/n] "
        );

        let colored = format_stow_prompt("app\x1b[31m.tar", "app\nname", Theme::COLOR);
        assert!(colored.contains("\x1b[1;38;5;3mwarning: \x1b[0m"));
        assert!(
            colored.contains(
                "\x1b[38;5;6madd them later with `stuva entry add app name <path>`\x1b[0m"
            )
        );
        assert!(colored.contains("app\u{fffd}[31m.tar"));
        assert_eq!(colored.lines().count(), 3);
    }

    #[test]
    fn prompt_styles() {
        assert_eq!(
            format_confirm("Continue?", Theme::PLAIN),
            "Continue? [y/N] "
        );
        assert_eq!(
            format_confirm("Continue?", Theme::COLOR),
            "\x1b[1mContinue?\x1b[0m \x1b[2m[y/N]\x1b[0m "
        );

        let win_plain = format_windows_prompt("app.zip", "x86_64-linux", Theme::PLAIN);
        assert_eq!(
            win_plain,
            "warning: app.zip is for Windows, not x86_64-linux\nInstall it to be run through Wine? [y/N] "
        );
        let win_color = format_windows_prompt("app.zip", "x86_64-linux", Theme::COLOR);
        assert!(win_color.contains("\x1b[1;38;5;3mwarning: \x1b[0m"));
        assert_eq!(win_color.lines().count(), 2);

        let items = vec![String::from("one"), String::from("two")];
        assert_eq!(
            format_choose("Pick:", &items, Theme::PLAIN),
            "Pick:\n  1) one\n  2) two\nWhich one is it? [1-2] "
        );
        assert!(
            format_choose("Pick:", &items, Theme::COLOR).contains("\x1b[1;38;5;6m1)\x1b[0m one")
        );

        assert_eq!(
            format_line_prompt(Some("missing version"), "Version", Theme::PLAIN),
            "warning: missing version\nVersion: "
        );
        assert!(
            format_line_prompt(Some("missing version"), "Version", Theme::COLOR)
                .contains("\x1b[1;38;5;3mwarning: \x1b[0m")
        );

        let guide = format_login_guide("https://example.test/token", Theme::COLOR);
        assert!(guide.contains("\x1b[4;38;5;6mhttps://example.test/token\x1b[0m"));
        assert!(guide.contains("Public Repositories (read-only)"));
    }
}
