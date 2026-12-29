use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::HashSet;

pub struct IgnoreMatcher {
    set: GlobSet,
    excluded_top_dirs: Vec<String>,
    max_file_size_bytes: u64,
    allowed_extensions: Option<HashSet<String>>,
}

impl IgnoreMatcher {
    pub fn new(patterns: &[String], excluded_top_dirs: Vec<String>, max_file_size_mb: u64) -> Self {
        Self::with_whitelist(patterns, excluded_top_dirs, max_file_size_mb, None)
    }

    pub fn with_whitelist(
        patterns: &[String],
        excluded_top_dirs: Vec<String>,
        max_file_size_mb: u64,
        allowed_extensions: Option<&[String]>,
    ) -> Self {
        let mut builder = GlobSetBuilder::new();
        for raw in patterns {
            let trimmed = raw.trim().trim_end_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(g) = Glob::new(trimmed) {
                builder.add(g);
            }
            if !trimmed.contains('/') {
                if let Ok(g) = Glob::new(&format!("**/{trimmed}")) {
                    builder.add(g);
                }
            }
        }
        let set = builder.build().unwrap_or_else(|_| GlobSet::empty());
        let ext_set = allowed_extensions.map(|exts| {
            exts.iter()
                .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect::<HashSet<_>>()
        });
        Self {
            set,
            excluded_top_dirs,
            max_file_size_bytes: max_file_size_mb.saturating_mul(1024 * 1024),
            allowed_extensions: ext_set,
        }
    }

    /// Checks whether a directory or file path is excluded by ignore rules or top-level exclusions.
    pub fn is_ignored_path(&self, rel_posix: &str) -> bool {
        if rel_posix.is_empty() {
            return false;
        }
        let mut segments = rel_posix.split('/');
        if let Some(first) = segments.next() {
            if self.excluded_top_dirs.iter().any(|d| d == first) {
                return true;
            }
        }
        if self.set.is_match(rel_posix) {
            return true;
        }
        for part in rel_posix.split('/') {
            if self.set.is_match(part) {
                return true;
            }
        }
        false
    }

    /// Checks whether a regular file should be synced (passes ignore rules AND optional extension whitelist).
    pub fn is_allowed_file(&self, rel_posix: &str) -> bool {
        if self.is_ignored_path(rel_posix) {
            return false;
        }
        let Some(ref allowed) = self.allowed_extensions else {
            return true;
        };
        let file_name = rel_posix.rsplit('/').next().unwrap_or(rel_posix);
        // Reject hidden dotfiles like ".DS_Store" or ".lock"
        if file_name.starts_with('.') {
            return false;
        }
        match file_name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
                allowed.contains(&ext.to_ascii_lowercase())
            }
            _ => false,
        }
    }

    pub fn is_whitelist_enabled(&self) -> bool {
        self.allowed_extensions.is_some()
    }

    pub fn exceeds_max_size(&self, size_bytes: u64) -> bool {
        self.max_file_size_bytes > 0 && size_bytes > self.max_file_size_bytes
    }
}
