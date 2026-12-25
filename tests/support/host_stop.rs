//! Tells a host a test started to stop (larry#1091, ADR 0275): `kill` on Unix, and on Windows the
//! console's stop events. The standard library sends none of those, and the call that does is
//! foreign code, which this repository forbids. So a PowerShell of the test's own compiles the few
//! lines below and asks the system on its behalf. It starts at a test's first stop, serves the tests
//! that run beside that one too, and ends with the last of them, so no process outlives its test.
//! The two talk over a loopback port: PowerShell keeps its standard input to itself.

use std::error::Error;

#[cfg(windows)]
pub(crate) use console::{Event, ready, send, send_signal, stoppable};

/// Sends the host `pid` a `signal` (`TERM`, `HUP`, `KILL` and the like) without waiting.
#[cfg(unix)]
pub(crate) fn send_signal(pid: u32, signal: &str) -> Result<(), Box<dyn Error>> {
    let sent = std::process::Command::new("kill")
        .arg(format!("-{signal}"))
        .arg(pid.to_string())
        .status()?;
    if !sent.success() {
        return Err(format!("kill -{signal} failed: {sent}").into());
    }
    Ok(())
}

/// The console's stop events.
#[cfg(windows)]
mod console {
    use super::Error;
    use std::cell::RefCell;
    use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::os::windows::process::CommandExt as _;
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
    use std::time::{Duration, Instant};

    /// `CREATE_NEW_PROCESS_GROUP`: the host is a group of its own, so an event reaches no test.
    const NEW_GROUP: u32 = 0x0000_0200;

    /// `CREATE_NO_WINDOW`: the host has a console of its own with no window, so that an event can be
    /// sent to it when the test has no console at all.
    const NO_WINDOW: u32 = 0x0800_0000;

    /// `CREATE_NEW_CONSOLE`: the host's own console has a window, so that it can close.
    const NEW_CONSOLE: u32 = 0x0000_0010;

    /// How long PowerShell may take to start and compile on a busy machine: a bound on a hung one.
    const WITHIN: Duration = Duration::from_secs(120);

    /// How often a PowerShell that has not answered is looked at: one that ended never will.
    const LOOK: Duration = Duration::from_secs(1);

    /// What PowerShell compiles. A process has one console, so the caller gives up its own and joins
    /// the host's. It has left again before the window is told to close, or it would be told as well.
    /// Where Windows Terminal shows the console, the console's own window is a stand-in that heeds no
    /// close, and the terminal's window owns it, once the terminal has said so.
    const SENDER: &str = r#"
using System;
using System.IO;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
public static class Stops {
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool FreeConsole();
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool AttachConsole(uint pid);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool GenerateConsoleCtrlEvent(uint kind, uint group);
    [DllImport("kernel32.dll")] static extern IntPtr GetConsoleWindow();
    [DllImport("user32.dll", SetLastError = true)] static extern bool PostMessage(IntPtr window, uint message, IntPtr first, IntPtr second);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr window, uint which);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr window, StringBuilder name, int room);
    static IntPtr Closes(IntPtr window) {
        for (int look = 0; look < 100; look++) {
            IntPtr owner = GetAncestor(window, 3);
            StringBuilder name = new StringBuilder(64);
            GetClassName(owner, name, name.Capacity);
            if (owner != IntPtr.Zero && name.ToString() != "PseudoConsoleWindow") { return owner; }
            Thread.Sleep(100);
        }
        return IntPtr.Zero;
    }
    static string Said(string call, bool done) {
        return done ? "sent" : call + " failed: " + Marshal.GetLastWin32Error();
    }
    static string Send(string how, uint pid) {
        FreeConsole();
        if (!AttachConsole(pid)) { return Said("AttachConsole", false); }
        if (how == "break") {
            string said = Said("GenerateConsoleCtrlEvent", GenerateConsoleCtrlEvent(1, pid));
            FreeConsole();
            return said;
        }
        IntPtr window = GetConsoleWindow();
        FreeConsole();
        if (window != IntPtr.Zero) { window = Closes(window); }
        if (window == IntPtr.Zero) { return "the console has no window that closes"; }
        return Said("PostMessage", PostMessage(window, 0x0010, IntPtr.Zero, IntPtr.Zero));
    }
    public static void Serve(int port) {
        using (TcpClient asker = new TcpClient("127.0.0.1", port))
        using (StreamReader asks = new StreamReader(asker.GetStream()))
        using (StreamWriter answers = new StreamWriter(asker.GetStream())) {
            answers.AutoFlush = true;
            string ask;
            while ((ask = asks.ReadLine()) != null) {
                string[] words = ask.Split(' ');
                answers.WriteLine(Send(words[0], uint.Parse(words[1])));
            }
        }
    }
}
"#;

    /// Which event stops the host.
    #[derive(Debug, Clone, Copy)]
    pub(crate) enum Event {
        /// Ctrl-Break to the host's process group.
        Break,
        /// The window of the host's console closes.
        Close,
    }

    /// The PowerShell that sends the events.
    struct Sender {
        /// The process, ended when this drops.
        child: Child,
        /// Its connection, once it has made it.
        dialled: Receiver<io::Result<TcpStream>>,
        /// The connection in use.
        line: Option<BufReader<TcpStream>>,
        /// Why it will send nothing, once that is known: the next test does not wait for it again.
        broken: Option<String>,
    }

    /// The sender the tests that run now share.
    static SHARED: Mutex<Weak<Mutex<Sender>>> = Mutex::new(Weak::new());

    thread_local! {
        /// This test's hold on the sender. A test has a thread of its own, so the hold ends with it.
        static HELD: RefCell<Option<Arc<Mutex<Sender>>>> = const { RefCell::new(None) };
    }

    impl Sender {
        /// Starts PowerShell and waits for nothing.
        fn start() -> io::Result<Self> {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            let port = listener.local_addr()?.port();
            let script = format!("Add-Type -TypeDefinition $env:SENDER; [Stops]::Serve({port})");
            let child = Command::new("powershell")
                .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
                .arg(script)
                .env("SENDER", SENDER)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()?;
            let (dial, dialled) = sync_channel(1);
            std::thread::Builder::new()
                .name(String::from("stop-sender"))
                .spawn(move || dial.send(listener.accept().map(|(stream, _)| stream)))?;
            Ok(Self {
                child,
                dialled,
                line: None,
                broken: None,
            })
        }

        /// Waits for PowerShell to connect, and no longer than it lives.
        fn connected(&mut self) -> Result<BufReader<TcpStream>, Box<dyn Error>> {
            let asked = Instant::now();
            let dialled = loop {
                match self.dialled.recv_timeout(LOOK) {
                    Ok(dialled) => break dialled,
                    Err(RecvTimeoutError::Timeout)
                        if asked.elapsed() < WITHIN && self.child.try_wait()?.is_none() => {}
                    Err(cause) => return Err(self.silent(&cause, asked.elapsed()).into()),
                }
            };
            let stream = dialled?;
            stream.set_read_timeout(Some(WITHIN))?;
            Ok(BufReader::new(stream))
        }

        /// What a PowerShell that did not connect said, once it has ended.
        fn silent(&mut self, cause: &RecvTimeoutError, after: Duration) -> String {
            let ended = self.end();
            let mut said = Vec::new();
            let read = self
                .child
                .stderr
                .take()
                .map(|mut stderr| stderr.read_to_end(&mut said));
            let said = String::from_utf8_lossy(&said);
            format!("no PowerShell after {after:?}: {cause}, {ended:?}, {read:?}, {said}")
        }

        /// Ends the process, unless it has ended.
        fn end(&mut self) -> io::Result<ExitStatus> {
            match self.child.try_wait()? {
                Some(ended) => Ok(ended),
                None => {
                    self.child.kill()?;
                    self.child.wait()
                }
            }
        }

        /// The connection, once PowerShell has made it.
        fn line(&mut self) -> Result<&mut BufReader<TcpStream>, Box<dyn Error>> {
            if let Some(ref why) = self.broken {
                return Err(why.as_str().into());
            }
            if self.line.is_none() {
                match self.connected() {
                    Ok(line) => self.line = Some(line),
                    Err(cause) => {
                        self.broken = Some(cause.to_string());
                        return Err(cause);
                    }
                }
            }
            Ok(self.line.as_mut().ok_or("the connection is open")?)
        }

        /// Has `event` sent to the host `pid`.
        fn send(&mut self, event: Event, pid: u32) -> Result<(), Box<dyn Error>> {
            let line = self.line()?;
            let how = match event {
                Event::Break => "break",
                Event::Close => "close",
            };
            line.get_mut()
                .write_all(format!("{how} {pid}\n").as_bytes())?;
            let mut said = String::new();
            line.read_line(&mut said)?;
            if said.trim_end() == "sent" {
                Ok(())
            } else {
                Err(format!("no {how} for {pid}: {said:?}").into())
            }
        }
    }

    impl Drop for Sender {
        fn drop(&mut self) {
            if let Err(cause) = self.end() {
                assert!(
                    std::thread::panicking(),
                    "PowerShell outlives its tests: {cause}"
                );
            }
        }
    }

    /// The value a lock holds: a test that panicked with it left the sender as good as it was.
    fn locked<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
        lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The sender the running tests share, started when there is none, and held by this test.
    fn sender() -> io::Result<Arc<Mutex<Sender>>> {
        HELD.with_borrow_mut(|held| {
            if let Some(ref mine) = *held {
                return Ok(Arc::clone(mine));
            }
            let mut shared = locked(&SHARED);
            let sender = match shared.upgrade() {
                Some(running) => running,
                None => Arc::new(Mutex::new(Sender::start()?)),
            };
            *shared = Arc::downgrade(&sender);
            *held = Some(Arc::clone(&sender));
            Ok(sender)
        })
    }

    /// Makes the host `command` starts one that an event can be sent to. With `window` its
    /// console can close.
    pub(crate) fn stoppable(command: &mut Command, window: bool) {
        command.creation_flags(if window {
            NEW_GROUP | NEW_CONSOLE
        } else {
            NEW_GROUP | NO_WINDOW
        });
    }

    /// Waits until the sender is up, so that the next event leaves at once.
    pub(crate) fn ready() -> Result<(), Box<dyn Error>> {
        locked(&*sender()?).line().map(|_| ())
    }

    /// Sends `event` to the host `pid` that [`stoppable`] prepared.
    pub(crate) fn send(event: Event, pid: u32) -> Result<(), Box<dyn Error>> {
        locked(&*sender()?).send(event, pid)
    }

    /// Sends the host `pid` what Windows has for `signal` without waiting: Ctrl-Break to its process
    /// group for `TERM`. It has nothing for `HUP`, and `INT` reaches no single group there.
    pub(crate) fn send_signal(pid: u32, signal: &str) -> Result<(), Box<dyn Error>> {
        if signal == "TERM" {
            send(Event::Break, pid)
        } else {
            Err(format!("Windows has no {signal}").into())
        }
    }
}
