use std::path::{Path, PathBuf};

use crossbeam_channel::{unbounded, Receiver};
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use walkdir::WalkDir;

use crate::{WatchError, WatchEvent, WatchResult};

/// Cross-platform fallback watcher powered by `notify` (`ReadDirectoryChangesW` on Windows,
/// `inotify` on Linux). Useful when running without Administrator privileges or on non-NTFS volumes.
pub struct NotifyFallbackWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<WatchEvent>,
}

impl NotifyFallbackWatcher {
    pub fn start(root: &Path) -> WatchResult<Self> {
        let (tx, rx) = unbounded();

        let mut watcher = RecommendedWatcher::new(
            move |res: notify::Result<notify::Event>| match res {
                Ok(event) => match event.kind {
                    EventKind::Create(_) | EventKind::Modify(_) => {
                        for path in event.paths {
                            if path.is_file() {
                                let _ = tx.send(WatchEvent::Upsert(path));
                            }
                        }
                    }
                    EventKind::Remove(_) => {
                        for path in event.paths {
                            let _ = tx.send(WatchEvent::Remove(path));
                        }
                    }
                    _ => {}
                },
                Err(err) => {
                    let _ = tx.send(WatchEvent::RescanRequired(format!("notify error: {err}")));
                }
            },
            Config::default(),
        )
        .map_err(|e| WatchError::Notify(e.to_string()))?;

        watcher
            .watch(root, RecursiveMode::Recursive)
            .map_err(|e| WatchError::Notify(e.to_string()))?;

        Ok(Self {
            _watcher: watcher,
            rx,
        })
    }

    pub fn receiver(&self) -> &Receiver<WatchEvent> {
        &self.rx
    }
}

/// Walks `root` recursively and collects regular file paths, skipping noisy build/VCS directories.
pub fn scan_directory(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| !should_skip_dir(e.path()))
        .flatten()
    {
        if entry.file_type().is_file() {
            files.push(entry.into_path());
        }
    }
    files
}

fn should_skip_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(
        name,
        ".git" | "node_modules" | "target" | "$RECYCLE.BIN" | "System Volume Information"
    )
}
