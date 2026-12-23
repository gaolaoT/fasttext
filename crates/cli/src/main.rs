use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use fasttext_core::{IndexDocument, ParseStatus, SearchEngine};
use fasttext_parser::{DocumentParser, ParseError, DEFAULT_MAX_TEXT_BYTES};
use fasttext_scheduler::{ResourceScheduler, SchedulerMode};
use fasttext_watcher::{scan_directory, NotifyFallbackWatcher, UsnPollResult, UsnWatcher, WatchEvent};
use tracing::{info, warn};

#[derive(Parser, Debug)]
#[command(
    name = "fasttext",
    version,
    about = "AnyTXT-inspired high-speed local full-text search engine for Windows (Rust MVP)"
)]
struct Cli {
    /// Directory storing the Tantivy mmap index and SQLite WAL metadata DB.
    #[arg(long, global = true, default_value = ".fasttext_index")]
    index_dir: PathBuf,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Full or incremental indexing of a directory.
    Index {
        /// Target directory to scan and index.
        dir: PathBuf,

        /// Scheduling mode: full-speed | smart-yield | low-impact.
        #[arg(long, default_value = "smart-yield")]
        mode: String,

        /// Max extracted text bytes per file (prevents OOM on huge logs/docs).
        #[arg(long, default_value_t = DEFAULT_MAX_TEXT_BYTES)]
        max_bytes: usize,
    },

    /// Millisecond full-text search returning ranked file paths, scores, and snippets.
    Search {
        /// Query string (supports Chinese, English, and mixed queries).
        query: String,

        /// Maximum number of search hits to return.
        #[arg(long, short = 'n', default_value_t = 10)]
        limit: usize,

        /// Output JSON instead of formatted text.
        #[arg(long)]
        json: bool,
    },

    /// Watch a directory for incremental updates (NTFS USN probe + notify fallback).
    Watch {
        /// Directory to monitor.
        dir: PathBuf,

        /// Scheduling mode: full-speed | smart-yield | low-impact.
        #[arg(long, default_value = "smart-yield")]
        mode: String,

        /// Probe the Windows NTFS USN Journal before falling back to notify.
        #[arg(long)]
        use_usn: bool,
    },

    /// Show Tantivy document count and SQLite metadata statistics.
    Stats {
        /// Output JSON instead of formatted text.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let engine = SearchEngine::open_or_create(&cli.index_dir)
        .with_context(|| format!("failed to open index at '{}'", cli.index_dir.display()))?;

    match cli.command {
        Commands::Index {
            dir,
            mode,
            max_bytes,
        } => cmd_index(&engine, &dir, SchedulerMode::from_label(&mode), max_bytes),
        Commands::Search { query, limit, json } => cmd_search(&engine, &query, limit, json),
        Commands::Watch { dir, mode, use_usn } => {
            cmd_watch(&engine, &dir, SchedulerMode::from_label(&mode), use_usn)
        }
        Commands::Stats { json } => cmd_stats(&engine, json),
    }
}

fn cmd_index(
    engine: &SearchEngine,
    dir: &Path,
    mode: SchedulerMode,
    max_bytes: usize,
) -> Result<()> {
    let scheduler = ResourceScheduler::new(mode);
    let policy = scheduler.policy();
    let parser = DocumentParser::new(max_bytes);
    let started = Instant::now();

    info!(
        "Scanning '{}' (mode={:?}, concurrency={}, batch_size={})",
        dir.display(),
        policy.mode,
        policy.concurrency,
        policy.batch_size
    );

    let files = scan_directory(dir);
    let mut writer = engine.writer(Some(policy.writer_heap_bytes))?;
    let mut indexed = 0usize;
    let mut unchanged = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut pending_in_batch = 0usize;

    for path in files {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let size = meta.len();
        let mtime = file_mtime_secs(&meta);
        let path_str = path.to_string_lossy().into_owned();

        if !engine.metadata().needs_reindex(&path_str, size, mtime)? {
            unchanged += 1;
            continue;
        }

        match parser.parse_path(&path) {
            Ok(content) => {
                let title = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_string();
                engine.upsert_document(
                    &writer,
                    &IndexDocument {
                        path: path_str,
                        title,
                        content,
                        size,
                        mtime,
                        file_id: None,
                        volume_serial: None,
                        last_usn: None,
                    },
                )?;
                indexed += 1;
                pending_in_batch += 1;
            }
            Err(ParseError::Unsupported(reason)) => {
                engine.record_non_indexed(&path_str, size, mtime, ParseStatus::Skipped, Some(reason))?;
                skipped += 1;
            }
            Err(err) => {
                engine.record_non_indexed(
                    &path_str,
                    size,
                    mtime,
                    ParseStatus::Failed,
                    Some(err.to_string()),
                )?;
                failed += 1;
            }
        }

        if pending_in_batch >= policy.batch_size {
            engine.commit(&mut writer)?;
            pending_in_batch = 0;
            if !scheduler.between_batches() {
                warn!("Indexing cancelled by pause token");
                break;
            }
        }
    }

    if pending_in_batch > 0 {
        engine.commit(&mut writer)?;
    }

    println!(
        "Index finished in {:.2?}: indexed={indexed}, unchanged={unchanged}, skipped={skipped}, failed={failed}",
        started.elapsed()
    );
    Ok(())
}

fn cmd_search(engine: &SearchEngine, query: &str, limit: usize, json: bool) -> Result<()> {
    let started = Instant::now();
    let hits = engine.search(query, limit)?;
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    if json {
        println!("{}", serde_json::to_string_pretty(&hits)?);
        return Ok(());
    }

    println!("Found {} hit(s) in {:.2} ms for '{}':", hits.len(), elapsed_ms, query);
    for (idx, hit) in hits.iter().enumerate() {
        println!(
            "\n{}. [score={:.3}] {}\n   size={} bytes | {}",
            idx + 1,
            hit.score,
            hit.path,
            hit.size,
            hit.snippet.replace('\n', " ")
        );
    }
    Ok(())
}

fn cmd_watch(engine: &SearchEngine, dir: &Path, mode: SchedulerMode, use_usn: bool) -> Result<()> {
    let scheduler = ResourceScheduler::new(mode);
    let policy = scheduler.policy();
    let parser = DocumentParser::new(DEFAULT_MAX_TEXT_BYTES);

    if use_usn {
        let mut usn = UsnWatcher::new(dir.to_path_buf(), None, 0);
        match usn.poll()? {
            UsnPollResult::Unavailable { reason } => {
                warn!("USN Journal unavailable ({reason}); falling back to notify watcher");
            }
            UsnPollResult::RescanRequired { reason } => {
                warn!("USN requires rescan ({reason}); running incremental scan first");
                cmd_index(engine, dir, mode, DEFAULT_MAX_TEXT_BYTES)?;
            }
            UsnPollResult::Changes {
                journal_id,
                next_usn,
                changed_file_names,
            } => {
                info!(
                    "USN Journal active (id={journal_id}, next_usn={next_usn}, initial_events={}); attaching notify loop",
                    changed_file_names.len()
                );
            }
        }
    }

    let watcher = NotifyFallbackWatcher::start(dir)?;
    let mut writer = engine.writer(Some(policy.writer_heap_bytes))?;
    info!("Watching '{}' (press Ctrl+C to stop)...", dir.display());

    loop {
        match watcher.receiver().recv_timeout(Duration::from_secs(2)) {
            Ok(WatchEvent::Upsert(path)) => {
                if let Ok(meta) = fs::metadata(&path) {
                    let size = meta.len();
                    let mtime = file_mtime_secs(&meta);
                    let path_str = path.to_string_lossy().into_owned();
                    match parser.parse_path(&path) {
                        Ok(content) => {
                            let title = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or_default()
                                .to_string();
                            engine.upsert_document(
                                &writer,
                                &IndexDocument {
                                    path: path_str.clone(),
                                    title,
                                    content,
                                    size,
                                    mtime,
                                    file_id: None,
                                    volume_serial: None,
                                    last_usn: None,
                                },
                            )?;
                            engine.commit(&mut writer)?;
                            info!("Updated: {path_str}");
                        }
                        Err(err) => {
                            warn!("Skipped/failed '{path_str}': {err}");
                        }
                    }
                }
            }
            Ok(WatchEvent::Remove(path)) => {
                let path_str = path.to_string_lossy().into_owned();
                engine.delete_path(&writer, &path_str)?;
                engine.commit(&mut writer)?;
                info!("Removed: {path_str}");
            }
            Ok(WatchEvent::RescanRequired(reason)) => {
                warn!("Rescan requested: {reason}");
                cmd_index(engine, dir, mode, DEFAULT_MAX_TEXT_BYTES)?;
            }
            Err(_) => {
                // Idle tick; keeps loop responsive.
            }
        }
    }
}

fn cmd_stats(engine: &SearchEngine, json: bool) -> Result<()> {
    let stats = engine.stats()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&stats)?);
        return Ok(());
    }

    println!("Index directory : {}", stats.index_dir);
    println!("Tantivy docs    : {}", stats.tantivy_docs);
    println!("Tracked files   : {}", stats.metadata.total_files);
    println!("  indexed       : {}", stats.metadata.indexed_files);
    println!("  skipped       : {}", stats.metadata.skipped_files);
    println!("  failed        : {}", stats.metadata.failed_files);
    println!("  pending       : {}", stats.metadata.pending_files);
    println!("Total bytes     : {}", stats.metadata.total_bytes);
    println!("Last USN        : {:?}", stats.metadata.last_usn);
    Ok(())
}

fn file_mtime_secs(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
