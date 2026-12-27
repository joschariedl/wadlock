//! Cross-platform filesystem watcher for Mod/Map Library files.
//!
//! Uses `notify` (inotify on Linux, `ReadDirectoryChangesW` on Windows) to
//! watch the parent directories of tracked library files. Events are
//! coalesced on a short debounce thread before waking the UI, so replacing
//! or copying a large mod updates the Changed on disk / Missing badges without
//! scanning every library entry each frame or hashing the file automatically.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use notify::{Config, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

/// Coalesce bursts of write/rename events into one UI wake-up.
const DEBOUNCE: Duration = Duration::from_millis(180);

/// A coalesced batch of changed filesystem paths. `rescan` is set when the
/// backend reports queue overflow or a lost watch and callers must invalidate
/// everything (the TTL cache remains the final fallback).
#[derive(Debug, Default)]
pub struct WatchBatch {
    pub paths: Vec<PathBuf>,
    pub rescan: bool,
}

enum RawEvent {
    Paths(Vec<PathBuf>),
    Rescan,
}

pub struct FileWatcher {
    watcher: Option<RecommendedWatcher>,
    watched_dirs: BTreeSet<PathBuf>,
    batches: mpsc::Receiver<WatchBatch>,
}

impl FileWatcher {
    pub fn new(ctx: &egui::Context) -> Self {
        let (raw_tx, raw_rx) = mpsc::channel::<RawEvent>();
        let (batch_tx, batch_rx) = mpsc::channel::<WatchBatch>();

        let worker_ctx = ctx.clone();
        let _ = thread::Builder::new()
            .name("wadlock-file-watch".into())
            .spawn(move || debounce_loop(raw_rx, batch_tx, worker_ctx));

        let callback_tx = raw_tx;
        let config = Config::default()
            .with_event_kinds(EventKindMask::CORE | EventKindMask::ACCESS_CLOSE)
            .with_follow_symlinks(false);
        let watcher = match RecommendedWatcher::new(
            move |result: notify::Result<notify::Event>| match result {
                Ok(event) => {
                    if event.need_rescan() {
                        let _ = callback_tx.send(RawEvent::Rescan);
                    } else if !event.paths.is_empty() {
                        let _ = callback_tx.send(RawEvent::Paths(event.paths));
                    }
                }
                Err(err) => eprintln!("WADlock: file watcher error: {err}"),
            },
            config,
        ) {
            Ok(watcher) => Some(watcher),
            Err(err) => {
                eprintln!("WADlock: file watcher unavailable: {err}");
                None
            }
        };

        Self {
            watcher,
            watched_dirs: BTreeSet::new(),
            batches: batch_rx,
        }
    }

    pub fn sync(&mut self, desired: BTreeSet<PathBuf>) {
        let Some(watcher) = self.watcher.as_mut() else {
            return;
        };
        let stale: Vec<PathBuf> = self.watched_dirs.difference(&desired).cloned().collect();
        for dir in stale {
            if let Err(err) = watcher.unwatch(&dir) {
                eprintln!("WADlock: could not stop watching {}: {err}", dir.display());
            }
            self.watched_dirs.remove(&dir);
        }
        let added: Vec<PathBuf> = desired.difference(&self.watched_dirs).cloned().collect();
        for dir in added {
            match watcher.watch(&dir, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    self.watched_dirs.insert(dir);
                }
                Err(err) => {
                    eprintln!("WADlock: could not watch {}: {err}", dir.display());
                }
            }
        }
    }

    pub fn drain(&self) -> WatchBatch {
        let mut batch = WatchBatch::default();
        let mut paths: HashSet<PathBuf> = HashSet::new();
        while let Ok(next) = self.batches.try_recv() {
            batch.rescan |= next.rescan;
            paths.extend(next.paths);
        }
        batch.paths = paths.into_iter().collect();
        batch
    }
}

fn debounce_loop(
    raw_rx: mpsc::Receiver<RawEvent>,
    batch_tx: mpsc::Sender<WatchBatch>,
    ctx: egui::Context,
) {
    let mut paths: HashSet<PathBuf> = HashSet::new();
    let mut rescan = false;
    let mut deadline: Option<Instant> = None;

    let flush = |paths: &mut HashSet<PathBuf>,
                 rescan: &mut bool,
                 batch_tx: &mpsc::Sender<WatchBatch>|
     -> bool {
        if paths.is_empty() && !*rescan {
            return true;
        }
        let batch = WatchBatch {
            paths: paths.drain().collect(),
            rescan: std::mem::take(rescan),
        };
        if batch_tx.send(batch).is_err() {
            return false;
        }
        ctx.request_repaint();
        true
    };

    loop {
        let event = match deadline {
            Some(deadline_at) => {
                let now = Instant::now();
                if now >= deadline_at {
                    if !flush(&mut paths, &mut rescan, &batch_tx) {
                        break;
                    }
                    deadline = None;
                    continue;
                }
                match raw_rx.recv_timeout(deadline_at - now) {
                    Ok(event) => Some(event),
                    Err(RecvTimeoutError::Timeout) => {
                        if !flush(&mut paths, &mut rescan, &batch_tx) {
                            break;
                        }
                        deadline = None;
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        let _ = flush(&mut paths, &mut rescan, &batch_tx);
                        break;
                    }
                }
            }
            None => match raw_rx.recv() {
                Ok(event) => Some(event),
                Err(_) => break,
            },
        };

        match event {
            Some(RawEvent::Paths(new_paths)) => paths.extend(new_paths),
            Some(RawEvent::Rescan) => rescan = true,
            None => {}
        }
        deadline = Some(Instant::now() + DEBOUNCE);
    }
}

/// Parent directories that should be watched for a set of tracked files.
pub fn parent_dirs<'a>(paths: impl IntoIterator<Item = &'a Path>) -> BTreeSet<PathBuf> {
    paths
        .into_iter()
        .filter_map(Path::parent)
        .filter(|parent| parent.is_dir())
        .map(Path::to_path_buf)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_reports_changed_tracked_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mod.pk3");
        std::fs::write(&file, b"old").unwrap();
        let ctx = egui::Context::default();
        let mut watcher = FileWatcher::new(&ctx);
        watcher.sync(parent_dirs([file.as_path()]));

        std::fs::write(&file, b"new content").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = false;
        while Instant::now() < deadline {
            let batch = watcher.drain();
            if batch.rescan || batch.paths.iter().any(|path| path == &file) {
                seen = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(seen, "file watcher should report the modified path");
    }
}
