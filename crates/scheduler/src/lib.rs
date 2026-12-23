use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Three-tier resource scheduling mode mirroring AnyTXT-class desktop searchers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SchedulerMode {
    /// Maximum indexing throughput using all available CPU cores and a larger Tantivy heap.
    FullSpeed,
    /// Quiet background mode: minimal concurrency, tiny heap, and inter-batch yield delays.
    LowImpact,
    /// Balanced adaptive mode: yields automatically when paused by foreground activity signals.
    SmartYield,
}

impl SchedulerMode {
    pub fn from_label(label: &str) -> Self {
        match label.to_ascii_lowercase().as_str() {
            "full" | "full-speed" | "fullspeed" => SchedulerMode::FullSpeed,
            "low" | "low-impact" | "lowimpact" => SchedulerMode::LowImpact,
            _ => SchedulerMode::SmartYield,
        }
    }
}

/// Concrete execution parameters derived from a `SchedulerMode`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ResourcePolicy {
    pub mode: SchedulerMode,
    pub concurrency: usize,
    pub batch_size: usize,
    pub writer_heap_bytes: usize,
    pub batch_yield_ms: u64,
}

/// Pause token shared across indexing workers and UI/tray controls.
#[derive(Clone, Default)]
pub struct PauseToken {
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

impl PauseToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Blocks cooperatively while paused; returns `false` if cancelled.
    pub fn wait_if_paused(&self) -> bool {
        while self.is_paused() {
            if self.is_cancelled() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        !self.is_cancelled()
    }
}

/// Lightweight resource scheduler exposing active policies and pause/yield helpers.
pub struct ResourceScheduler {
    mode: SchedulerMode,
    pause_token: PauseToken,
}

impl ResourceScheduler {
    pub fn new(mode: SchedulerMode) -> Self {
        Self {
            mode,
            pause_token: PauseToken::new(),
        }
    }

    pub fn mode(&self) -> SchedulerMode {
        self.mode
    }

    pub fn pause_token(&self) -> PauseToken {
        self.pause_token.clone()
    }

    pub fn policy(&self) -> ResourcePolicy {
        let logical_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);

        match self.mode {
            SchedulerMode::FullSpeed => ResourcePolicy {
                mode: self.mode,
                concurrency: logical_cpus.max(1),
                batch_size: 256,
                writer_heap_bytes: 128 * 1024 * 1024,
                batch_yield_ms: 0,
            },
            SchedulerMode::LowImpact => ResourcePolicy {
                mode: self.mode,
                concurrency: 1,
                batch_size: 32,
                writer_heap_bytes: 24 * 1024 * 1024,
                batch_yield_ms: 250,
            },
            SchedulerMode::SmartYield => ResourcePolicy {
                mode: self.mode,
                concurrency: (logical_cpus / 2).max(1),
                batch_size: 96,
                writer_heap_bytes: 64 * 1024 * 1024,
                batch_yield_ms: 50,
            },
        }
    }

    /// Cooperative hook executed between commit batches.
    /// Returns `false` if cancellation was requested.
    pub fn between_batches(&self) -> bool {
        if !self.pause_token.wait_if_paused() {
            return false;
        }
        let delay = self.policy().batch_yield_ms;
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        !self.pause_token.is_cancelled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_tiers_are_ordered() {
        let full = ResourceScheduler::new(SchedulerMode::FullSpeed).policy();
        let smart = ResourceScheduler::new(SchedulerMode::SmartYield).policy();
        let low = ResourceScheduler::new(SchedulerMode::LowImpact).policy();

        assert!(full.batch_size >= smart.batch_size);
        assert!(smart.batch_size >= low.batch_size);
        assert!(full.writer_heap_bytes > low.writer_heap_bytes);
        assert_eq!(full.batch_yield_ms, 0);
        assert!(low.batch_yield_ms > smart.batch_yield_ms);
    }
}
