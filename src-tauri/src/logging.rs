//! A small file logger: `otherlook.log` next to the database (info and up; debug with
//! `OTHERLOOK_LOG=debug`). Started fresh when it passes 5 MB. Also echoed to stderr in
//! debug builds.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

use log::{Level, LevelFilter, Log, Metadata, Record};

const MAX_SIZE: u64 = 5 * 1024 * 1024;

struct FileLogger {
    file: Mutex<Option<File>>,
    level: LevelFilter,
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        // The HTML parser warns about every malformed newsletter it repairs; that's
        // expected input for a mail client, so only its errors are worth keeping.
        if metadata.target().starts_with("html5ever") || metadata.target().starts_with("markup5ever") {
            return metadata.level() <= Level::Error;
        }
        metadata.level() <= self.level
            && (metadata.level() <= Level::Warn
                || metadata.target().starts_with("otherlook"))
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "{} {:<5} {}: {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            record.level(),
            record.target(),
            record.args()
        );
        if cfg!(debug_assertions) {
            eprint!("{line}");
        }
        if let Some(f) = self.file.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
    }

    fn flush(&self) {
        if let Some(f) = self.file.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = f.flush();
        }
    }
}

pub fn init(path: &Path) {
    if std::fs::metadata(path).map(|m| m.len() > MAX_SIZE).unwrap_or(false) {
        let _ = std::fs::remove_file(path);
    }
    let file = OpenOptions::new().create(true).append(true).open(path).ok();
    let level = match std::env::var("OTHERLOOK_LOG").ok().as_deref() {
        Some("debug") => LevelFilter::Debug,
        Some("trace") => LevelFilter::Trace,
        Some("warn") => LevelFilter::Warn,
        _ => LevelFilter::Info,
    };
    if log::set_boxed_logger(Box::new(FileLogger { file: Mutex::new(file), level })).is_ok() {
        log::set_max_level(level);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logger(level: LevelFilter) -> FileLogger {
        FileLogger { file: Mutex::new(None), level }
    }

    fn enabled(l: &FileLogger, target: &str, level: Level) -> bool {
        l.enabled(&Metadata::builder().target(target).level(level).build())
    }

    #[test]
    fn html_parser_logs_only_errors() {
        for level in [LevelFilter::Info, LevelFilter::Trace] {
            let l = logger(level);
            for target in ["html5ever::tree_builder", "html5ever", "markup5ever::interface"] {
                assert!(!enabled(&l, target, Level::Warn), "{target} warn at {level}");
                assert!(!enabled(&l, target, Level::Info), "{target} info at {level}");
                assert!(enabled(&l, target, Level::Error), "{target} error at {level}");
            }
        }
    }

    #[test]
    fn other_targets_keep_their_levels() {
        let l = logger(LevelFilter::Info);
        assert!(enabled(&l, "otherlook_engine::sync", Level::Info));
        assert!(!enabled(&l, "otherlook_engine::sync", Level::Debug));
        assert!(enabled(&l, "rustls::conn", Level::Warn));
        assert!(!enabled(&l, "rustls::conn", Level::Info));

        let l = logger(LevelFilter::Debug);
        assert!(enabled(&l, "otherlook_engine::sync", Level::Debug));
        assert!(!enabled(&l, "rustls::conn", Level::Debug));

        let l = logger(LevelFilter::Warn);
        assert!(!enabled(&l, "otherlook_engine::sync", Level::Info));
        assert!(enabled(&l, "otherlook_engine::sync", Level::Warn));
    }
}
