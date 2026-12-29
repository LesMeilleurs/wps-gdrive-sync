use crate::ignore::IgnoreMatcher;
use crate::logger::AppLogger;
use crate::types::{DeletePolicy, FolderPair, PendingDeleteWarning, SyncActivityItem, SyncProgress};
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

#[derive(Debug)]
pub struct PairSyncResult {
    pub added: usize,
    pub updated: usize,
    pub deleted: usize,
    pub folders_created: usize,
    pub folders_deleted: usize,
    pub pullback_count: usize,
    pub tracked_files: usize,
    pub tracked_folders: usize,
    pub bytes_transferred: u64,
}

#[derive(Debug)]
pub enum PairSyncOutcome {
    Completed(PairSyncResult),
    NeedsDeleteConfirm(PendingDeleteWarning),
}

pub struct LocalSyncOptions<'a> {
    pub pair: &'a FolderPair,
    pub gdrive_local_root: &'a Path,
    pub ignore: &'a IgnoreMatcher,
    pub delete_policy: &'a DeletePolicy,
    pub bulk_delete_guard_enabled: bool,
    pub bulk_delete_threshold: usize,
    pub bulk_delete_ratio_percent: u8,
    pub force_allow_bulk_delete: bool,
    pub ai_pullback_enabled: bool,
    pub ai_pullback_subfolder: &'a str,
    pub cancel_flag: &'a AtomicBool,
    pub logger: &'a AppLogger,
}

fn mtime_millis(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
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
        if ignore.is_ignored_path(&rel_posix) {
            if entry.file_type().is_dir() {
                it.skip_current_dir();
            }
            continue;
        }

        if entry.file_type().is_dir() {
            scan.dirs.insert(rel_posix);
        } else if entry.file_type().is_file() {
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

fn delete_path_with_policy(path: &Path, policy: &DeletePolicy, is_dir: bool) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    match policy {
        DeletePolicy::Trash => {
            if trash::delete(path).is_ok() {
                return Ok(());
            }
            // Fallback to permanent delete on virtual mounts that don't support OS Trash
            if is_dir {
                fs::remove_dir_all(path).map_err(|e| format!("删除目录失败: {e}"))
            } else {
                fs::remove_file(path).map_err(|e| format!("删除文件失败: {e}"))
            }
        }
        DeletePolicy::Permanent => {
            if is_dir {
                fs::remove_dir_all(path).map_err(|e| format!("删除目录失败: {e}"))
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

pub fn sync_local_folder_mirror<FP, FA>(
    opts: LocalSyncOptions<'_>,
    mut on_progress: FP,
    mut on_activity: FA,
) -> Result<PairSyncOutcome, String>
where
    FP: FnMut(SyncProgress),
    FA: FnMut(SyncActivityItem),
{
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

    let local_tree = scan_local_tree(&canon_local, opts.ignore);
    let remote_tree = scan_local_tree(&canon_target, opts.ignore);

    let mut dirs_to_create: Vec<String> = local_tree
        .dirs
        .iter()
        .filter(|d| !remote_tree.dirs.contains(*d))
        .cloned()
        .collect();
    dirs_to_create.sort_by_key(|d| d.matches('/').count());

    let mut files_to_add = Vec::new();
    let mut files_to_update = Vec::new();
    let mut total_bytes = 0u64;

    for (rel, lmeta) in &local_tree.files {
        match remote_tree.files.get(rel) {
            None => {
                files_to_add.push(rel.clone());
                total_bytes += lmeta.size;
            }
            Some(rmeta) => {
                if rmeta.size != lmeta.size || (lmeta.mtime_ms - rmeta.mtime_ms).abs() > 2000 {
                    files_to_update.push(rel.clone());
                    total_bytes += lmeta.size;
                }
            }
        }
    }

    let files_to_delete: Vec<String> = remote_tree
        .files
        .keys()
        .filter(|k| !local_tree.files.contains_key(*k))
        .cloned()
        .collect();

    let mut dirs_to_delete: Vec<String> = remote_tree
        .dirs
        .iter()
        .filter(|d| !local_tree.dirs.contains(*d))
        .cloned()
        .collect();
    dirs_to_delete.sort_by(|a, b| b.matches('/').count().cmp(&a.matches('/').count()));

    // Bulk Delete Guard: protect against accidental catastrophic wipes
    if opts.bulk_delete_guard_enabled && !opts.force_allow_bulk_delete && !files_to_delete.is_empty()
    {
        let total_remote = remote_tree.files.len().max(1);
        let ratio_pct = (files_to_delete.len() * 100) / total_remote;
        let exceeds_count = files_to_delete.len() >= opts.bulk_delete_threshold;
        let exceeds_ratio =
            files_to_delete.len() >= 3 && ratio_pct >= opts.bulk_delete_ratio_percent as usize;

        if exceeds_count || exceeds_ratio {
            let warning = PendingDeleteWarning {
                pair_id: opts.pair.id.clone(),
                pair_name: opts.pair.name.clone(),
                delete_count: files_to_delete.len(),
                total_remote_files: remote_tree.files.len(),
                sample_paths: files_to_delete.iter().take(8).cloned().collect(),
                created_at: Utc::now().to_rfc3339(),
            };
            opts.logger.warn(format!(
                "[防误删护栏] 任务「{}」检测到 {} 个远端文件待删除（占比 {}%），已暂停等待用户确认。",
                opts.pair.name,
                files_to_delete.len(),
                ratio_pct
            ));
            return Ok(PairSyncOutcome::NeedsDeleteConfirm(warning));
        }
    }

    let total_ops = dirs_to_create.len()
        + files_to_add.len()
        + files_to_update.len()
        + files_to_delete.len()
        + dirs_to_delete.len();

    let mut completed_ops = 0usize;
    let mut bytes_transferred = 0u64;
    let mut added = 0usize;
    let mut updated = 0usize;
    let mut deleted = 0usize;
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

    let make_activity = |action: &str, rel: &str, local_path: Option<PathBuf>, size: Option<u64>| {
        SyncActivityItem {
            id: format!("{:x}", rand::random::<u64>()),
            timestamp: Utc::now().to_rfc3339(),
            pair_name: opts.pair.name.clone(),
            action: action.to_string(),
            relative_path: rel.to_string(),
            local_full_path: local_path.map(|p| p.to_string_lossy().to_string()),
            size_bytes: size,
            message: None,
        }
    };

    // 1. Create missing folders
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

    // 2. Copy new & updated files with streaming byte progress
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

        if action == "added" {
            added += 1;
            opts.logger.info(format!("[新增同步] {} ({} B)", rel, copied));
        } else {
            updated += 1;
            opts.logger.info(format!("[更新同步] {} ({} B)", rel, copied));
        }
        completed_ops += 1;
        on_activity(make_activity(action, rel, Some(src), Some(copied)));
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

    // 3. Delete files removed locally
    for rel in &files_to_delete {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let dst = canon_target.join(rel);
        delete_path_with_policy(&dst, opts.delete_policy, false)?;
        deleted += 1;
        completed_ops += 1;
        opts.logger.info(format!("[同步删除] {}", rel));
        on_activity(make_activity("deleted", rel, None, None));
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

    // 4. Delete folders removed locally (deepest first)
    for rel_dir in &dirs_to_delete {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let dst = canon_target.join(rel_dir);
        delete_path_with_policy(&dst, opts.delete_policy, true)?;
        folders_deleted += 1;
        completed_ops += 1;
        opts.logger.info(format!("[同步删除目录] {}", rel_dir));
        on_activity(make_activity("folder_deleted", rel_dir, None, None));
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

    // 5. Optional AI Pullback: Google Drive/<subfolder>/<ai_pullback_subfolder> -> WPS/<ai_pullback_subfolder>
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
                    let pulled = copy_file_streaming_atomic(&src, &dst, opts.cancel_flag, |_| {})?;
                    pullback_count += 1;
                    let display = format!("{}/{}", opts.ai_pullback_subfolder, rel);
                    opts.logger
                        .info(format!("[AI 润色回传] {} ({} B)", display, pulled));
                    on_activity(make_activity("pullback", &display, Some(dst), Some(pulled)));
                }
            }
        }
    }

    on_progress(make_progress(
        "finalizing",
        "",
        total_ops,
        bytes_transferred,
        added,
        updated,
        deleted,
    ));

    Ok(PairSyncOutcome::Completed(PairSyncResult {
        added,
        updated,
        deleted,
        folders_created,
        folders_deleted,
        pullback_count,
        tracked_files: local_tree.files.len(),
        tracked_folders: local_tree.dirs.len(),
        bytes_transferred,
    }))
}
