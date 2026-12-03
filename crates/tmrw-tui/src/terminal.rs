//! Puts the terminal in full-screen mode and gives it back, whatever way the program ends.

use std::cell::Cell;
use std::future::{Future, poll_fn};
use std::io::{self, Stdout};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, PoisonError};

use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::Notify;

static PANIC_HOOK: Once = Once::new();
/// The terminal is in full-screen mode.
/// `--no-alt-screen`: same as `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN`, set before the terminal is taken.
static NO_ALT_SCREEN: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN`: the screen draws on the terminal's own, and what it
/// showed last stays in the scrollback when the program ends.
static MAIN_SCREEN: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    NO_ALT_SCREEN.load(Ordering::Acquire)
        || tmrw_config::Env::from_process()
            .get("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
            .is_some_and(|value| !matches!(value, "" | "0" | "false"))
});

/// What tasks other than the screen's panicked with while it was active, not yet shown.
static BACKGROUND_PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static BACKGROUND_PANIC: Notify = Notify::const_new();

thread_local! {
    /// This thread is running the code that owns the terminal. A task can move between the
    /// threads of the runtime, so the thread alone says nothing: see [`owned`].
    static OWNS_TERMINAL: Cell<bool> = const { Cell::new(false) };
}

/// `--no-alt-screen`: draw on the terminal's own screen, so the scrollback keeps what was shown.
/// Call before the first [`TerminalGuard::enter`].
pub fn disable_alternate_screen() {
    NO_ALT_SCREEN.store(true, Ordering::Release);
}

/// The terminal while the program owns it. Dropping it restores the terminal; so does a panic of
/// the code that runs under [`owned`].
pub struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    restored: bool,
}

impl TerminalGuard {
    pub fn enter() -> io::Result<Self> {
        install_panic_hook();
        let entered = take().and_then(|()| Terminal::new(CrosstermBackend::new(io::stdout())));
        match entered {
            Ok(terminal) => Ok(Self {
                terminal,
                restored: false,
            }),
            Err(error) => {
                restore();
                Err(error)
            }
        }
    }

    pub fn terminal(&mut self) -> &mut Terminal<CrosstermBackend<Stdout>> {
        &mut self.terminal
    }

    pub fn restore(&mut self) {
        if !self.restored {
            self.restored = true;
            restore();
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Puts the terminal in full-screen mode: raw, on the alternate screen, with the mouse, the
/// pastes and the keys reported apart.
fn take() -> io::Result<()> {
    enable_raw_mode()?;
    ACTIVE.store(true, Ordering::Release);
    let mut out = io::stdout();
    if *MAIN_SCREEN {
        execute!(
            out,
            crossterm::terminal::Clear(crossterm::terminal::ClearType::All)
        )?;
    } else {
        execute!(out, EnterAlternateScreen)?;
    }
    execute!(
        out,
        // The title of the tab as it was, given back on leaving (XTWINOPS 22 and 23).
        crossterm::style::Print("\x1b[22;0t"),
        EnableMouseCapture,
        EnableBracketedPaste,
        // The terminal says when it gains or loses the focus: a notification goes out only
        // while it has not.
        EnableFocusChange,
        // Shift+Enter reaches the program only when the terminal reports keys apart. The
        // terminals that do not know the protocol ignore the sequence, so there is no need to
        // ask them first: the answer takes up to two seconds to give up.
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    )
}

/// Lends the terminal to another program (the user's editor): it gets the screen as it was
/// before the program took it, in its usual mode. [`resume`] takes it back.
pub fn suspend() {
    restore();
}

/// Takes the terminal back from the program [`suspend`] lent it to. What the screen showed is
/// gone: the caller draws it whole again.
///
/// # Errors
/// The terminal cannot be put back in full-screen mode.
pub fn resume() -> io::Result<()> {
    take().inspect_err(|_| restore())
}

/// Undoes everything `enter` did. Each step goes on whatever the others returned.
fn restore() {
    ACTIVE.store(false, Ordering::Release);
    let mut out = io::stdout();
    let _ = execute!(
        out,
        PopKeyboardEnhancementFlags,
        DisableFocusChange,
        DisableBracketedPaste,
        DisableMouseCapture,
        crossterm::style::Print("\x1b[23;0t")
    );
    if !*MAIN_SCREEN {
        let _ = execute!(out, LeaveAlternateScreen);
    }
    let _ = disable_raw_mode();
}

/// Runs `future` as the code that owns the terminal: a panic in it restores the terminal before
/// the message prints. The panic of any other task leaves the screen as it is and comes out of
/// [`background_panics`].
pub async fn owned<F: Future>(future: F) -> F::Output {
    struct Scope;
    impl Scope {
        fn enter() -> Self {
            OWNS_TERMINAL.set(true);
            Self
        }
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            OWNS_TERMINAL.set(false);
        }
    }
    let mut future = pin!(future);
    poll_fn(|cx| {
        let _scope = Scope::enter();
        future.as_mut().poll(cx)
    })
    .await
}

/// Waits for a panic of a task that does not own the terminal, and returns what it said. Several
/// panics that came together are returned together.
pub async fn background_panics() -> Vec<String> {
    loop {
        BACKGROUND_PANIC.notified().await;
        let panics = std::mem::take(
            &mut *BACKGROUND_PANICS
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        if !panics.is_empty() {
            return panics;
        }
    }
}

/// A panic message printed on the alternate screen is lost with it: the owner of the terminal
/// restores it first, then lets the previous hook print. Another task's panic must not tear the
/// screen down under the user: the message waits for the loop to show it.
fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !ACTIVE.load(Ordering::Acquire) {
                previous(info);
            } else if OWNS_TERMINAL.get() {
                restore();
                previous(info);
            } else {
                let thread = std::thread::current();
                let message = format!("{} panicked: {info}", thread.name().unwrap_or("a task"));
                BACKGROUND_PANICS
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(message);
                BACKGROUND_PANIC.notify_one();
            }
        }));
    });
}

/// Makes the hook behave as if the terminal were in full-screen mode, without touching it.
#[cfg(test)]
pub(crate) fn pretend_active(active: bool) {
    install_panic_hook();
    ACTIVE.store(active, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_the_code_under_owned_owns_the_terminal() {
        assert!(!OWNS_TERMINAL.get());

        let inside = owned(async { OWNS_TERMINAL.get() }).await;

        assert!(inside);
        assert!(!OWNS_TERMINAL.get(), "the scope ends with the poll");
    }
}
