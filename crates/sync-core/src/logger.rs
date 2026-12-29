use crate::types::LogEntry;
use chrono::Local;
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tokio::sync::broadcast;

const MAX_LOG_SIZE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_MEMORY_ENTRIES: usize = 1000;

pub struct AppLogger {
    file_path: PathBuf,
    entries: Mutex<VecDeque<LogEntry>>,
    tx: broadcast::Sender<LogEntry>,
}

impl AppLogger {
    pub fn new(log_dir: impl AsRef<Path>, file_name: &str) -> Self {
        let dir = log_dir.as_ref();
        let _ = fs::create_dir_all(dir);
        let file_path = dir.join(file_name);
        let (tx, _) = broadcast::channel(256);

        let mut entries = VecDeque::with_capacity(MAX_MEMORY_ENTRIES);
        if let Ok(content) = fs::read_to_string(&file_path) {
            for line in content.lines().rev().take(250).collect::<Vec<_>>().into_iter().rev() {
                if let Some(parsed) = Self::parse_line(line) {
                    entries.push_back(parsed);
                }
            }
        }

        Self {
            file_path,
            entries: Mutex::new(entries),
            tx,
        }
    }

    fn parse_line(line: &str) -> Option<LogEntry> {
        if line.trim().is_empty() {
            return None;
        }
        if line.len() > 26 && line.as_bytes().get(20) == Some(&b'[') {
            let ts = &line[0..19];
            if let Some(end_bracket) = line[21..].find(']') {
                let lvl = &line[21..21 + end_bracket];
                let msg = line[21 + end_bracket + 1..].trim_start();
                return Some(LogEntry {
                    timestamp: ts.to_string(),
                    level: lvl.to_string(),
                    message: msg.to_string(),
                });
            }
        }
        Some(LogEntry {
            timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            level: "INFO".to_string(),
            message: line.to_string(),
        })
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LogEntry> {
        self.tx.subscribe()
    }

    pub fn log(&self, level: &str, message: impl Into<String>) {
        let entry = LogEntry {
            timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            level: level.to_string(),
            message: message.into(),
        };

        {
            let mut guard = self.entries.lock().unwrap();
            if guard.len() >= MAX_MEMORY_ENTRIES {
                guard.pop_front();
            }
            guard.push_back(entry.clone());
        }

        self.rotate_if_needed();
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file_path)
        {
            let _ = writeln!(f, "{} [{}] {}", entry.timestamp, entry.level, entry.message);
        }

        let _ = self.tx.send(entry);
    }

    pub fn info(&self, msg: impl Into<String>) {
        self.log("INFO", msg);
    }

    pub fn warn(&self, msg: impl Into<String>) {
        self.log("WARN", msg);
    }

    pub fn error(&self, msg: impl Into<String>) {
        self.log("ERROR", msg);
    }

    pub fn debug(&self, msg: impl Into<String>) {
        self.log("DEBUG", msg);
    }

    pub fn get_entries(&self, limit: usize) -> Vec<LogEntry> {
        let guard = self.entries.lock().unwrap();
        let total = guard.len();
        let skip = total.saturating_sub(limit);
        guard.iter().skip(skip).cloned().collect()
    }

    pub fn clear(&self) {
        self.entries.lock().unwrap().clear();
        let _ = fs::write(&self.file_path, "");
    }

    fn rotate_if_needed(&self) {
        if let Ok(meta) = fs::metadata(&self.file_path) {
            if meta.len() >= MAX_LOG_SIZE_BYTES {
                let backup = self.file_path.with_extension("log.1");
                let _ = fs::remove_file(&backup);
                let _ = fs::rename(&self.file_path, &backup);
            }
        }
    }
}
