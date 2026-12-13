//! Feedback while work is in progress.
//!
//! Everything which wants to tell the user something goes through a [`Ui`],
//! which owns the terminal on a thread of its own. Work is represented by a
//! [`Task`], and what is logged through [`tracing`] arrives here as well (see
//! [`crate::logging`]), so nothing ever writes over anything else.
//!
//! When the output is a terminal, tasks are shown with spinners and progress
//! bars at the bottom of it, while what is done and logged scrolls by above
//! them. Otherwise only the latter is written, one line at a time.

mod picker;
mod render;
mod term;
mod theme;

pub use self::picker::{AssetItem, PickedAsset, PickedRelease, ReleaseItem};
pub use self::theme::{Role, Theme};

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use self::term::Term;
use crate::error;

/// How often what is shown is updated.
const TICK: Duration = Duration::from_millis(80);

/// What a line that is written tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Done,
    Failed,
    Error,
    Warn,
    Info,
    /// What can be done next.
    Hint,
    Debug,
    Trace,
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
    fn hint(text: String) -> Self {
        Self {
            tone: Tone::Hint,
            origin: None,
            text,
        }
    }

    /// What is written to a terminal, or to something else with a theme that is
    /// plain.
    pub(crate) fn painted(&self, theme: Theme) -> String {
        render::painted(self, theme)
    }
}

enum Event {
    /// Lines which belong together.
    Lines(Vec<Line>),
    Start(Arc<State>),
    End(u64),
    /// Leave the terminal alone until told to resume, and tell when that is.
    Pause(Sender<()>),
    Resume,
    Close,
}

/// How far along a task is.
struct Phase {
    /// What is being done, such as `Downloading`.
    verb: &'static str,
    started: Instant,
    /// Whether what is counted are bytes, for which a rate makes sense.
    bytes: bool,
}

/// The state of a task, shared with the thread which shows it.
struct State {
    id: u64,
    subject: Mutex<String>,
    phase: Mutex<Phase>,
    done: AtomicU64,
    /// Zero if it is not known.
    total: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A handle to what is shown to the user.
#[derive(Clone)]
pub struct Ui {
    shared: Arc<Shared>,
}

/// Where things are written.
struct Output {
    out: Mutex<Box<dyn Write + Send>>,
    err: Mutex<Box<dyn Write + Send>>,
    /// What that which is written to each of them looks like.
    out_theme: Theme,
    err_theme: Theme,
}

impl Output {
    /// Something which is not a terminal.
    fn plain(out: impl Write + Send + 'static, err: impl Write + Send + 'static) -> Self {
        Self {
            out: Mutex::new(Box::new(out)),
            err: Mutex::new(Box::new(err)),
            out_theme: Theme::PLAIN,
            err_theme: Theme::PLAIN,
        }
    }

    fn line(&self, line: &Line) {
        // There is nowhere left to report it if this fails.
        _ = writeln!(lock(&self.err), "{}", render::painted(line, self.err_theme));
    }

    fn lines(&self, lines: &mut VecDeque<Line>) {
        for line in lines.drain(..) {
            self.line(&line);
        }
    }
}

/// Where answers to questions come from.
type Input = Box<dyn BufRead + Send>;

struct Shared {
    output: Arc<Output>,
    /// Set if there is someone to ask.
    input: Option<Mutex<Input>>,
    /// Whether stdin, stdout and stderr are a real terminal and `--plain` was
    /// not passed.
    interactive: bool,
    tx: Sender<Event>,
    ids: AtomicU64,
    /// Whether to leave out the details of what is done.
    quiet: AtomicBool,
    /// Whether what is done is not really being done.
    dry_run: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Ui {
    /// Construct a new ui. Unless `plain` is set it is interactive if it has a
    /// terminal to itself.
    pub fn new(plain: bool) -> Self {
        // Both have to be the terminal: the ui is drawn to standard error, but
        // asking the terminal where the cursor is goes over standard output.
        let interactive = !plain
            && io::stdout().is_terminal()
            && io::stderr().is_terminal()
            && std::env::var_os("TERM").is_none_or(|term| term != "dumb");

        let out_theme = Theme::new(!plain && io::stdout().is_terminal());
        let err_theme = Theme::new(!plain && io::stderr().is_terminal());

        // Questions are written to standard error.
        let asks = io::stdin().is_terminal() && io::stderr().is_terminal();
        let input = asks.then(|| Box::new(BufReader::new(io::stdin())) as Input);

        let output = Output {
            out: Mutex::new(Box::new(io::stdout())),
            err: Mutex::new(Box::new(io::stderr())),
            out_theme,
            err_theme,
        };

        Self::start(interactive, output, input)
    }

    /// Construct a ui which is not interactive, and writes to what is given
    /// rather than to standard output and standard error.
    pub fn with_output(out: impl Write + Send + 'static, err: impl Write + Send + 'static) -> Self {
        Self::start(false, Output::plain(out, err), None)
    }

    /// The same as [`Ui::with_output`], with the answers to anything that is
    /// asked being read from `input`.
    pub fn with_answers(
        out: impl Write + Send + 'static,
        err: impl Write + Send + 'static,
        input: impl BufRead + Send + 'static,
    ) -> Self {
        Self::start(false, Output::plain(out, err), Some(Box::new(input)))
    }

    fn start(interactive: bool, output: Output, input: Option<Input>) -> Self {
        let output = Arc::new(output);
        let shared = output.clone();
        let (tx, rx) = mpsc::channel();

        // Failing to start the thread leaves nothing to receive what is sent,
        // in which case lines are written directly.
        let thread = thread::Builder::new()
            .name(String::from("ui"))
            .spawn(move || run(&rx, interactive, &shared))
            .ok();

        Self {
            shared: Arc::new(Shared {
                output,
                interactive: interactive && input.is_some(),
                input: input.map(Mutex::new),
                tx,
                ids: AtomicU64::new(0),
                quiet: AtomicBool::new(false),
                dry_run: AtomicBool::new(false),
                thread: Mutex::new(thread),
            }),
        }
    }

    /// Write a line.
    pub(crate) fn line(&self, line: Line) {
        self.lines(vec![line]);
    }

    /// Write lines without anything else in between them.
    fn lines(&self, lines: Vec<Line>) {
        if let Err(mpsc::SendError(Event::Lines(lines))) = self.shared.tx.send(Event::Lines(lines))
        {
            self.shared.output.lines(&mut lines.into());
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
        let mut text = text.into();

        if self.shared.dry_run.load(Ordering::Relaxed) {
            text.insert_str(0, "Dry run: ");
        }

        let mut lines = vec![Line {
            tone: Tone::Done,
            origin: None,
            text,
        }];

        if !self.shared.quiet.load(Ordering::Relaxed) {
            lines.extend(details);
        }

        self.lines(lines);
    }

    /// Write the result of a command, where there might not be anyone left to
    /// read it. The ui has to be closed.
    pub(crate) fn print(&self, text: &str) {
        self.print_bytes(text.as_bytes());
    }

    /// The same for what does not have to be text, such as paths.
    pub(crate) fn print_bytes(&self, data: &[u8]) {
        let mut out = lock(&self.shared.output.out);
        _ = out.write_all(data).and_then(|()| out.flush());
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
        let (tx, rx) = mpsc::channel();

        if self.shared.tx.send(Event::Pause(tx)).is_ok() {
            _ = rx.recv();
        }

        let result = picker::run(title, tag, items, initial_selected, self.theme());

        _ = self.shared.tx.send(Event::Resume);
        result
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
        let (tx, rx) = mpsc::channel();

        if self.shared.tx.send(Event::Pause(tx)).is_ok() {
            _ = rx.recv();
        }

        let result = picker::run_release(title, items, initial_selected, self.theme());

        _ = self.shared.tx.send(Event::Resume);
        result
    }

    /// Write plain text to standard error, pausing active tasks first.
    pub(crate) fn write_err(&self, text: &str) {
        let (tx, rx) = mpsc::channel();

        if self.shared.tx.send(Event::Pause(tx)).is_ok() {
            _ = rx.recv();
        }

        {
            let mut err = lock(&self.shared.output.err);
            _ = err.write_all(text.as_bytes()).and_then(|()| err.flush());
        }

        _ = self.shared.tx.send(Event::Resume);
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
            let (tx, rx) = mpsc::channel();

            if self.shared.tx.send(Event::Pause(tx)).is_ok() {
                _ = rx.recv();
            }

            let result = read_secret_tty(&styled, &self.shared.output.err);

            _ = self.shared.tx.send(Event::Resume);
            return result;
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
        let (tx, rx) = mpsc::channel();

        if self.shared.tx.send(Event::Pause(tx)).is_ok() {
            _ = rx.recv();
        }

        let out = f();
        _ = self.shared.tx.send(Event::Resume);
        out
    }

    /// The theme of what is written to standard error, as questions are.
    pub(crate) fn theme(&self) -> Theme {
        self.shared.output.err_theme
    }

    /// The theme of what is written to standard output, for [`Ui::print`].
    pub(crate) fn out_theme(&self) -> Theme {
        self.shared.output.out_theme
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
        let (tx, rx) = mpsc::channel();

        // Fails once nothing is being shown, which is just as well.
        if self.shared.tx.send(Event::Pause(tx)).is_ok() {
            _ = rx.recv();
        }

        let result = f(&mut |text| {
            {
                let mut err = lock(&self.shared.output.err);
                write!(err, "{text}").and_then(|()| err.flush())?;
            }

            let mut answer = String::new();
            let read = input.read_line(&mut answer)?;
            Ok((read > 0).then(|| answer.trim().to_owned()))
        });

        _ = self.shared.tx.send(Event::Resume);
        result.map(Some)
    }

    /// Stop showing things and write an error, which can be several lines
    /// long. What can be done about it comes last.
    pub fn error(&self, error: &anyhow::Error) {
        self.close();

        let text = format!("{error:#}");
        let text = text.lines().map(sanitize).collect::<Vec<_>>().join("\n");
        let prefix = self.theme().paint_mark(Role::Bad, "error:");
        _ = writeln!(lock(&self.shared.output.err), "{prefix} {text}");

        for hint in error::hints(error.as_ref()) {
            self.shared.output.line(&Line::hint(hint));
        }
    }

    /// Start a task, which is shown for as long as it is kept around.
    pub(crate) fn task(&self, verb: &'static str, subject: impl Into<String>) -> Task {
        let state = Arc::new(State {
            id: self.shared.ids.fetch_add(1, Ordering::Relaxed),
            subject: Mutex::new(subject.into()),
            phase: Mutex::new(Phase {
                verb,
                started: Instant::now(),
                bytes: false,
            }),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
        });

        _ = self.shared.tx.send(Event::Start(state.clone()));

        Task {
            ui: self.clone(),
            state,
        }
    }

    /// Stop showing things, leaving the terminal as it was found. Lines are
    /// written directly from here on.
    pub fn close(&self) {
        _ = self.shared.tx.send(Event::Close);

        if let Some(thread) = lock(&self.shared.thread).take() {
            _ = thread.join();
        }
    }
}

/// Something that takes a while.
pub struct Task {
    ui: Ui,
    state: Arc<State>,
}

impl Task {
    /// Change who or what the task is about.
    pub fn subject(&self, subject: impl Into<String>) {
        *lock(&self.state.subject) = subject.into();
    }

    /// Move on to something else, the extent of which is not known.
    pub fn phase(&self, verb: &'static str) {
        self.enter(verb, 0, false);
    }

    /// Move on to something that deals with a number of things.
    pub fn items(&self, verb: &'static str, total: usize) {
        self.enter(verb, total as u64, false);
    }

    /// Move on to something that deals with a number of bytes, which is zero
    /// if it is not known.
    pub fn bytes(&self, verb: &'static str, total: u64) {
        self.enter(verb, total, true);
    }

    fn enter(&self, verb: &'static str, total: u64, bytes: bool) {
        let mut phase = lock(&self.state.phase);
        self.state.done.store(0, Ordering::Relaxed);
        self.state.total.store(total, Ordering::Relaxed);
        *phase = Phase {
            verb,
            started: Instant::now(),
            bytes,
        };
    }

    /// Count some progress.
    pub fn advance(&self, amount: u64) {
        self.state.done.fetch_add(amount, Ordering::Relaxed);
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
        self.ui.done_with(text, details);
    }

    /// Tell that something has been put in the cache, which it is even if
    /// nothing else is changed.
    pub fn fetched(&self, text: impl Into<String>) {
        self.ui.line(Line {
            tone: Tone::Done,
            origin: None,
            text: text.into(),
        });
    }

    /// Tell that the task failed.
    pub fn failed(&self, text: impl Into<String>) {
        self.ui.line(Line {
            tone: Tone::Failed,
            origin: None,
            text: text.into(),
        });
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
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        _ = self.ui.shared.tx.send(Event::End(self.state.id));
    }
}

/// The main loop of the thread which owns the terminal.
fn run(rx: &Receiver<Event>, interactive: bool, output: &Output) {
    let mut tasks = Vec::<Arc<State>>::new();
    let mut lines = VecDeque::new();
    let mut interactive = interactive;
    let mut term = None::<Term>;
    let started = Instant::now();
    let mut drawn = None::<Instant>;
    let mut paused = false;

    loop {
        let event = if term.is_some() {
            let wait = drawn.map_or(Duration::ZERO, |at| TICK.saturating_sub(at.elapsed()));

            match rx.recv_timeout(wait) {
                Ok(event) => Some(event),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(event) => Some(event),
                Err(..) => break,
            }
        };

        let due = event.is_none();

        match event {
            Some(Event::Lines(new)) => lines.extend(new),
            Some(Event::Start(task)) => tasks.push(task),
            Some(Event::End(id)) => tasks.retain(|task| task.id != id),
            Some(Event::Pause(ready)) => {
                if let Some(mut term) = term.take() {
                    _ = term.insert(&mut lines);
                    _ = term.close();
                }

                output.lines(&mut lines);
                paused = true;
                _ = ready.send(());
            }
            Some(Event::Resume) => paused = false,
            Some(Event::Close) => break,
            None => {}
        }

        if paused {
            continue;
        }

        if interactive && term.is_none() && !tasks.is_empty() {
            // Not being able to is not worth failing over, or telling anyone
            // about.
            term = Term::open(output.err_theme).ok();
            interactive = term.is_some();
        }

        let Some(open) = &mut term else {
            output.lines(&mut lines);
            continue;
        };

        // Lines are held back until it is time to draw, so that a flood of them
        // does not make the terminal fall behind.
        if !due && drawn.is_some_and(|at| at.elapsed() < TICK) {
            continue;
        }

        let result = open.update(&mut lines, &tasks, started.elapsed());
        drawn = Some(Instant::now());

        if result.is_err() {
            // The terminal is gone, or does something unexpected.
            term = None;
            interactive = false;
            output.lines(&mut lines);
        }
    }

    if paused {
        // Interrupted in the middle of a question.
        _ = writeln!(lock(&output.err));
    }

    if let Some(mut term) = term {
        _ = term.insert(&mut lines);
        _ = term.close();
    }

    output.lines(&mut lines);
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
