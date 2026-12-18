//! Tiny background-job runner: one long task at a time (downloads, installs,
//! network checks) with a progress readout, optional cancel flag, and an
//! "apply" closure that runs on the UI thread when the work finishes.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::app::WadlockApp;

type Apply = Box<dyn FnOnce(&mut WadlockApp) + Send>;

/// Throttled progress reporter shared between a worker thread and the UI.
pub struct JobProgress {
    done: AtomicU64,
    total: AtomicU64,
    stage: Mutex<String>,
    ctx: egui::Context,
    last_repaint: Mutex<Instant>,
}

impl JobProgress {
    pub fn new(ctx: egui::Context) -> Self {
        Self {
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            stage: Mutex::new(String::new()),
            ctx,
            last_repaint: Mutex::new(Instant::now() - Duration::from_secs(1)),
        }
    }

    pub fn set(&self, done: u64, total: Option<u64>) {
        self.done.store(done, Ordering::Relaxed);
        self.total.store(total.unwrap_or(0), Ordering::Relaxed);
        self.repaint_throttled();
    }

    pub fn set_stage(&self, stage: impl Into<String>) {
        if let Ok(mut s) = self.stage.lock() {
            *s = stage.into();
        }
        self.repaint_throttled();
    }

    fn repaint_throttled(&self) {
        if let Ok(mut last) = self.last_repaint.lock()
            && last.elapsed() >= Duration::from_millis(70)
        {
            *last = Instant::now();
            self.ctx.request_repaint();
        }
    }

    pub fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }

    pub fn total(&self) -> Option<u64> {
        let t = self.total.load(Ordering::Relaxed);
        (t > 0).then_some(t)
    }

    pub fn stage(&self) -> String {
        self.stage.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn fraction(&self) -> Option<f32> {
        let total = self.total()?;
        Some((self.done() as f32 / total as f32).clamp(0.0, 1.0))
    }
}

pub enum JobPoll {
    Pending,
    Done(Apply),
    Lost,
}

pub struct JobHandle {
    pub label: String,
    pub progress: Arc<JobProgress>,
    pub cancel: Arc<AtomicBool>,
    pub cancellable: bool,
    rx: Receiver<Apply>,
}

impl JobHandle {
    pub fn poll(&self) -> JobPoll {
        match self.rx.try_recv() {
            Ok(apply) => JobPoll::Done(apply),
            Err(TryRecvError::Empty) => JobPoll::Pending,
            Err(TryRecvError::Disconnected) => JobPoll::Lost,
        }
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Spawn `work` on a worker thread. `work` returns a closure that will be
/// invoked with `&mut WadlockApp` on the UI thread once the work completes.
pub fn spawn_job<W, A>(ctx: &egui::Context, label: &str, cancellable: bool, work: W) -> JobHandle
where
    W: FnOnce(Arc<JobProgress>, Arc<AtomicBool>) -> A + Send + 'static,
    A: FnOnce(&mut WadlockApp) + Send + 'static,
{
    let progress = Arc::new(JobProgress::new(ctx.clone()));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Apply>();

    let worker_progress = progress.clone();
    let worker_cancel = cancel.clone();
    let _ = thread::Builder::new()
        .name("wadlock-job".into())
        .spawn(move || {
            let apply = work(worker_progress, worker_cancel);
            let _ = tx.send(Box::new(apply));
        });

    JobHandle {
        label: label.to_owned(),
        progress,
        cancel,
        cancellable,
        rx,
    }
}
