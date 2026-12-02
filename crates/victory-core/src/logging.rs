//! One tracing setup for every binary.
//!
//! Filter with `VICTORY_LOG` (falls back to `RUST_LOG`), e.g.
//! `VICTORY_LOG=victory_loader=trace,info`. Debug and trace output exist
//! only in builds with the `diagnostics` feature; a plain release build
//! logs info and above whatever the filter asks for.

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

pub fn init(default_level: &str) {
    let filter = std::env::var("VICTORY_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(default_level));
    let _ = tracing_subscriber::registry()
        .with(CAP)
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_writer(std::io::stderr),
        )
        .with(log_file().map(|file| {
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
        }))
        .try_init();
}

/// `VICTORY_LOG_FILE=<path>`: the same lines also go to that file (created
/// or truncated), so a run's numbers can be read afterwards. Logs carry game
/// data, so the path must be outside the repository (`policy`); a refused or
/// unopenable path is reported on stderr and the run goes on without it.
fn log_file() -> Option<std::fs::File> {
    let path = std::path::PathBuf::from(std::env::var_os("VICTORY_LOG_FILE")?);
    if let Err(e) = crate::policy::ensure_outside_repo(&path) {
        eprintln!("VIctory: VICTORY_LOG_FILE refused: {e}");
        return None;
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(dir);
    }
    // Emptied, then written at its end: `last_words` appends to it through a
    // handle of its own, and a handle that writes at its own position would
    // write over those lines.
    std::fs::File::create(&path)
        .and_then(|_| std::fs::OpenOptions::new().append(true).open(&path))
        .map_err(|e| eprintln!("VIctory: VICTORY_LOG_FILE {}: {e}", path.display()))
        .ok()
}
