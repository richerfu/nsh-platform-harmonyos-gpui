//! Quit confirmation and main-window parking state machine (`SetQuitMode`,
//! `SetQuitOnRequest`, `SetQuitRequestOptions`, `CancelQuitRequest`, `SetTray`).

use std::cell::Cell;

use nsh_core::desktop::{QuitMode, QuitRequestOptions};

/// Per-surface quit confirmation and tray/explicit-quit parking state.
#[derive(Default)]
pub(crate) struct QuitRequests {
    listening: Cell<bool>,
    options: Cell<QuitRequestOptions>,
    mode: Cell<QuitMode>,
    tray_active: Cell<bool>,
    /// `Some(true)` while a system-initiated quit confirmation is pending;
    /// `Some(false)` for a user-initiated quit confirmation.
    pending: Cell<Option<bool>>,
    serial: Cell<u64>,
}

impl QuitRequests {
    pub(crate) fn set_listening(&self, listening: bool) {
        self.listening.set(listening);
        if !listening {
            self.pending.take();
        }
    }

    pub(crate) fn set_options(&self, options: QuitRequestOptions) {
        self.options.set(options);
        self.pending.take();
    }

    pub(crate) fn set_mode(&self, mode: QuitMode) {
        self.mode.set(mode);
    }

    pub(crate) fn set_tray_active(&self, active: bool) {
        self.tray_active.set(active);
    }

    /// True when closing the main window should hide/park it instead of
    /// terminating the application (`QuitMode::Explicit` or an active tray icon).
    pub(crate) fn should_park_on_main_close(&self) -> bool {
        self.mode.get() == QuitMode::Explicit || self.tray_active.get()
    }

    /// True when OS-level termination (`onPrepareToTerminateAsync`) should be
    /// intercepted and routed to the app's `QuitRequest` listener.
    pub(crate) fn intercepts_system_quit(&self, standalone: bool) -> bool {
        standalone && self.listening.get() && self.options.get().system
    }

    /// Records a quit request (`system`: OS termination query vs user Ctrl+Q / Quit menu).
    /// Returns `(intercepted, emit_event)`:
    /// - `intercepted == false`: proceed directly with quit.
    /// - `intercepted == true`: hold quit and wait for `approve()` or `cancel()`;
    ///   emit `WindowEvent::QuitRequest` only when `emit_event` is true.
    pub(crate) fn ask(&self, standalone: bool, system: bool) -> (bool, bool) {
        if !self.listening.get() {
            return (false, false);
        }
        let shared = self.options.get().system && standalone;
        if system && !shared {
            return (false, false);
        }
        let prev = self.pending.get();
        if prev.is_none() || (system && prev != Some(true)) {
            self.serial.set(self.serial.get() + 1);
            self.pending.set(Some(system));
        }
        let notify = !shared || prev.is_none();
        (true, notify)
    }

    pub(crate) fn approve(&self) {
        self.pending.take();
    }

    pub(crate) fn cancel(&self) -> bool {
        self.pending.take().is_some()
    }

    pub(crate) fn stopped(&self) {
        self.listening.set(false);
        self.options.set(QuitRequestOptions::default());
        self.mode.set(QuitMode::default());
        self.tray_active.set(false);
        self.pending.take();
    }

    #[cfg(test)]
    pub(crate) fn pending(&self) -> Option<bool> {
        self.pending.get()
    }
}
