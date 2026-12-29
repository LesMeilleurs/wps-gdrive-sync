use globset::{Glob, GlobSet, GlobSetBuilder};

pub struct IgnoreMatcher {
    set: GlobSet,
    excluded_top_dirs: Vec<String>,
    max_file_size_bytes: u64,
}

impl IgnoreMatcher {
    pub fn new(patterns: &[String], excluded_top_dirs: Vec<String>, max_file_size_mb: u64) -> Self {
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
        Self {
            set,
            excluded_top_dirs,
            max_file_size_bytes: max_file_size_mb.saturating_mul(1024 * 1024),
        }
    }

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

    pub fn exceeds_max_size(&self, size_bytes: u64) -> bool {
        self.max_file_size_bytes > 0 && size_bytes > self.max_file_size_bytes
    }
}
