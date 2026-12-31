use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BaselineEntry {
    pub local_size: u64,
    pub local_mtime_ms: i64,
    pub remote_size: u64,
    pub remote_mtime_ms: i64,
    #[serde(default)]
    pub remote_md5: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DateArchiveEntry {
    pub size: u64,
    pub mtime_ms: i64,
    pub archived_rel_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PairBaseline {
    #[serde(default)]
    pub initialized: bool,
    /// SafeMirror / Bidirectional: files previously synchronized on THIS machine.
    #[serde(default)]
    pub files: BTreeMap<String, BaselineEntry>,
    /// SafeMirror / Bidirectional: directories previously synchronized on THIS machine.
    #[serde(default)]
    pub dirs: BTreeSet<String>,
    /// Paths the user explicitly chose to keep on remote (skip deletion until recreated locally).
    #[serde(default)]
    pub kept_remote_paths: BTreeSet<String>,
    /// DateArchive: source relative path -> archived version metadata.
    #[serde(default)]
    pub archive_records: BTreeMap<String, DateArchiveEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BaselineDisk {
    #[serde(default)]
    pairs: BTreeMap<String, PairBaseline>,
}

pub struct BaselineStore {
    path: PathBuf,
    inner: RwLock<BaselineDisk>,
}

impl BaselineStore {
    pub(crate) fn directory(&self) -> &Path {
        self.path.parent().unwrap()
    }
    pub fn new(config_dir: impl AsRef<Path>) -> Self {
        let dir = config_dir.as_ref();
        let _ = fs::create_dir_all(dir);
        let path = dir.join("baseline.v2.json");
        let loaded = Self::load_from_disk(&path);
        Self {
            path,
            inner: RwLock::new(loaded),
        }
    }

    fn load_from_disk(path: &Path) -> BaselineDisk {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<BaselineDisk>(&content) {
                return parsed;
            }
        }
        BaselineDisk::default()
    }

    pub fn get_pair(&self, pair_id: &str) -> PairBaseline {
        self.inner
            .read()
            .unwrap()
            .pairs
            .get(pair_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn save_pair(&self, pair_id: &str, baseline: PairBaseline) -> Result<(), String> {
        let disk = {
            let mut g = self.inner.write().unwrap();
            g.pairs.insert(pair_id.to_string(), baseline);
            g.clone()
        };
        self.flush(&disk)
    }

    /// Marks remote paths as explicitly kept (user chose "保留云端并跳过"),
    /// and removes them from the local baseline so they won't trigger delete prompts again
    /// unless recreated and later deleted locally.
    pub fn mark_kept_remote(&self, pair_id: &str, paths: &[String]) -> Result<(), String> {
        let disk = {
            let mut g = self.inner.write().unwrap();
            let entry = g.pairs.entry(pair_id.to_string()).or_default();
            for p in paths {
                entry.files.remove(p);
                entry.kept_remote_paths.insert(p.clone());
            }
            g.clone()
        };
        self.flush(&disk)
    }

    fn flush(&self, disk: &BaselineDisk) -> Result<(), String> {
        let json =
            serde_json::to_string_pretty(disk).map_err(|e| format!("序列化同步快照失败: {e}"))?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| format!("写入同步快照失败: {e}"))?;
        fs::rename(&tmp, &self.path).map_err(|e| format!("更新同步快照失败: {e}"))?;
        Ok(())
    }
}

/// Formats a millisecond Unix timestamp as local YYYY-MM-DD, falling back to today's local date.
pub fn date_folder_from_mtime(mtime_ms: i64) -> String {
    if mtime_ms > 0 {
        if let chrono::LocalResult::Single(dt) = Local.timestamp_millis_opt(mtime_ms) {
            return dt.format("%Y-%m-%d").to_string();
        }
    }
    Local::now().format("%Y-%m-%d").to_string()
}

/// Computes the destination relative path inside a DateArchive target folder.
/// When `flatten` is true, messy WPS cache hash folders are collapsed into `YYYY-MM-DD/filename.ext`,
/// with a deterministic 6-hex suffix appended only if another source path already claimed that target.
pub fn compute_date_archive_path(
    src_rel: &str,
    mtime_ms: i64,
    flatten: bool,
    claimed_targets: &mut BTreeMap<String, String>,
) -> String {
    let date_dir = date_folder_from_mtime(mtime_ms);
    if !flatten {
        let candidate = format!("{date_dir}/{src_rel}");
        claimed_targets.insert(candidate.clone(), src_rel.to_string());
        return candidate;
    }

    let file_name = src_rel.rsplit('/').next().unwrap_or(src_rel);
    let primary = format!("{date_dir}/{file_name}");

    match claimed_targets.get(&primary) {
        None => {
            claimed_targets.insert(primary.clone(), src_rel.to_string());
            primary
        }
        Some(existing_src) if existing_src == src_rel => primary,
        Some(_) => {
            let mut hasher = Sha256::new();
            hasher.update(src_rel.as_bytes());
            let hash_hex = format!("{:x}", hasher.finalize());
            let short = &hash_hex[..6];
            let disambiguated = match file_name.rsplit_once('.') {
                Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
                    format!("{date_dir}/{stem}_{short}.{ext}")
                }
                _ => format!("{date_dir}/{file_name}_{short}"),
            };
            claimed_targets.insert(disambiguated.clone(), src_rel.to_string());
            disambiguated
        }
    }
}

/// Builds a conflict-copy path in the same folder: `dir/report (冲突副本_20261229-153012).docx`.
pub fn make_conflict_copy_path(rel_posix: &str) -> String {
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let (dir_prefix, file_name) = match rel_posix.rsplit_once('/') {
        Some((dir, name)) => (format!("{dir}/"), name),
        None => (String::new(), rel_posix),
    };
    let conflict_name = match file_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
            format!("{stem} (冲突副本_{stamp}).{ext}")
        }
        _ => format!("{file_name} (冲突副本_{stamp})"),
    };
    format!("{dir_prefix}{conflict_name}")
}
