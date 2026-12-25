//! `larry` with no arguments: the human frontend (larry#239). The Director,
//! 2026-11-16: "all changes will be routed through a completed human frontend
//! (in tui, then Mac app then iOS and android apps)".
//!
//! One full-screen frame on the alternate screen: a phone-shaped chat column on
//! the left runs real terminal sessions (`executor::run_session`) and asks the
//! person before every command; the rest of a wide screen is kept for artifacts.
//! The machine in `app` holds all state and reads no clock; this driver owns
//! the terminal (raw mode, bracketed paste, the alternate screen, restored on
//! every exit path by `Terminal`'s drop), ends on SIGTERM, SIGHUP or the end of
//! input (`stop`), feeds it keys, sizes, ticks and the session's events, and
//! writes only the cells each frame changed (`buffer`).

mod app;
mod ask;
mod buffer;
mod cells;
mod composer;
mod export;
mod jobs;
mod layout;
mod mcp;
mod paint;
mod pane;
mod pending;
mod rows;
mod session_store;
mod sessions;
#[cfg(test)]
mod sim_parts;
#[cfg(test)]
mod sim_queue;
#[cfg(test)]
mod sim_tui;
mod stop;
mod style;
mod worker;
mod workspace;

#[cfg(test)]
#[path = "tui/sim_workspace.rs"]
mod workspace_sim;

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal;
use lgwks_macros::Error;
use lgwks_runtime::rt::sync::CancellationToken;

use crate::executor::{ExecError, Isolation, Settings, home_of, process_env, workspace_view};
use app::{App, Effect, Input, Key};
use buffer::{Frame, render};
use cells::{Entry, Header};
#[cfg(test)]
pub(crate) use export::ExportError;
use session_store::SessionStore;
use stop::{Stop, Watch};
use style::Style;
use worker::{Ended, Event, Worker};
use workspace::WorkspaceCommand;

/// How long the loop waits for a key while a session runs: the spinner's step.
const BUSY_WAIT: Duration = Duration::from_millis(100);
/// How long the loop waits for a key while idle; nothing repaints meanwhile.
const IDLE_WAIT: Duration = Duration::from_secs(1);
/// Columns of the reason `/status` gives for commands that are off.
const STATUS_REASON: usize = 100;
/// Session events one loop turn takes before it paints, so a burst cannot starve keys.
const EVENTS_PER_TURN: usize = worker::EVENTS;

/// Why the frontend stopped.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TuiError {
    /// The terminal refused raw mode, a size, a read or a write.
    #[error("terminal: {0}")]
    Terminal(#[source] io::Error),
    /// The working directory could not be read.
    #[error("working directory: {0}")]
    Directory(#[source] io::Error),
    /// The session running at quit had stopped on a panic; the text names it (larry#412).
    #[error("session: {0}")]
    Session(String),
    /// The process could not register its stop signals or its input watch.
    #[error("signal: {0}")]
    Signal(#[source] io::Error),
    /// The terminal could not register or join its signal watcher.
    #[error("signal watcher: {0}")]
    SignalWatcher(String),
    /// Standard input is a file, a pipe or `/dev/null`: no person can answer there (larry#573).
    #[error(
        "standard input is not a terminal; run `larry` in a terminal, or `larry help` for the other commands"
    )]
    NotATerminal,
    /// The terminal under the frame closed: no key will come again (larry#573).
    #[error("terminal input ended")]
    InputEnded,
}

/// The terminal in raw mode on the alternate screen; dropping it restores both.
struct Terminal {
    /// Standard output.
    out: io::Stdout,
    /// Whether the terminal is still in raw mode.
    raw: bool,
}

/// What entering the frame writes: the alternate screen, bracketed paste, no cursor.
const ENTER: &[u8] = b"\x1b[?1049h\x1b[?2004h\x1b[?25l";
/// What leaving writes: plain style, the cursor, no paste mode, the main screen.
const LEAVE: &[u8] = b"\x1b[0m\x1b[?25h\x1b[?2004l\x1b[?1049l";

impl Terminal {
    /// Enters raw mode and the alternate screen.
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let mut held = Self {
            out: io::stdout(),
            raw: true,
        };
        held.out.write_all(ENTER)?;
        held.out.flush()?;
        Ok(held)
    }

    /// Writes `bytes` and flushes.
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.out.flush()
    }

    /// Leaves the alternate screen and raw mode, reporting a failure.
    fn leave(&mut self) -> io::Result<()> {
        if !self.raw {
            return Ok(());
        }
        self.raw = false;
        let written = self.write(LEAVE);
        terminal::disable_raw_mode().and(written)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // Every exit path but `leave` lands here: an error return or an unwind.
        // A terminal that cannot be written any more has nothing left to restore.
        if self.leave().is_err() {
            self.raw = false;
        }
    }
}

/// The frame's key for a terminal key, if it has one.
fn key(event: KeyEvent) -> Option<Key> {
    if event.kind == KeyEventKind::Release {
        return None;
    }
    let control = event.modifiers.contains(KeyModifiers::CONTROL);
    let alt = event.modifiers.contains(KeyModifiers::ALT);
    let shift = event.modifiers.contains(KeyModifiers::SHIFT);
    Some(match event.code {
        KeyCode::Char(character) if control => match character {
            'c' => Key::Interrupt,
            'd' => Key::EndOfInput,
            'u' => Key::KillStart,
            'k' => Key::KillEnd,
            'w' => Key::KillWord,
            'a' => Key::Home,
            'e' => Key::End,
            'j' => Key::NewLine,
            'h' => Key::Backspace,
            _ => return None,
        },
        KeyCode::Char(character) => Key::Char(character),
        KeyCode::Enter if alt || shift => Key::NewLine,
        KeyCode::Enter => Key::Enter,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Tab => Key::Tab,
        KeyCode::Esc => Key::Esc,
        KeyCode::BackTab
        | KeyCode::Insert
        | KeyCode::F(_)
        | KeyCode::Null
        | KeyCode::CapsLock
        | KeyCode::ScrollLock
        | KeyCode::NumLock
        | KeyCode::PrintScreen
        | KeyCode::Pause
        | KeyCode::Menu
        | KeyCode::KeypadBegin
        | KeyCode::Media(_)
        | KeyCode::Modifier(_) => return None,
    })
}

/// `path` with the home directory written `~`.
fn tilde(path: &Path, home: Option<&str>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => String::from("~"),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

/// The welcome box and the `/status` lines for `settings` in `cwd`.
fn header(
    settings: &Result<Settings, ExecError>,
    cwd: &Path,
    home: Option<&str>,
) -> (Header, Vec<String>) {
    let directory = tilde(cwd, home);
    let (model, blocked) = match *settings {
        Ok(ref settings) => {
            let model = match settings
                .ledger()
                .and_then(|ledger| settings.route(&ledger, None))
            {
                Ok(route) => Ok(route.model().to_owned()),
                Err(cause) => Err(format!("none ({cause})")),
            };
            (model, Isolation::workspace().blocked(settings))
        }
        Err(ref cause) => (Err(String::from("none")), Some(cause.to_string())),
    };
    let status = vec![
        format!(
            "model: {}",
            match model {
                Ok(ref name) => name.as_str(),
                Err(ref why) => why.as_str(),
            }
        ),
        format!("directory: {directory}"),
        match blocked {
            Some(ref why) => format!(
                "commands: off ({})",
                style::ellipsize(&style::sanitize(why, false), STATUS_REASON)
            ),
            None => String::from("commands: asked before each one, run in an isolated copy"),
        },
    ];
    let header = Header {
        version: String::from(env!("CARGO_PKG_VERSION")),
        model,
        directory,
        blocked,
    };
    (header, status)
}

/// Runs the frontend until the person quits.
///
/// # Errors
///
/// [`TuiError`] when the terminal or the working directory fails, or when the
/// session still running at quit had stopped on a panic; every other failure of
/// a session is shown in the frame, never returned.
pub fn run() -> Result<(), TuiError> {
    // crossterm reads `/dev/tty` when stdin is no terminal, so a redirected `larry` would read
    // the person's keys behind their redirect, or run on where no one can answer (larry#573).
    if !io::stdin().is_terminal() {
        return Err(TuiError::NotATerminal);
    }
    let cwd = std::env::current_dir().map_err(TuiError::Directory)?;
    // A refused environment is the settings' error, shown in the welcome box.
    let (settings, home) = match process_env() {
        Ok(read) => {
            let home = home_of(&read);
            (Settings::from_env(read), home)
        }
        Err(cause) => (Err(cause), None),
    };
    let (welcome, status) = header(&settings, &cwd, home.as_deref());
    let model = match welcome.model {
        Ok(ref name) => name.clone(),
        Err(ref why) => format!("none ({why})"),
    };
    let (width, height) = terminal::size().map_err(TuiError::Terminal)?;
    let mut app = App::new(welcome, status, usize::from(width), usize::from(height));
    let mut store = SessionStore::open(&settings, &cwd, &model);
    store.adopt(&mut app);
    let watch = Watch::register().map_err(TuiError::Signal)?;
    // Declared before the terminal, so an unwind restores the screen before the worker's
    // drop reaps the session, and a listing's drop ends its servers.
    let mut worker: Option<Worker> = None;
    let mut listing: Option<mcp::Listing> = None;
    let mut work = workspace::Front::new();
    let mut screen = Terminal::enter().map_err(TuiError::Terminal)?;
    let stopped = Arc::new(AtomicBool::new(false));
    let done = CancellationToken::new();
    let (outcome, watched) = std::thread::scope(|scope| {
        let watcher_stopped = Arc::clone(&stopped);
        let watcher_done = done.clone();
        let watcher = scope.spawn(move || watch.wait(&watcher_stopped, &watcher_done));
        let outcome = drive(
            &mut app,
            &mut screen,
            (&mut worker, &mut listing, &mut work),
            &settings,
            &cwd,
            &mut store,
            &stopped,
        );
        done.cancel();
        let watched = watcher
            .join()
            .map_err(|panic| TuiError::SignalWatcher(crate::panic_text(&*panic)));
        (outcome, watched)
    });
    // The real stdin is back before `leave`, whose mode change acts on it. An ended input is
    // named ahead of whatever the closed terminal then refused. What was watched is kept to the
    // end, so that on Windows a second stop does not cut the way out; a Ctrl-C may once the screen
    // is back.
    let mut kept = None;
    let ended = watched.and_then(|watched| match kept.insert(watched).restore() {
        #[cfg(unix)]
        Ok(Stop::InputEnded) => Err(TuiError::InputEnded),
        Ok(Stop::Signal | Stop::Done) => Ok(()),
        Err(cause) => Err(TuiError::Terminal(cause)),
    });
    let leave = || {
        let left = screen.leave();
        #[cfg(windows)]
        if let Some(ref mut watched) = kept {
            watched.release_interrupt();
        }
        left
    };
    // Every return reaps the session here, so its panic is reported, never dropped (larry#412).
    let (left, session) = close(leave, worker.take());
    drop(kept);
    let session = match session {
        Some(why) => Err(TuiError::Session(why)),
        None => Ok(()),
    };
    ended
        .and(outcome)
        .and(session)
        .and(left.map_err(TuiError::Terminal))
}

/// Restores the terminal with `restore`, then stops and reaps the session: the person has their
/// screen back before anything is waited on (larry#522).
fn close<Fault>(
    restore: impl FnOnce() -> Result<(), Fault>,
    worker: Option<Worker>,
) -> (Result<(), Fault>, Option<String>) {
    let restored = restore();
    (restored, worker.and_then(Worker::finish))
}

/// How long one turn waits for a key: the short step while a session or a listing runs.
fn pace(busy: bool, listing: bool) -> Duration {
    if busy || listing {
        BUSY_WAIT
    } else {
        IDLE_WAIT
    }
}

/// The loop: paint, wait for a key or a tick, take the session's events and a finished
/// listing, act.
fn drive(
    app: &mut App,
    screen: &mut Terminal,
    (worker, listing, work): (
        &mut Option<Worker>,
        &mut Option<mcp::Listing>,
        &mut workspace::Front,
    ),
    settings: &Result<Settings, ExecError>,
    cwd: &Path,
    store: &mut SessionStore,
    stopped: &AtomicBool,
) -> Result<(), TuiError> {
    let clock = Instant::now();
    let mut shown: Option<Frame> = None;
    let mut bytes = Vec::new();
    loop {
        if stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        let frame = app.draw();
        bytes.clear();
        render(shown.as_ref(), &frame, &mut bytes);
        if !bytes.is_empty() {
            screen.write(&bytes).map_err(TuiError::Terminal)?;
        }
        shown = Some(frame);
        let wait = pace(app.busy(), listing.is_some());
        let mut effects = Vec::new();
        // Only a key, a paste, a resize or a session event is a turn; a tick
        // changes nothing the session row holds.
        let mut turn = false;
        if event::poll(wait).map_err(TuiError::Terminal)? {
            let input = match event::read().map_err(TuiError::Terminal)? {
                TermEvent::Key(pressed) => key(pressed).map(Input::Key),
                TermEvent::Paste(text) => Some(Input::Paste(text)),
                TermEvent::Resize(columns, rows) => {
                    Some(Input::Resize(usize::from(columns), usize::from(rows)))
                }
                TermEvent::FocusGained | TermEvent::FocusLost | TermEvent::Mouse(_) => None,
            };
            if let Some(input) = input {
                effects.extend(app.handle(input));
                turn = true;
            }
        }
        for _ in 0..EVENTS_PER_TURN {
            let Some(event) = worker.as_mut().and_then(Worker::next) else {
                break;
            };
            let last = matches!(event, Event::Ended(_));
            effects.extend(app.handle(Input::Worker(event)));
            turn = true;
            if last {
                // The session ended: reap its thread now.
                *worker = None;
            }
        }
        if let Some(rows) = listing.as_mut().and_then(mcp::Listing::take) {
            *listing = None;
            effects.extend(app.handle(Input::Listed(rows)));
            turn = true;
        }
        effects.extend(app.handle(Input::Tick(clock.elapsed())));
        let mut quit = false;
        for effect in effects {
            match effect {
                // The turn that quits is still saved below, then the loop ends.
                Effect::Quit => {
                    quit = true;
                    break;
                }
                Effect::Start(instruction) => {
                    let (dir, always) = (cwd.to_path_buf(), app.always());
                    *worker = start(app, settings, |settings| {
                        Worker::spawn(instruction, dir, settings, Isolation::workspace(), always)
                    });
                }
                Effect::Init => {
                    let dir = cwd.to_path_buf();
                    *worker = start(app, settings, |settings| Worker::init(dir, settings));
                }
                Effect::Decide(decision) => {
                    if let Some(running) = worker.as_ref() {
                        running.decide(decision);
                    }
                }
                Effect::Interrupt => {
                    if let Some(running) = worker.as_ref() {
                        running.interrupt();
                    }
                }
                Effect::Session(command) => store.command(app, command),
                Effect::Export(target) => store.export(app, &target),
                Effect::Skills(words) => store.skills(app, &words),
                Effect::Workspace(command) => workspace_ask(app, work, command),
                // A listing under way answers this ask too.
                Effect::Mcp if listing.is_none() => match mcp::Listing::start() {
                    Ok(started) => *listing = Some(started),
                    Err(cause) => {
                        let why = format!("mcp: the listing could not start: {cause}");
                        app.handle(Input::Listed(vec![why]));
                    }
                },
                Effect::Mcp => {}
            }
        }
        if turn {
            store.save_app(app);
        }
        if quit {
            return Ok(());
        }
    }
}

/// Starts the task `spawn` runs, or tells the frame why it cannot.
fn start(
    app: &mut App,
    settings: &Result<Settings, ExecError>,
    spawn: impl FnOnce(Settings) -> io::Result<Worker>,
) -> Option<Worker> {
    let failed = match *settings {
        Ok(ref settings) => match spawn(settings.clone()) {
            Ok(running) => return Some(running),
            Err(cause) => format!("Larry could not start the session: {cause}"),
        },
        Err(ref cause) => cause.to_string(),
    };
    app.handle(Input::Worker(Event::Ended(Ended::Failed(failed))));
    None
}

/// Answers `/work`: the listing re-reads the tenant's live rows (the one read here);
/// a continue needs none, the view generation it continues is the one the list showed
/// (larry#484, ADR 0258).
fn workspace_ask(app: &mut App, work: &mut workspace::Front, command: WorkspaceCommand) {
    let read = match process_env() {
        Ok(read) => read,
        Err(cause) => {
            app.push(Entry::Notice(Style::BAD, format!("/work: {cause}")));
            return;
        }
    };
    match command {
        WorkspaceCommand::Continue(number) => work.continued(app, number),
        WorkspaceCommand::List => {
            let name = read("LARRY_TENANT").filter(|value| !value.is_empty());
            match workspace_view::snapshot(&read) {
                Ok((tenant, rows)) => work.listed(app, name.as_deref(), &tenant, &rows),
                Err(cause) => app.push(Entry::Notice(Style::BAD, format!("/work: {cause}"))),
            }
        }
    }
}
