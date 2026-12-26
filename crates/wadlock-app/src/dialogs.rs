//! Asynchronous native file dialogs.
//!
//! `rfd`'s synchronous API blocks the calling thread until the user finishes
//! with the picker. Running that on the UI thread freezes WADlock's window
//! event loop for as long as the dialog is open, which makes the compositor
//! (Hyprland, GNOME, KDE, …) flag the window as "not responding". Dialogs are
//! therefore opened on a short-lived worker thread; the chosen paths come back
//! through an "apply" closure that runs on the UI thread in `logic()`.

use std::sync::mpsc::{self, Receiver};
use std::thread;

use eframe::egui;

use crate::app::WadlockApp;

type Apply = Box<dyn FnOnce(&mut WadlockApp) + Send>;

enum DialogResult {
    Done(Apply),
    Lost,
}

pub struct DialogHandle {
    rx: Receiver<DialogResult>,
}

pub enum DialogPoll {
    Pending,
    Done(Apply),
    Lost,
}

impl DialogHandle {
    pub fn poll(&self) -> DialogPoll {
        match self.rx.try_recv() {
            Ok(DialogResult::Done(apply)) => DialogPoll::Done(apply),
            Ok(DialogResult::Lost) => DialogPoll::Lost,
            Err(mpsc::TryRecvError::Empty) => DialogPoll::Pending,
            Err(mpsc::TryRecvError::Disconnected) => DialogPoll::Lost,
        }
    }
}

/// Run `work` (which opens a dialog and returns the closure that applies its
/// result) on a worker thread.
pub fn spawn_dialog<W, A>(ctx: &egui::Context, work: W) -> DialogHandle
where
    W: FnOnce() -> A + Send + 'static,
    A: FnOnce(&mut WadlockApp) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<DialogResult>();
    let ctx = ctx.clone();
    let _ = thread::Builder::new()
        .name("wadlock-dialog".into())
        .spawn(move || {
            // Always report back (even if the dialog backend panics) and wake
            // the UI thread explicitly. That lets the app stay fully idle —
            // no periodic repaint timer is needed while the file browser is
            // open, avoiding continuous redraws/GPU work behind the dialog.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            let message = match result {
                Ok(apply) => DialogResult::Done(Box::new(apply)),
                Err(_) => DialogResult::Lost,
            };
            let _ = tx.send(message);
            ctx.request_repaint();
        });
    DialogHandle { rx }
}
