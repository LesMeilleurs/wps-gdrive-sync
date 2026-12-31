use crate::ignore::IgnoreMatcher;
use crate::logger::AppLogger;
use crate::state::{
    compute_date_archive_path, make_conflict_copy_path, BaselineEntry, BaselineStore,
    DateArchiveEntry, PairBaseline,
};
use crate::types::{
    DeletePolicy, FolderPair, PairSyncMode, PendingDeleteWarning, SyncActivityItem, SyncProgress,
};
use chrono::Utc;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, UNIX_EPOCH};
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct FileMeta {
    pub size: u64,
    pub mtime_ms: i64,
}

#[derive(Debug, Default)]
pub struct TreeScan {
    pub dirs: BTreeSet<String>,
    pub files: BTreeMap<String, FileMeta>,
}

#[derive(Debug, Default)]
pub struct PairSyncResult {
    pub added: usize,
    pub updated: usize,
    pub deleted: usize,
    pub pulled: usize,
    pub archived: usize,
    pub protected: usize,
    pub folders_created: usize,
    pub folders_deleted: usize,
    pub pullback_count: usize,
    pub tracked_files: usize,
    pub tracked_folders: usize,
    pub bytes_transferred: u64,
    pub pending_delete: Option<PendingDeleteWarning>,
}

pub struct LocalSyncOptions<'a> {
    pub pair: &'a FolderPair,
    pub gdrive_local_root: &'a Path,
    pub ignore: &'a IgnoreMatcher,
    pub baseline_store: &'a BaselineStore,
    pub delete_policy: &'a DeletePolicy,
    pub bulk_delete_guard_enabled: bool,
    pub bulk_delete_threshold: usize,
    pub bulk_delete_ratio_percent: u8,
    pub force_allow_bulk_delete: bool,
    pub approved_paths: Option<&'a [String]>,
    pub ai_pullback_enabled: bool,
    pub ai_pullback_subfolder: &'a str,
    pub cancel_flag: &'a AtomicBool,
    pub logger: &'a AppLogger,
}

pub(crate) fn mtime_millis(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn meta_matches(a_size: u64, a_mtime: i64, b_size: u64, b_mtime: i64) -> bool {
    a_size == b_size && (a_mtime - b_mtime).abs() <= 2000
}

pub fn scan_local_tree(root: &Path, ignore: &IgnoreMatcher) -> TreeScan {
    let mut scan = TreeScan::default();
    if !root.exists() {
        return scan;
    }

    let mut it = WalkDir::new(root).min_depth(1).into_iter();
    while let Some(entry_res) = it.next() {
        let Ok(entry) = entry_res else {
            continue;
        };
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let rel_posix = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if rel_posix.is_empty() {
            continue;
        }
        if entry.file_type().is_dir() {
            if ignore.is_ignored_path(&rel_posix) {
                it.skip_current_dir();
                continue;
            }
            scan.dirs.insert(rel_posix);
        } else if entry.file_type().is_file() {
            if !ignore.is_allowed_file(&rel_posix) {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if ignore.exceeds_max_size(meta.len()) {
                    continue;
                }
                scan.files.insert(
                    rel_posix,
                    FileMeta {
                        size: meta.len(),
                        mtime_ms: mtime_millis(&meta),
                    },
                );
            }
        }
    }
    scan
}

fn copy_file_streaming_atomic<F>(
    src: &Path,
    dst: &Path,
    cancel_flag: &AtomicBool,
    mut on_chunk: F,
) -> Result<u64, String>
where
    F: FnMut(u64),
{
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目标目录失败: {e}"))?;
    }
    let tmp_name = format!(
        ".wpssync_tmp_{}_{}",
        std::process::id(),
        dst.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string())
    );
    let tmp_path = dst.with_file_name(tmp_name);

    let copy_res = (|| -> Result<u64, String> {
        let mut reader = File::open(src).map_err(|e| format!("打开源文件失败: {e}"))?;
        let mut writer = File::create(&tmp_path).map_err(|e| format!("创建临时文件失败: {e}"))?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            if cancel_flag.load(Ordering::Relaxed) {
                return Err("同步已取消".to_string());
            }
            let n = reader.read(&mut buf).map_err(|e| format!("读取源文件失败: {e}"))?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .map_err(|e| format!("写入目标文件失败: {e}"))?;
            total += n as u64;
            on_chunk(n as u64);
        }
        writer.flush().map_err(|e| format!("刷新文件缓冲失败: {e}"))?;
        if let Ok(src_meta) = fs::metadata(src) {
            if let Ok(mtime) = src_meta.modified() {
                let _ = writer.set_modified(mtime);
            }
        }
        drop(writer);
        fs::rename(&tmp_path, dst).map_err(|e| format!("原子替换目标文件失败: {e}"))?;
        Ok(total)
    })();

    if copy_res.is_err() && tmp_path.exists() {
        let _ = fs::remove_file(&tmp_path);
    }
    copy_res
}

pub(crate) fn delete_path_with_policy(
    path: &Path,
    policy: &DeletePolicy,
    is_dir: bool,
) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    match policy {
        DeletePolicy::Trash => {
            trash::delete(path).map_err(|e| format!("移入回收站失败，已保留文件：{e}"))
        }
        DeletePolicy::Permanent => {
            if is_dir {
                fs::remove_dir(path).map_err(|e| format!("删除目录失败: {e}"))
            } else {
                fs::remove_file(path).map_err(|e| format!("删除文件失败: {e}"))
            }
        }
    }
}

pub fn resolve_target_root(gdrive_local_root: &Path, subfolder: &str) -> PathBuf {
    let mut p = gdrive_local_root.to_path_buf();
    for seg in subfolder.split('/').filter(|s| !s.is_empty()) {
        p.push(seg);
    }
    p
}

fn read_meta(path: &Path) -> Option<FileMeta> {
    fs::metadata(path).ok().map(|m| FileMeta {
        size: m.len(),
        mtime_ms: mtime_millis(&m),
    })
}

/// Pulls specific remote relative paths from a local Google Drive mount back to the local WPS dir
/// and updates the pair's baseline so they are immediately tracked as synced.
pub fn pull_remote_paths_local(
    pair: &FolderPair,
    gdrive_local_root: &Path,
    paths: &[String],
    baseline_store: &BaselineStore,
    cancel_flag: &AtomicBool,
    logger: &AppLogger,
) -> Result<usize, String> {
    let local_root = PathBuf::from(&pair.local_wps_dir);
    let target_root = resolve_target_root(gdrive_local_root, &pair.gdrive_subfolder);
    if !local_root.exists() || !target_root.exists() {
        return Err("本机 WPS 目录或 Google Drive 目标目录不可访问".to_string());
    }
    let mut baseline = baseline_store.get_pair(&pair.id);
    let mut pulled = 0usize;

    for rel in paths {
        if cancel_flag.load(Ordering::Relaxed) {
            break;
        }
        let src = target_root.join(rel);
        let dst = local_root.join(rel);
        if !src.is_file() {
            continue;
        }
        let copied = copy_file_streaming_atomic(&src, &dst, cancel_flag, |_| {})?;
        if let (Some(lm), Some(rm)) = (read_meta(&dst), read_meta(&src)) {
            baseline.files.insert(
                rel.clone(),
                BaselineEntry {
                    local_size: lm.size,
                    local_mtime_ms: lm.mtime_ms,
                    remote_size: rm.size,
                    remote_mtime_ms: rm.mtime_ms,
                    remote_md5: None,
                },
            );
            baseline.kept_remote_paths.remove(rel);
        }
        pulled += 1;
        logger.info(format!("[从云端拉回本机] {} ({} B)", rel, copied));
    }

    baseline.initialized = true;
    let _ = baseline_store.save_pair(&pair.id, baseline);
    Ok(pulled)
}

fn sync_local_date_archive<FP, FA>(
    opts: &LocalSyncOptions<'_>,
    canon_local: &Path,
    canon_target: &Path,
    mut on_progress: FP,
    mut on_activity: FA,
) -> Result<PairSyncResult, String>
where
    FP: FnMut(SyncProgress),
    FA: FnMut(SyncActivityItem),
{
    let local_tree = scan_local_tree(canon_local, opts.ignore);
    let mut baseline = opts.baseline_store.get_pair(&opts.pair.id);

    // Pre-seed claimed target paths from prior archive records so collision suffixes remain deterministic
    let mut claimed_targets: BTreeMap<String, String> = BTreeMap::new();
    for (src_rel, rec) in &baseline.archive_records {
        claimed_targets.insert(rec.archived_rel_path.clone(), src_rel.clone());
    }

    let mut archive_queue: Vec<(String, String, FileMeta)> = Vec::new();
    let mut total_bytes = 0u64;

    for (src_rel, lmeta) in &local_tree.files {
        let already_archived = baseline
            .archive_records
            .get(src_rel)
            .map(|rec| {
                meta_matches(rec.size, rec.mtime_ms, lmeta.size, lmeta.mtime_ms)
                    && canon_target.join(&rec.archived_rel_path).exists()
            })
            .unwrap_or(false);

        if already_archived {
            continue;
        }

        let target_rel = compute_date_archive_path(
            src_rel,
            lmeta.mtime_ms,
            opts.pair.flatten_date_archive,
            &mut claimed_targets,
        );
        let dst = canon_target.join(&target_rel);

        // Even if baseline was wiped (e.g. another computer already archived the same file), skip identical copy
        if let Some(rmeta) = read_meta(&dst) {
            if meta_matches(rmeta.size, rmeta.mtime_ms, lmeta.size, lmeta.mtime_ms) {
                baseline.archive_records.insert(
                    src_rel.clone(),
                    DateArchiveEntry {
                        size: lmeta.size,
                        mtime_ms: lmeta.mtime_ms,
                        archived_rel_path: target_rel,
                    },
                );
                continue;
            }
        }

        total_bytes += lmeta.size;
        archive_queue.push((src_rel.clone(), target_rel, lmeta.clone()));
    }

    let total_ops = archive_queue.len();
    let mut completed_ops = 0usize;
    let mut bytes_transferred = 0u64;
    let mut archived = 0usize;
    let started = Instant::now();
    let mut last_emit = Instant::now();

    let make_progress = |phase: &str, file: &str, done_ops: usize, done_bytes: u64, arch_c: usize| {
        let elapsed = started.elapsed().as_secs_f64().max(0.05);
        let speed = (done_bytes as f64 / elapsed) as u64;
        let percent = if total_bytes > 0 {
            ((done_bytes as f64 / total_bytes as f64) * 90.0
                + (done_ops as f64 / total_ops.max(1) as f64) * 10.0)
                .min(100.0) as u8
        } else if total_ops == 0 {
            100
        } else {
            ((done_ops * 100) / total_ops).min(100) as u8
        };
        SyncProgress {
            phase: phase.to_string(),
            current_pair: opts.pair.name.clone(),
            current_file: file.to_string(),
            completed_ops: done_ops,
            total_ops,
            percent,
            bytes_transferred: done_bytes,
            total_bytes,
            speed_bytes_per_sec: speed,
            added_count: arch_c,
            updated_count: 0,
            deleted_count: 0,
        }
    };

    for (src_rel, target_rel, lmeta) in archive_queue {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let src = canon_local.join(&src_rel);
        let dst = canon_target.join(&target_rel);
        if !src.exists() {
            completed_ops += 1;
            continue;
        }
        on_progress(make_progress(
            "uploading",
            &target_rel,
            completed_ops,
            bytes_transferred,
            archived,
        ));

        let copied = copy_file_streaming_atomic(&src, &dst, opts.cancel_flag, |chunk| {
            bytes_transferred += chunk;
            if last_emit.elapsed().as_millis() >= 120 {
                last_emit = Instant::now();
                on_progress(make_progress(
                    "uploading",
                    &target_rel,
                    completed_ops,
                    bytes_transferred,
                    archived,
                ));
            }
        })?;

        baseline.archive_records.insert(
            src_rel.clone(),
            DateArchiveEntry {
                size: lmeta.size,
                mtime_ms: lmeta.mtime_ms,
                archived_rel_path: target_rel.clone(),
            },
        );
        archived += 1;
        completed_ops += 1;
        opts.logger
            .info(format!("[按日期归档] {} ({} B)", target_rel, copied));
        on_activity(SyncActivityItem {
            id: format!("{:x}", rand::random::<u64>()),
            timestamp: Utc::now().to_rfc3339(),
            pair_name: opts.pair.name.clone(),
            action: "archived".to_string(),
            relative_path: target_rel.clone(),
            local_full_path: Some(src.to_string_lossy().to_string()),
            size_bytes: Some(copied),
            message: None,
        });
        on_progress(make_progress(
            "uploading",
            &target_rel,
            completed_ops,
            bytes_transferred,
            archived,
        ));
    }

    baseline.initialized = true;
    let _ = opts.baseline_store.save_pair(&opts.pair.id, baseline);

    on_progress(make_progress(
        "finalizing",
        "",
        total_ops,
        bytes_transferred,
        archived,
    ));

    Ok(PairSyncResult {
        archived,
        tracked_files: local_tree.files.len(),
        tracked_folders: local_tree.dirs.len(),
        bytes_transferred,
        ..Default::default()
    })
}

pub fn sync_local_folder_mirror<FP, FA>(
    opts: LocalSyncOptions<'_>,
    mut on_progress: FP,
    mut on_activity: FA,
) -> Result<PairSyncResult, String>
where
    FP: FnMut(SyncProgress),
    FA: FnMut(SyncActivityItem),
{
    if opts.pair.sync_mode == PairSyncMode::WpsBridge {
        return crate::bridge::run(
            opts,
            on_progress,
            on_activity,
            Utc::now().timestamp(),
            |path| delete_path_with_policy(path, &DeletePolicy::Trash, false),
        );
    }
    let local_root = PathBuf::from(&opts.pair.local_wps_dir);
    if !local_root.exists() || !local_root.is_dir() {
        return Err(format!("本地 WPS 目录不存在或不可访问：{}", local_root.display()));
    }
    if !opts.gdrive_local_root.exists() || !opts.gdrive_local_root.is_dir() {
        return Err(format!(
            "Google Drive 根目录不存在或未挂载：{}",
            opts.gdrive_local_root.display()
        ));
    }

    let target_root = resolve_target_root(opts.gdrive_local_root, &opts.pair.gdrive_subfolder);
    let canon_local = fs::canonicalize(&local_root).unwrap_or_else(|_| local_root.clone());
    fs::create_dir_all(&target_root).map_err(|e| format!("无法创建 Google Drive 子文件夹: {e}"))?;
    let canon_target = fs::canonicalize(&target_root).unwrap_or_else(|_| target_root.clone());

    if canon_target == canon_local
        || canon_target.starts_with(&canon_local)
        || canon_local.starts_with(&canon_target)
    {
        return Err("本机 WPS 目录与 Google Drive 目标目录不能相同或互相包含。".to_string());
    }

    on_progress(SyncProgress {
        phase: "scanning".to_string(),
        current_pair: opts.pair.name.clone(),
        current_file: "正在扫描目录结构差异...".to_string(),
        ..Default::default()
    });

    if opts.pair.sync_mode == PairSyncMode::DateArchive {
        return sync_local_date_archive(&opts, &canon_local, &canon_target, on_progress, on_activity);
    }

    let is_bidi = opts.pair.sync_mode == PairSyncMode::Bidirectional;
    let local_tree = scan_local_tree(&canon_local, opts.ignore);
    let remote_tree = scan_local_tree(&canon_target, opts.ignore);
    let prev_baseline = opts.baseline_store.get_pair(&opts.pair.id);
    let mut next_baseline = PairBaseline {
        initialized: true,
        files: BTreeMap::new(),
        dirs: BTreeSet::new(),
        kept_remote_paths: prev_baseline.kept_remote_paths.clone(),
        archive_records: prev_baseline.archive_records.clone(),
    };

    let mut dirs_to_create: Vec<String> = local_tree
        .dirs
        .iter()
        .filter(|d| !remote_tree.dirs.contains(*d))
        .cloned()
        .collect();
    dirs_to_create.sort_by_key(|d| d.matches('/').count());

    let mut files_to_add = Vec::new();
    let mut files_to_update = Vec::new();
    let mut files_to_pull = Vec::new();
    let mut files_to_conflict = Vec::new();
    let mut local_files_to_delete = Vec::new();
    let mut candidate_remote_deletes = Vec::new();
    let mut protected_count = 0usize;
    let mut total_bytes = 0u64;

    // Track which remote files will still exist on remote after sync (to guard folder deletion)
    let mut remaining_remote_files: BTreeSet<String> = remote_tree.files.keys().cloned().collect();

    // 1. Inspect every file present locally
    for (rel, lmeta) in &local_tree.files {
        // File exists locally -> clear any prior "keep remote" suppression
        next_baseline.kept_remote_paths.remove(rel);

        match (prev_baseline.files.get(rel), remote_tree.files.get(rel)) {
            // Exists locally, missing on remote
            (Some(base), None) => {
                let local_unchanged =
                    meta_matches(lmeta.size, lmeta.mtime_ms, base.local_size, base.local_mtime_ms);
                if is_bidi && local_unchanged {
                    // Another device deleted this file from Google Drive while local remained untouched
                    local_files_to_delete.push(rel.clone());
                } else {
                    files_to_add.push(rel.clone());
                    total_bytes += lmeta.size;
                }
            }
            (None, None) => {
                files_to_add.push(rel.clone());
                total_bytes += lmeta.size;
            }
            // Exists on both local & remote, no baseline yet (first sync or newly converged)
            (None, Some(rmeta)) => {
                if meta_matches(lmeta.size, lmeta.mtime_ms, rmeta.size, rmeta.mtime_ms) {
                    next_baseline.files.insert(
                        rel.clone(),
                        BaselineEntry {
                            local_size: lmeta.size,
                            local_mtime_ms: lmeta.mtime_ms,
                            remote_size: rmeta.size,
                            remote_mtime_ms: rmeta.mtime_ms,
                            remote_md5: None,
                        },
                    );
                } else if lmeta.mtime_ms > rmeta.mtime_ms + 2000 {
                    files_to_update.push(rel.clone());
                    total_bytes += lmeta.size;
                } else if rmeta.mtime_ms > lmeta.mtime_ms + 2000 {
                    if is_bidi {
                        files_to_pull.push(rel.clone());
                        total_bytes += rmeta.size;
                    } else {
                        // SafeMirror: NEVER overwrite newer remote with stale local!
                        protected_count += 1;
                        opts.logger.warn(format!(
                            "[防旧盖新保护] 云端版本较新，已跳过本机旧版覆盖：{}",
                            rel
                        ));
                    }
                } else if is_bidi {
                    files_to_conflict.push(rel.clone());
                    total_bytes += lmeta.size + rmeta.size;
                } else {
                    files_to_update.push(rel.clone());
                    total_bytes += lmeta.size;
                }
            }
            // Exists on all three: baseline, local, remote (true 3-way diff!)
            (Some(base), Some(rmeta)) => {
                let local_changed =
                    !meta_matches(lmeta.size, lmeta.mtime_ms, base.local_size, base.local_mtime_ms);
                let remote_changed = !meta_matches(
                    rmeta.size,
                    rmeta.mtime_ms,
                    base.remote_size,
                    base.remote_mtime_ms,
                );

                if !local_changed && !remote_changed {
                    next_baseline.files.insert(rel.clone(), base.clone());
                } else if local_changed && !remote_changed {
                    files_to_update.push(rel.clone());
                    total_bytes += lmeta.size;
                } else if !local_changed && remote_changed {
                    if is_bidi {
                        files_to_pull.push(rel.clone());
                        total_bytes += rmeta.size;
                    } else {
                        // SafeMirror: keep previous baseline & protect newer remote edits!
                        next_baseline.files.insert(rel.clone(), base.clone());
                        protected_count += 1;
                        opts.logger.warn(format!(
                            "[防旧盖新保护] 另一台设备更新了云端文件，已保护不被本机旧版覆盖：{}",
                            rel
                        ));
                    }
                } else if meta_matches(lmeta.size, lmeta.mtime_ms, rmeta.size, rmeta.mtime_ms) {
                    // Both sides converged to the same version
                    next_baseline.files.insert(
                        rel.clone(),
                        BaselineEntry {
                            local_size: lmeta.size,
                            local_mtime_ms: lmeta.mtime_ms,
                            remote_size: rmeta.size,
                            remote_mtime_ms: rmeta.mtime_ms,
                            remote_md5: None,
                        },
                    );
                } else {
                    // Both sides modified independently -> conflict-safe preservation
                    files_to_conflict.push(rel.clone());
                    total_bytes += lmeta.size + rmeta.size;
                }
            }
        }
    }

    // 2. Inspect every file present on remote but missing locally
    for (rel, rmeta) in &remote_tree.files {
        if local_tree.files.contains_key(rel) {
            continue;
        }
        match prev_baseline.files.get(rel) {
            None => {
                // THIS MACHINE NEVER SAW THIS FILE LOCALLY!
                // e.g. Created on work PC / another home PC, WPS hasn't cached it here yet.
                if is_bidi {
                    files_to_pull.push(rel.clone());
                    total_bytes += rmeta.size;
                } else {
                    opts.logger.debug(format!(
                        "[多端保护] 云端存在本机未见过的文件，已保留不删除：{}",
                        rel
                    ));
                }
            }
            Some(base) => {
                if next_baseline.kept_remote_paths.contains(rel) {
                    continue;
                }
                let remote_changed = !meta_matches(
                    rmeta.size,
                    rmeta.mtime_ms,
                    base.remote_size,
                    base.remote_mtime_ms,
                );
                if remote_changed {
                    // Remote was edited by another device after we last synced it!
                    if is_bidi {
                        files_to_pull.push(rel.clone());
                        total_bytes += rmeta.size;
                    } else {
                        protected_count += 1;
                        opts.logger.warn(format!(
                            "[多端保护] 本机缺失但云端已有新修改，已保留云端版本：{}",
                            rel
                        ));
                    }
                } else {
                    // Previously existed on this machine and remote unchanged -> genuine local deletion
                    candidate_remote_deletes.push(rel.clone());
                }
            }
        }
    }

    // 3. Non-blocking Bulk Delete Guard
    let mut pending_delete_warning: Option<PendingDeleteWarning> = None;
    let files_to_delete: Vec<String>;

    if opts.bulk_delete_guard_enabled
        && !opts.force_allow_bulk_delete
        && !candidate_remote_deletes.is_empty()
    {
        let total_remote = remote_tree.files.len().max(1);
        let ratio_pct = (candidate_remote_deletes.len() * 100) / total_remote;
        let exceeds_count = candidate_remote_deletes.len() >= opts.bulk_delete_threshold;
        let exceeds_ratio = candidate_remote_deletes.len() >= 3
            && ratio_pct >= opts.bulk_delete_ratio_percent as usize;

        if exceeds_count || exceeds_ratio {
            let warning = PendingDeleteWarning {
                pair_id: opts.pair.id.clone(),
                pair_name: opts.pair.name.clone(),
                delete_count: candidate_remote_deletes.len(),
                total_remote_files: remote_tree.files.len(),
                sample_paths: candidate_remote_deletes.iter().take(8).cloned().collect(),
                all_paths: candidate_remote_deletes.clone(),
                created_at: Utc::now().to_rfc3339(),
            };
            opts.logger.warn(format!(
                "[防误删护栏] 任务「{}」检测到 {} 个本机曾同步过的文件已消失（占比 {}%），已挂起删除待确认；其余新增与更新将继续同步。",
                opts.pair.name,
                candidate_remote_deletes.len(),
                ratio_pct
            ));
            // Keep deferred files in next_baseline so user can choose Approve / Skip / Pull
            for rel in &candidate_remote_deletes {
                if let Some(base) = prev_baseline.files.get(rel) {
                    next_baseline.files.insert(rel.clone(), base.clone());
                }
            }
            pending_delete_warning = Some(warning);
            files_to_delete = Vec::new();
        } else {
            files_to_delete = candidate_remote_deletes;
        }
    } else {
        files_to_delete = candidate_remote_deletes;
    }

    for rel in &files_to_delete {
        remaining_remote_files.remove(rel);
    }
    for rel in &files_to_add {
        remaining_remote_files.insert(rel.clone());
    }

    // Only delete remote folders that were previously tracked on this machine, are now gone locally,
    // AND do not contain any remaining/protected/remote-only files!
    let mut dirs_to_delete: Vec<String> = if pending_delete_warning.is_some() {
        Vec::new()
    } else {
        remote_tree
            .dirs
            .iter()
            .filter(|d| {
                prev_baseline.dirs.contains(*d)
                    && !local_tree.dirs.contains(*d)
                    && !remaining_remote_files
                        .iter()
                        .any(|f| f.starts_with(&format!("{d}/")))
            })
            .cloned()
            .collect()
    };
    dirs_to_delete.sort_by(|a, b| b.matches('/').count().cmp(&a.matches('/').count()));

    let total_ops = dirs_to_create.len()
        + files_to_add.len()
        + files_to_update.len()
        + files_to_pull.len()
        + files_to_conflict.len()
        + local_files_to_delete.len()
        + files_to_delete.len()
        + dirs_to_delete.len();

    let mut completed_ops = 0usize;
    let mut bytes_transferred = 0u64;
    let mut added = 0usize;
    let mut updated = 0usize;
    let mut deleted = 0usize;
    let mut pulled = 0usize;
    let mut folders_created = 0usize;
    let mut folders_deleted = 0usize;
    let started = Instant::now();

    let make_progress = |phase: &str,
                         file: &str,
                         done_ops: usize,
                         done_bytes: u64,
                         add_c: usize,
                         upd_c: usize,
                         del_c: usize|
     -> SyncProgress {
        let elapsed = started.elapsed().as_secs_f64().max(0.05);
        let speed = (done_bytes as f64 / elapsed) as u64;
        let percent = if total_bytes > 0 {
            ((done_bytes as f64 / total_bytes as f64) * 90.0
                + (done_ops as f64 / total_ops.max(1) as f64) * 10.0)
                .min(100.0) as u8
        } else if total_ops == 0 {
            100
        } else {
            ((done_ops * 100) / total_ops).min(100) as u8
        };
        SyncProgress {
            phase: phase.to_string(),
            current_pair: opts.pair.name.clone(),
            current_file: file.to_string(),
            completed_ops: done_ops,
            total_ops,
            percent,
            bytes_transferred: done_bytes,
            total_bytes,
            speed_bytes_per_sec: speed,
            added_count: add_c,
            updated_count: upd_c,
            deleted_count: del_c,
        }
    };

    let make_activity = |action: &str,
                         rel: &str,
                         local_path: Option<PathBuf>,
                         size: Option<u64>,
                         message: Option<String>| {
        SyncActivityItem {
            id: format!("{:x}", rand::random::<u64>()),
            timestamp: Utc::now().to_rfc3339(),
            pair_name: opts.pair.name.clone(),
            action: action.to_string(),
            relative_path: rel.to_string(),
            local_full_path: local_path.map(|p| p.to_string_lossy().to_string()),
            size_bytes: size,
            message,
        }
    };

    // Execute 1: Create missing folders
    for rel_dir in &dirs_to_create {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let dst = canon_target.join(rel_dir);
        fs::create_dir_all(&dst).map_err(|e| format!("创建目录 {rel_dir} 失败: {e}"))?;
        folders_created += 1;
        completed_ops += 1;
        opts.logger.info(format!("[目录新增] {}", rel_dir));
        on_activity(make_activity(
            "folder_created",
            rel_dir,
            Some(canon_local.join(rel_dir)),
            None,
            None,
        ));
        on_progress(make_progress(
            "uploading",
            rel_dir,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
    }

    // Execute 2: Upload new & updated files
    let mut write_queue: Vec<(&str, &str)> = Vec::new();
    for rel in &files_to_add {
        write_queue.push((rel.as_str(), "added"));
    }
    for rel in &files_to_update {
        write_queue.push((rel.as_str(), "updated"));
    }

    let mut last_emit = Instant::now();
    for (rel, action) in write_queue {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let src = canon_local.join(rel);
        let dst = canon_target.join(rel);
        if !src.exists() {
            completed_ops += 1;
            continue;
        }
        on_progress(make_progress(
            "uploading",
            rel,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));

        let copied = copy_file_streaming_atomic(&src, &dst, opts.cancel_flag, |chunk| {
            bytes_transferred += chunk;
            if last_emit.elapsed().as_millis() >= 120 {
                last_emit = Instant::now();
                on_progress(make_progress(
                    "uploading",
                    rel,
                    completed_ops,
                    bytes_transferred,
                    added,
                    updated,
                    deleted,
                ));
            }
        })?;

        if let (Some(lm), Some(rm)) = (read_meta(&src), read_meta(&dst)) {
            next_baseline.files.insert(
                rel.to_string(),
                BaselineEntry {
                    local_size: lm.size,
                    local_mtime_ms: lm.mtime_ms,
                    remote_size: rm.size,
                    remote_mtime_ms: rm.mtime_ms,
                    remote_md5: None,
                },
            );
        }

        if action == "added" {
            added += 1;
            opts.logger.info(format!("[新增同步] {} ({} B)", rel, copied));
        } else {
            updated += 1;
            opts.logger.info(format!("[更新同步] {} ({} B)", rel, copied));
        }
        completed_ops += 1;
        on_activity(make_activity(action, rel, Some(src), Some(copied), None));
        on_progress(make_progress(
            "uploading",
            rel,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
    }

    // Execute 3: Pull newer/new remote files (Bidirectional mode)
    for rel in &files_to_pull {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let src = canon_target.join(rel);
        let dst = canon_local.join(rel);
        if !src.exists() {
            completed_ops += 1;
            continue;
        }
        on_progress(make_progress(
            "uploading",
            rel,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
        let copied = copy_file_streaming_atomic(&src, &dst, opts.cancel_flag, |chunk| {
            bytes_transferred += chunk;
        })?;
        if let (Some(lm), Some(rm)) = (read_meta(&dst), read_meta(&src)) {
            next_baseline.files.insert(
                rel.clone(),
                BaselineEntry {
                    local_size: lm.size,
                    local_mtime_ms: lm.mtime_ms,
                    remote_size: rm.size,
                    remote_mtime_ms: rm.mtime_ms,
                    remote_md5: None,
                },
            );
        }
        pulled += 1;
        completed_ops += 1;
        opts.logger
            .info(format!("[双向拉回本机] {} ({} B)", rel, copied));
        on_activity(make_activity("pulled", rel, Some(dst), Some(copied), None));
    }

    // Execute 4: Resolve true two-sided conflicts without losing either version
    for rel in &files_to_conflict {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let local_path = canon_local.join(rel);
        let remote_path = canon_target.join(rel);
        let (Some(lm), Some(rm)) = (read_meta(&local_path), read_meta(&remote_path)) else {
            completed_ops += 1;
            continue;
        };
        let conflict_rel = make_conflict_copy_path(rel);
        let conflict_local = canon_local.join(&conflict_rel);
        let conflict_remote = canon_target.join(&conflict_rel);

        if lm.mtime_ms >= rm.mtime_ms {
            // Preserve older remote as conflict copy, upload newer local as main
            let _ = copy_file_streaming_atomic(&remote_path, &conflict_local, opts.cancel_flag, |_| {})?;
            let _ = copy_file_streaming_atomic(&remote_path, &conflict_remote, opts.cancel_flag, |_| {})?;
            let sz = copy_file_streaming_atomic(&local_path, &remote_path, opts.cancel_flag, |c| {
                bytes_transferred += c;
            })?;
            updated += 1;
            opts.logger.warn(format!(
                "[冲突保护] 两端均修改了 {}，已保留云端旧版为 {}",
                rel, conflict_rel
            ));
            on_activity(make_activity(
                "conflict",
                rel,
                Some(conflict_local.clone()),
                Some(sz),
                Some(format!("已保留冲突副本：{conflict_rel}")),
            ));
        } else {
            // Preserve older local as conflict copy, pull newer remote as main (if bidi) or keep remote intact
            let _ = copy_file_streaming_atomic(&local_path, &conflict_local, opts.cancel_flag, |_| {})?;
            let _ = copy_file_streaming_atomic(&local_path, &conflict_remote, opts.cancel_flag, |_| {})?;
            if is_bidi {
                let sz = copy_file_streaming_atomic(&remote_path, &local_path, opts.cancel_flag, |c| {
                    bytes_transferred += c;
                })?;
                pulled += 1;
                on_activity(make_activity(
                    "conflict",
                    rel,
                    Some(conflict_local.clone()),
                    Some(sz),
                    Some(format!("已保留本机冲突副本：{conflict_rel}")),
                ));
            } else {
                on_activity(make_activity(
                    "conflict",
                    rel,
                    Some(conflict_local.clone()),
                    None,
                    Some(format!("云端较新，已将本机版本另存为：{conflict_rel}")),
                ));
            }
            opts.logger.warn(format!(
                "[冲突保护] 两端均修改了 {}，已将本机版本另存为 {}",
                rel, conflict_rel
            ));
        }

        if let (Some(clm), Some(crm)) = (read_meta(&conflict_local), read_meta(&conflict_remote)) {
            next_baseline.files.insert(
                conflict_rel,
                BaselineEntry {
                    local_size: clm.size,
                    local_mtime_ms: clm.mtime_ms,
                    remote_size: crm.size,
                    remote_mtime_ms: crm.mtime_ms,
                    remote_md5: None,
                },
            );
        }
        if let (Some(nlm), Some(nrm)) = (read_meta(&local_path), read_meta(&remote_path)) {
            if meta_matches(nlm.size, nlm.mtime_ms, nrm.size, nrm.mtime_ms) {
                next_baseline.files.insert(
                    rel.clone(),
                    BaselineEntry {
                        local_size: nlm.size,
                        local_mtime_ms: nlm.mtime_ms,
                        remote_size: nrm.size,
                        remote_mtime_ms: nrm.mtime_ms,
                        remote_md5: None,
                    },
                );
            }
        }
        completed_ops += 1;
    }

    // Execute 5: Bidirectional propagation of remote deletions to local unchanged files
    for rel in &local_files_to_delete {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let local_path = canon_local.join(rel);
        delete_path_with_policy(&local_path, opts.delete_policy, false)?;
        deleted += 1;
        completed_ops += 1;
        opts.logger.info(format!("[双向同步删除本机] {}", rel));
        on_activity(make_activity("deleted", rel, None, None, None));
    }

    // Execute 6: Delete remote files genuinely deleted locally (skipped when guard pending)
    for rel in &files_to_delete {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let dst = canon_target.join(rel);
        delete_path_with_policy(&dst, opts.delete_policy, false)?;
        deleted += 1;
        completed_ops += 1;
        opts.logger.info(format!("[同步删除] {}", rel));
        on_activity(make_activity("deleted", rel, None, None, None));
        on_progress(make_progress(
            "deleting",
            rel,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
    }

    // Execute 7: Delete remote folders removed locally (deepest first, only safe empty tracked dirs)
    for rel_dir in &dirs_to_delete {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let dst = canon_target.join(rel_dir);
        if dst.read_dir().map_err(|e| e.to_string())?.next().is_some() {
            continue;
        }
        delete_path_with_policy(&dst, opts.delete_policy, true)?;
        folders_deleted += 1;
        completed_ops += 1;
        opts.logger.info(format!("[同步删除目录] {}", rel_dir));
        on_activity(make_activity("folder_deleted", rel_dir, None, None, None));
        on_progress(make_progress(
            "deleting",
            rel_dir,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
    }

    // Update tracked dirs in baseline
    for d in &local_tree.dirs {
        next_baseline.dirs.insert(d.clone());
    }
    if pending_delete_warning.is_some() {
        // Keep tracked dirs while deletes are pending
        for d in &prev_baseline.dirs {
            if remote_tree.dirs.contains(d) {
                next_baseline.dirs.insert(d.clone());
            }
        }
    }

    // Execute 8: Optional AI Pullback
    let mut pullback_count = 0usize;
    if opts.ai_pullback_enabled && !opts.ai_pullback_subfolder.is_empty() {
        let remote_pb = canon_target.join(opts.ai_pullback_subfolder);
        let local_pb = canon_local.join(opts.ai_pullback_subfolder);
        if remote_pb.exists() && remote_pb.is_dir() {
            let pb_ignore = IgnoreMatcher::new(&[], vec![], 0);
            let remote_pb_tree = scan_local_tree(&remote_pb, &pb_ignore);
            let local_pb_tree = scan_local_tree(&local_pb, &pb_ignore);
            for (rel, rmeta) in &remote_pb_tree.files {
                let needs_pull = match local_pb_tree.files.get(rel) {
                    None => true,
                    Some(lmeta) => {
                        lmeta.size != rmeta.size || (rmeta.mtime_ms - lmeta.mtime_ms) > 2000
                    }
                };
                if needs_pull {
                    let src = remote_pb.join(rel);
                    let dst = local_pb.join(rel);
                    let pulled_bytes =
                        copy_file_streaming_atomic(&src, &dst, opts.cancel_flag, |_| {})?;
                    pullback_count += 1;
                    let display = format!("{}/{}", opts.ai_pullback_subfolder, rel);
                    opts.logger
                        .info(format!("[AI 润色回传] {} ({} B)", display, pulled_bytes));
                    on_activity(make_activity(
                        "pullback",
                        &display,
                        Some(dst),
                        Some(pulled_bytes),
                        None,
                    ));
                }
            }
        }
    }

    let _ = opts.baseline_store.save_pair(&opts.pair.id, next_baseline);

    on_progress(make_progress(
        "finalizing",
        "",
        total_ops,
        bytes_transferred,
        added,
        updated,
        deleted,
    ));

    Ok(PairSyncResult {
        added,
        updated,
        deleted,
        pulled,
        archived: 0,
        protected: protected_count,
        folders_created,
        folders_deleted,
        pullback_count,
        tracked_files: local_tree.files.len(),
        tracked_folders: local_tree.dirs.len(),
        bytes_transferred,
        pending_delete: pending_delete_warning,
    })
}
