//! What ends a console program on Windows (larry#1091, ADR 0275): Ctrl-C, Ctrl-Break, the console
//! that closes, a person who logs off and a system that shuts down. `larry serve` and the terminal
//! interface wait for the same five.
//!
//! The runtime's handler never returns from the last three, since Windows ends the process as soon
//! as a handler does. So the process lives until it ends itself, or until Windows kills it, about
//! five seconds after a console closed. An event nobody waits for goes to the system's own handler,
//! which ends the process at once: whoever registered [`Stops`] keeps it until its work is done, or
//! a second Ctrl-Break cuts the drain the first one asked for. A logoff and a shutdown may not
//! arrive at all, since larry loads `user32.dll` (ADR 0275).

use std::io;

use lgwks_runtime::rt::signal::windows::{
    CtrlBreak, CtrlC, CtrlClose, CtrlLogoff, CtrlShutdown, ctrl_break, ctrl_c, ctrl_close,
    ctrl_logoff, ctrl_shutdown,
};

/// What a stop leaves the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stopped {
    /// Somebody asked for it: the process has the time it needs.
    Asked,
    /// The console, the session or the system ends: Windows kills the process soon.
    Ending,
}

/// The five events, each waited for from [`Stops::register`] until this is dropped.
#[derive(Debug)]
pub(crate) struct Stops {
    /// Ctrl-C.
    interrupt: Option<CtrlC>,
    /// Ctrl-Break, which a parent can send to a process group.
    interrupt_group: CtrlBreak,
    /// The console's window closes.
    close: CtrlClose,
    /// A person logs off.
    logoff: CtrlLogoff,
    /// The system shuts down.
    shutdown: CtrlShutdown,
}

impl Stops {
    /// Registers the five on the process driver.
    ///
    /// # Errors
    ///
    /// The system's own, when it takes no handler.
    pub(crate) fn register() -> io::Result<Self> {
        Ok(Self {
            interrupt: Some(ctrl_c()?),
            interrupt_group: ctrl_break()?,
            close: ctrl_close()?,
            logoff: ctrl_logoff()?,
            shutdown: ctrl_shutdown()?,
        })
    }

    /// Waits for the first of them.
    pub(crate) async fn recv(&mut self) -> Stopped {
        lgwks_runtime::rt::select! {
            Some(()) = asked(&mut self.interrupt) => Stopped::Asked,
            _ = self.interrupt_group.recv() => Stopped::Asked,
            () = ending(&mut self.close, &mut self.logoff, &mut self.shutdown) => Stopped::Ending,
        }
    }

    /// Waits for the console, the session or the system to end, whoever asked for a stop before.
    pub(crate) async fn ending(&mut self) {
        ending(&mut self.close, &mut self.logoff, &mut self.shutdown).await;
    }

    /// Lets a Ctrl-C end the process again, as it does with nobody waiting for it.
    pub(crate) fn release_interrupt(&mut self) {
        self.interrupt = None;
    }
}

/// Waits for a Ctrl-C, or for ever once it was released.
async fn asked(interrupt: &mut Option<CtrlC>) -> Option<()> {
    match *interrupt {
        Some(ref mut interrupt) => interrupt.recv().await,
        None => std::future::pending().await,
    }
}

/// Waits for the first of the three events after which Windows kills the process.
async fn ending(close: &mut CtrlClose, logoff: &mut CtrlLogoff, shutdown: &mut CtrlShutdown) {
    lgwks_runtime::rt::select! {
        _ = close.recv() => {}
        _ = logoff.recv() => {}
        _ = shutdown.recv() => {}
    }
}
