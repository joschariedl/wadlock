//! Asynchronous native file dialogs.
//!
//! `rfd`'s synchronous API blocks the calling thread until the user finishes
//! with the picker. Running that on the UI thread freezes WADlock's window
//! event loop for as long as the dialog is open, which makes the compositor
//! (Hyprland, GNOME, KDE, …) flag the window as "not responding". Dialogs are
//! therefore opened on a short-lived worker thread; the chosen paths come back
//! through an "apply" closure that runs on the UI thread in `logic()`.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use eframe::egui;

use crate::app::WadlockApp;

type Apply = Box<dyn FnOnce(&mut WadlockApp) + Send>;

pub struct DialogHandle {
    rx: Receiver<Apply>,
}

pub enum DialogPoll {
    Pending,
    Done(Apply),
    Lost,
}

impl DialogHandle {
    pub fn poll(&self) -> DialogPoll {
        match self.rx.try_recv() {
            Ok(apply) => DialogPoll::Done(apply),
            Err(TryRecvError::Empty) => DialogPoll::Pending,
            Err(TryRecvError::Disconnected) => DialogPoll::Lost,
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
    let (tx, rx) = mpsc::channel::<Apply>();
    let ctx = ctx.clone();
    let _ = thread::Builder::new()
        .name("wadlock-dialog".into())
        .spawn(move || {
            let apply = work();
            let _ = tx.send(Box::new(apply));
            // Wake the UI thread so `logic()` picks the result up promptly.
            ctx.request_repaint();
        });
    DialogHandle { rx }
}
