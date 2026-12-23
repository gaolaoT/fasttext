pub mod fallback;
pub mod usn;

use std::path::PathBuf;

use thiserror::Error;

pub use fallback::{scan_directory, NotifyFallbackWatcher};
pub use usn::{UsnJournalInfo, UsnPollResult, UsnWatcher};

#[derive(Debug, Error)]
pub enum WatchError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("notify watcher error: {0}")]
    Notify(String),
}

pub type WatchResult<T> = Result<T, WatchError>;

/// Unified filesystem change event delivered to the indexing pipeline.
#[derive(Debug, Clone)]
pub enum WatchEvent {
    Upsert(PathBuf),
    Remove(PathBuf),
    RescanRequired(String),
}
