//! WPS desktop owns the source. This adapter only writes in the selected Drive
//! directory and in the application's private state directory.
use crate::{
    ignore::IgnoreMatcher,
    local_adapter::{LocalSyncOptions, PairSyncResult},
    types::*,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use walkdir::WalkDir;
type Res<T> = Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn component(n: &str) -> Res<()> {
    if n.is_empty()
        || n.trim() != n
        || n.ends_with('.')
        || n.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || n.chars().any(char::is_control)
    {
        return Err(format!("无效的文件或目录名：{n}"));
    }
    Ok(())
}
fn dir(p: &Path) -> Res<PathBuf> {
    if !p.is_absolute() || !p.is_dir() || p.is_symlink() {
        return Err(format!("请选择可访问的真实目录：{}", p.display()));
    }
    p.canonicalize().map_err(err)
}
pub fn create_source(parent: &str, name: &str) -> Res<String> {
    component(name)?;
    let path = dir(Path::new(parent))?.join(name);
    fs::create_dir(&path).map_err(|e| format!("无法新建空目录，如已存在请直接选择：{e}"))?;
    Ok(Path::new(parent).join(name).display().to_string())
}
fn key(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_lowercase())
}
fn overlap(a: &Path, b: &Path) -> bool {
    key(a).starts_with(key(b)) || key(b).starts_with(key(a))
}
fn child(root: &Path, rel: &str) -> Res<PathBuf> {
    let mut p = root.to_owned();
    for n in rel.split('/') {
        component(n)?;
        p.push(n);
        match fs::symlink_metadata(&p) {
            Ok(m) => {
                if m.is_symlink() || !p.canonicalize().map_err(err)?.starts_with(root) {
                    return Err(format!("路径重定向，已停止：{rel}"));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(err(e)),
        }
    }
    Ok(p)
}
pub fn validate(c: &AppConfig) -> Res<()> {
    if !c
        .pairs
        .iter()
        .any(|p| p.enabled && p.sync_mode == PairSyncMode::WpsBridge)
    {
        return Ok(());
    }
    if c.gdrive_mode != GDriveMode::LocalFolder {
        return Err("合并镜像需要 Google Drive 桌面端目录".into());
    }
    let root = dir(Path::new(&c.gdrive_local_root))?;
    let mut ids = BTreeSet::new();
    let mut used: Vec<PathBuf> = vec![];
    for p in &c.pairs {
        if p.id.trim().is_empty() || !ids.insert(&p.id) {
            return Err("任务 ID 为空或重复".into());
        }
        if !p.enabled || (p.local_wps_dir.is_empty() && p.sync_mode != PairSyncMode::WpsBridge) {
            continue;
        }
        let src = dir(Path::new(&p.local_wps_dir))?;
        if p.sync_mode == PairSyncMode::WpsBridge
            && src.iter().any(|s| {
                matches!(
                    s.to_string_lossy().to_lowercase().as_str(),
                    "cloudfiles" | "wps cloud files" | "userdata" | "cache" | "caches"
                )
            })
        {
            return Err("请选择合并同步的完整目录，不能使用 WPS 缓存".into());
        }
        let dst = child(&root, &p.gdrive_subfolder)?;
        if overlap(&src, &root) || used.iter().any(|q| overlap(q, &src) || overlap(q, &dst)) {
            return Err("来源和 Drive 根目录必须分开，各任务的路径不能重叠".into());
        }
        used.extend([src, dst]);
    }
    Ok(())
}

#[derive(Default, Serialize)]
pub struct Preview {
    files: usize,
    bytes: u64,
    skipped: usize,
    target: String,
    #[serde(skip)]
    entries: BTreeSet<String>,
    #[serde(skip)]
    dirs: BTreeSet<String>,
}
fn check(cancel: &AtomicBool) -> Res<()> {
    if cancel.load(Ordering::Relaxed) {
        Err("同步已取消".into())
    } else {
        Ok(())
    }
}
fn scan(src: &Path, ignore: &IgnoreMatcher, cancel: &AtomicBool) -> Res<Preview> {
    let mut out = Preview::default();
    let mut seen = BTreeSet::new();
    for entry in WalkDir::new(src).min_depth(1) {
        check(cancel)?;
        let e = entry.map_err(|e| format!("扫描不完整，停止同步：{e}"))?;
        let mut parts = vec![];
        for part in e.path().strip_prefix(src).map_err(err)?.iter() {
            let n = part.to_str().ok_or("无法识别文件名")?;
            component(n)?;
            parts.push(n);
        }
        let rel = parts.join("/");
        let m = e.metadata().map_err(err)?;
        if m.is_symlink() || (!m.is_file() && !m.is_dir()) {
            return Err(format!("跳过不安全的同步轮次，检测到链接或特殊文件：{rel}"));
        }
        if parts
            .iter()
            .any(|s| s.starts_with('.') || s.starts_with("~$"))
            || ignore.is_ignored_path(&rel)
            || (m.is_file() && (!ignore.is_allowed_file(&rel) || ignore.exceeds_max_size(m.len())))
        {
            out.skipped += usize::from(m.is_file());
            continue;
        }
        if !seen.insert(rel.to_lowercase()) {
            return Err(format!("文件名大小写冲突：{rel}"));
        }
        if m.is_dir() {
            out.dirs.insert(rel);
        } else {
            out.files += 1;
            out.bytes += m.len();
            out.entries.insert(rel);
        }
    }
    Ok(out)
}
pub fn preview(c: &AppConfig, id: &str) -> Res<Preview> {
    validate(c)?;
    let pair = c
        .pairs
        .iter()
        .find(|p| p.id == id && p.enabled && p.sync_mode == PairSyncMode::WpsBridge)
        .ok_or("没有找到合并任务")?;
    let exclude = if c.ai_pullback_enabled {
        vec![c.ai_pullback_subfolder.clone()]
    } else {
        vec![]
    };
    let matcher = IgnoreMatcher::with_whitelist(
        &c.ignore_patterns,
        exclude,
        c.max_file_size_mb,
        c.office_whitelist_enabled
            .then_some(c.allowed_extensions.as_slice()),
    );
    let mut view = scan(
        &dir(Path::new(&pair.local_wps_dir))?,
        &matcher,
        &AtomicBool::new(false),
    )?;
    let target = child(
        &dir(Path::new(&c.gdrive_local_root))?,
        &pair.gdrive_subfolder,
    )?;
    if target.try_exists().map_err(err)? && target.read_dir().map_err(err)?.next().is_some() {
        return Err("首次配置请选择全新的空目标子目录，避免接管现有文件。".into());
    }
    view.target = Path::new(&c.gdrive_local_root)
        .join(&pair.gdrive_subfolder)
        .display()
        .to_string();
    if view.files == 0 {
        return Err(format!(
            "没有可同步的文件（已过滤 {} 个）。请检查合并下载和设置中的过滤规则。",
            view.skipped
        ));
    }
    Ok(view)
}

// Metadata is only a shortcut for idle scans. Verify the actual bytes
// before every replacement and every recycle, even on a cache hit.
#[derive(Serialize, Deserialize, PartialEq)]
struct Stamp(u64, std::time::SystemTime);
fn stamp(path: &Path) -> Option<Stamp> {
    let m = path.symlink_metadata().ok()?;
    if !m.is_file() {
        return None;
    }
    Some(Stamp(m.len(), m.modified().ok()?))
}
#[derive(Default, Serialize, Deserialize)]
struct Record {
    hash: String,
    #[serde(default)]
    stamps: Option<(Stamp, Stamp)>,
    #[serde(default)]
    verified_at: i64,
    since: Option<i64>,
    scans: u32,
    review: bool,
}
#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    owner: String,
    files: BTreeMap<String, Record>,
    dirs: BTreeSet<String>,
}
fn save(path: &Path, state: &Ledger) -> Res<()> {
    let tmp = path.with_extension("tmp");
    let mut f = File::create(&tmp).map_err(err)?;
    serde_json::to_writer(&mut f, state).map_err(err)?;
    f.sync_all().map_err(err)?;
    drop(f);
    fs::rename(tmp, path).map_err(err)
}
const OWNER: &str = ".wps-bridge-owner";
fn verify(dst: &Path, owner: &str) -> Res<()> {
    if dir(dst)? != dst
        || fs::read_to_string(child(dst, OWNER)?).map_err(err)? != owner
        || owner.is_empty()
    {
        return Err("目标目录属于其他任务或设备，请勿在两台设备同时镜像".into());
    }
    Ok(())
}
fn digest(path: &Path, cancel: &AtomicBool, mut writer: Option<&mut File>) -> Res<String> {
    let mut f = File::open(path).map_err(err)?;
    let before = f.metadata().map_err(err)?;
    if !before.is_file() || path.is_symlink() {
        return Err(format!("文件类型异常：{}", path.display()));
    }
    let mut buf = vec![0; 256 * 1024];
    let mut h = Sha256::new();
    loop {
        check(cancel)?;
        let n = f.read(&mut buf).map_err(err)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        if let Some(w) = writer.as_mut() {
            w.write_all(&buf[..n]).map_err(err)?
        }
    }
    let after = path.metadata().map_err(err)?;
    if before.len() != after.len()
        || before.modified().map_err(err)? != after.modified().map_err(err)?
    {
        return Err(format!("文件正在变化，稍后重试：{}", path.display()));
    }
    Ok(format!("{:x}", h.finalize()))
}
fn existing(p: &Path, cancel: &AtomicBool) -> Res<Option<String>> {
    if p.try_exists().map_err(err)? {
        digest(p, cancel, None).map(Some)
    } else {
        Ok(None)
    }
}
fn copy(
    src: &Path,
    dst: &Path,
    expected: &str,
    prior: Option<String>,
    cancel: &AtomicBool,
) -> Res<u64> {
    let tmp = dst.with_file_name(format!(".wpssync_tmp_{:032x}", rand::random::<u128>()));
    let mut f = File::create_new(&tmp).map_err(err)?;
    let result = (|| {
        if digest(src, cancel, Some(&mut f))? != expected || existing(dst, cancel)? != prior {
            return Err("复制时文件发生变化，取消替换".into());
        }
        let size = f.metadata().map_err(err)?.len();
        f.sync_all().map_err(err)?;
        drop(f);
        check(cancel)?;
        fs::rename(&tmp, dst).map_err(err)?;
        Ok(size)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub(crate) fn run(
    o: LocalSyncOptions<'_>,
    mut progress: impl FnMut(SyncProgress),
    mut activity: impl FnMut(SyncActivityItem),
    now: i64,
    mut recycle: impl FnMut(&Path) -> Res<()>,
) -> Res<PairSyncResult> {
    let pair = o.pair;
    let src = dir(Path::new(&pair.local_wps_dir))?;
    let root = dir(o.gdrive_local_root)?;
    let dst = child(&root, &pair.gdrive_subfolder)?;
    let private = dir(o.baseline_store.directory())?;
    if overlap(&src, &root) || overlap(&private, &src) || overlap(&private, &dst) {
        return Err("配置目录、来源及目标必须分开".into());
    }
    let id = format!("{:x}", Sha256::digest(format!("{src:?}|{dst:?}")));
    let path = private.join(format!("bridge-{id}.json"));
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))
        .map_err(err)?;
    lock.try_lock().map_err(|_| "另一个实例正在同步")?;
    let view = scan(&src, o.ignore, o.cancel_flag)?;
    let marker = dst.join(OWNER);
    let mut state: Ledger = if path.try_exists().map_err(err)? {
        serde_json::from_reader(File::open(&path).map_err(err)?).map_err(err)?
    } else {
        if view.files == 0 {
            return Err("首次同步请先等待 WPS 文件下载完成".into());
        }
        if marker.try_exists().map_err(err)? {
            return Err("目标已由其他设备或任务管理，请选择新的专用目录".into());
        }
        fs::create_dir_all(&dst).map_err(err)?;
        let s = Ledger {
            owner: format!("{:032x}", rand::random::<u128>()),
            ..Default::default()
        };
        File::create_new(&marker)
            .and_then(|mut f| f.write_all(s.owner.as_bytes()))
            .map_err(err)?;
        save(&path, &s)?;
        s
    };
    verify(&dst, &state.owner)?;
    let mut result = PairSyncResult {
        tracked_files: view.files,
        tracked_folders: view.dirs.len(),
        ..Default::default()
    };
    let mut baseline = o.baseline_store.get_pair(&pair.id);
    let mut emit = |rel: &str, action: &str, msg: &str| {
        activity(SyncActivityItem {
            id: format!("{:x}", rand::random::<u128>()),
            timestamp: chrono::Utc::now().to_rfc3339(),
            pair_name: pair.name.clone(),
            action: action.into(),
            relative_path: rel.into(),
            local_full_path: Some(src.join(rel).display().to_string()),
            size_bytes: None,
            message: Some(msg.into()),
        });
    };
    for rel in &view.dirs {
        check(o.cancel_flag)?;
        let d = child(&dst, rel)?;
        if !d.try_exists().map_err(err)? {
            fs::create_dir(d).map_err(err)?;
            state.dirs.insert(rel.clone());
            result.folders_created += 1;
        }
    }
    let transfers = (|| -> Res<()> {
        for (i, rel) in view.entries.iter().enumerate() {
            check(o.cancel_flag)?;
            if i % 16 == 0 || i + 1 == view.files {
                progress(SyncProgress {
                    phase: "uploading".into(),
                    current_pair: pair.name.clone(),
                    current_file: rel.clone(),
                    completed_ops: i,
                    total_ops: view.files,
                    percent: (i * 100 / view.files) as u8,
                    bytes_transferred: result.bytes_transferred,
                    total_bytes: view.bytes,
                    ..Default::default()
                });
            }
            baseline.kept_remote_paths.remove(rel);
            let source = child(&src, rel)?;
            let target = child(&dst, rel)?;
            let stamps = stamp(&source).zip(stamp(&target));
            if stamps.is_some()
                && state.files.get(rel).is_some_and(|r| {
                    r.stamps == stamps
                        && r.since.is_none()
                        && (0..21600).contains(&now.saturating_sub(r.verified_at))
                })
            {
                continue;
            }
            let hash = digest(&source, o.cancel_flag, None)?;
            let actual = existing(&target, o.cancel_flag)?;
            let prior = state.files.get_mut(rel);
            if let Some(r) = prior {
                r.since = None;
                r.scans = 0;
                r.review = false;
            }
            if actual.as_ref() != Some(&hash) {
                if actual.is_some() && state.files.get(rel).map(|r| &r.hash) != actual.as_ref() {
                    result.protected += 1;
                    emit(rel, "protected", "目标已有其他内容，保留两端原件");
                    continue;
                }
                verify(&dst, &state.owner)?;
                let update = actual.is_some();
                result.bytes_transferred += copy(&source, &target, &hash, actual, o.cancel_flag)?;
                if update {
                    result.updated += 1;
                    emit(rel, "updated", "已更新本地 Drive 副本")
                } else {
                    result.added += 1;
                    emit(rel, "added", "已复制到 Drive 目录")
                }
            } else if !state.files.contains_key(rel) {
                // Matching pre-existing files are not evidence that we own them.
                result.protected += 1;
                emit(rel, "protected", "已有同名文件，未接管");
                continue;
            }
            state.files.insert(
                rel.clone(),
                Record {
                    hash,
                    verified_at: now,
                    stamps: stamp(&source).zip(stamp(&target)),
                    ..Default::default()
                },
            );
        }
        Ok(())
    })();
    // Keep earlier successful copies tracked when a later file is locked or cancelled.
    if let Err(e) = transfers {
        save(&path, &state)?;
        return Err(e);
    }
    o.baseline_store.save_pair(&pair.id, baseline.clone())?;
    let mut due = vec![];
    let mut missing = vec![];
    for (rel, r) in &mut state.files {
        check(o.cancel_flag)?;
        if view.entries.contains(rel) {
            continue;
        }
        if child(&src, rel)?.try_exists().map_err(err)?
            || !o.ignore.is_allowed_file(rel)
            || baseline.kept_remote_paths.contains(rel)
        {
            r.since = None;
            r.scans = 0;
            continue;
        }
        missing.push(rel.clone());
        let since = *r.since.get_or_insert(now);
        r.scans = r.scans.saturating_add(1);
        if r.scans >= 3 && now.saturating_sub(since) >= 86400 {
            due.push(rel.clone())
        } else {
            result.protected += 1;
            if r.scans == 1 {
                emit(rel, "protected", "源文件缺失，等待满 24 小时且至少三次扫描")
            }
        }
    }
    let count = state.files.len();
    if view.files == 0
        || missing.len() >= o.bulk_delete_threshold
        || missing.len() * 100 >= count * usize::from(o.bulk_delete_ratio_percent)
    {
        for rel in missing {
            state.files.get_mut(&rel).unwrap().review = true;
        }
    }
    save(&path, &state)?;
    if !due.is_empty() {
        // A second complete inventory prevents an offline mount or a partial scan
        // being interpreted as a list of deletions.
        if dir(&src)? != src || scan(&src, o.ignore, o.cancel_flag)?.entries != view.entries {
            return Err("复核时来源变化，暂停删除".into());
        }
        let review = due.iter().any(|rel| state.files[rel].review);
        if review && o.approved_paths != Some(due.as_slice()) {
            result.pending_delete = Some(PendingDeleteWarning {
                pair_id: pair.id.clone(),
                pair_name: pair.name.clone(),
                delete_count: due.len(),
                total_remote_files: count,
                sample_paths: due.iter().take(10).cloned().collect(),
                all_paths: due,
                created_at: chrono::Utc::now().to_rfc3339(),
            });
            return Ok(result);
        }
        for rel in due {
            check(o.cancel_flag)?;
            let target = child(&dst, &rel)?;
            if let Some(hash) = existing(&target, o.cancel_flag)? {
                if hash != state.files[&rel].hash {
                    result.protected += 1;
                    emit(&rel, "protected", "Drive 副本有改动，已取消删除");
                    continue;
                }
                verify(&dst, &state.owner)?;
                if dir(&src)? != src || child(&src, &rel)?.try_exists().map_err(err)? {
                    return Err("源目录发生变化，停止删除".into());
                }
                check(o.cancel_flag)?;
                recycle(&target)?;
                emit(&rel, "deleted", "已移入回收站");
                result.deleted += 1;
            }
            state.files.remove(&rel);
        }
    }
    // Only prune empty directories we created. Never recurse into Drive-only content.
    if view.files > 0 && !state.files.values().any(|r| r.since.is_some()) {
        for rel in state.dirs.clone().iter().rev() {
            check(o.cancel_flag)?;
            if child(&src, rel)?.try_exists().map_err(err)? {
                continue;
            }
            let d = child(&dst, rel)?;
            if d.is_dir() && d.read_dir().map_err(err)?.next().is_none() {
                verify(&dst, &state.owner)?;
                fs::remove_dir(d).map_err(err)?;
                state.dirs.remove(rel);
                result.folders_deleted += 1;
            }
        }
    }
    save(&path, &state)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{logger::AppLogger, state::BaselineStore};
    use tempfile::TempDir;
    struct Setup {
        base: TempDir,
        c: AppConfig,
        src: PathBuf,
        dst: PathBuf,
    }
    impl Setup {
        fn new() -> Self {
            let base = tempfile::tempdir().unwrap();
            let src = base.path().join("Sync Test");
            let drive = base.path().join("Drive");
            fs::create_dir(&src).unwrap();
            fs::create_dir(&drive).unwrap();
            let mut c = AppConfig::default();
            c.gdrive_local_root = drive.display().to_string();
            c.pairs[0].local_wps_dir = src.display().to_string();
            c.pairs[0].sync_mode = PairSyncMode::WpsBridge;
            c.bulk_delete_ratio_percent = 80;
            let dst = drive.join("WPS Docs");
            fs::write(src.join("手机.docx"), "test").unwrap();
            Self { base, c, src, dst }
        }
        fn tick(&self, time: i64, approval: Option<&[String]>, fail: bool) -> Res<PairSyncResult> {
            validate(&self.c)?;
            let c = &self.c;
            let options = LocalSyncOptions {
                pair: &c.pairs[0],
                gdrive_local_root: Path::new(&c.gdrive_local_root),
                ignore: &IgnoreMatcher::with_whitelist(
                    &c.ignore_patterns,
                    vec![],
                    0,
                    Some(&c.allowed_extensions),
                ),
                baseline_store: &BaselineStore::new(self.base.path().join("cfg")),
                delete_policy: &DeletePolicy::Permanent,
                bulk_delete_guard_enabled: false,
                bulk_delete_threshold: 5,
                bulk_delete_ratio_percent: c.bulk_delete_ratio_percent,
                force_allow_bulk_delete: false,
                approved_paths: approval,
                ai_pullback_enabled: true,
                ai_pullback_subfolder: "AI",
                cancel_flag: &AtomicBool::new(false),
                logger: &AppLogger::new(self.base.path(), "test.log"),
            };
            run(
                options,
                |_| {},
                |_| {},
                time,
                |p| {
                    if fail {
                        Err("trash unavailable".into())
                    } else {
                        fs::rename(p, self.base.path().join("recycled")).map_err(err)
                    }
                },
            )
        }
        fn sync(&self, time: i64) -> PairSyncResult {
            self.tick(time, None, false).unwrap()
        }
    }
    #[test]
    fn preview_and_guard_paths() {
        let mut s = Setup::new();
        fs::write(s.src.join("~$lock.docx"), "X").unwrap();
        fs::write(s.src.join("cache.db"), "X").unwrap();
        let v = preview(&s.c, "default").unwrap();
        assert_eq!((v.files, v.bytes, v.skipped), (1, 4, 2));
        assert!(!s.dst.exists());
        fs::create_dir(&s.dst).unwrap();
        fs::write(s.dst.join("existing.txt"), "private").unwrap();
        assert!(preview(&s.c, "default").is_err());
        assert!(create_source(s.base.path().to_str().unwrap(), "../bad").is_err());
        assert!(create_source(s.base.path().to_str().unwrap(), "Sync Test").is_err());
        s.c.pairs[0].gdrive_subfolder = "../outside".into();
        assert!(validate(&s.c).is_err());
        s.c.pairs[0].gdrive_subfolder = "good".into();
        s.c.gdrive_local_root = s.src.display().to_string();
        assert!(validate(&s.c).is_err());
    }
    #[test]
    fn no_writeback_or_takeover() {
        let s = Setup::new();
        fs::create_dir_all(s.dst.join("AI")).unwrap();
        fs::write(s.dst.join("AI/a.docx"), "AI").unwrap();
        assert_eq!(s.sync(0).added, 1);
        assert_eq!(s.sync(1).bytes_transferred, 0);
        assert!(!s.src.join("AI").exists());
        fs::write(s.src.join("手机.docx"), "v002").unwrap();
        assert_eq!(s.sync(21602).updated, 1);
        fs::write(s.dst.join("手机.docx"), "private").unwrap();
        assert_eq!(s.sync(21603).protected, 1);
        assert_eq!(fs::read(s.dst.join("手机.docx")).unwrap(), b"private");
        fs::write(s.dst.join(OWNER), "other").unwrap();
        assert!(s.tick(4, None, false).is_err());
    }
    #[test]
    fn offline_restore_and_recycle_failure() {
        let s = Setup::new();
        let src = s.src.join("新.xlsx");
        let dst = s.dst.join("新.xlsx");
        fs::write(&src, "123").unwrap();
        s.sync(0);
        fs::remove_file(&src).unwrap();
        s.sync(1);
        fs::rename(&s.src, s.base.path().join("offline")).unwrap();
        assert!(s.tick(90000, None, false).is_err());
        fs::rename(s.base.path().join("offline"), &s.src).unwrap();
        fs::write(&src, "456").unwrap();
        assert_eq!(s.sync(90001).updated, 1);
        fs::remove_file(&src).unwrap();
        s.sync(90002);
        s.sync(90003);
        s.sync(90004);
        assert!(dst.exists());
        assert!(s.tick(180000, None, true).is_err());
        assert!(dst.exists());
        assert_eq!(s.sync(180001).deleted, 1);
        assert_eq!(fs::read(s.base.path().join("recycled")).unwrap(), b"456");
    }
    #[test]
    fn empty_source_needs_exact_confirmation() {
        let s = Setup::new();
        s.sync(0);
        fs::remove_file(s.src.join("手机.docx")).unwrap();
        s.sync(1);
        assert!(s.sync(90000).pending_delete.is_none());
        let pd = s.sync(90001).pending_delete.unwrap();
        assert!(s
            .tick(90002, Some(&["stale".into()]), false)
            .unwrap()
            .pending_delete
            .is_some());
        assert_eq!(
            s.tick(90003, Some(&pd.all_paths), false).unwrap().deleted,
            1
        );
    }
    #[test]
    fn kept_remote_survives_restarts_and_bulk_guard() {
        let s = Setup::new();
        let rel = "手机.docx";
        s.sync(1);
        fs::remove_file(s.src.join(rel)).unwrap();
        s.sync(2);
        s.sync(3);
        let pd = s.sync(90000).pending_delete.unwrap();
        BaselineStore::new(s.base.path().join("cfg"))
            .mark_kept_remote(&pd.pair_id, &pd.all_paths)
            .unwrap();
        assert!(s.sync(100000).pending_delete.is_none());
        assert!(s.dst.join(rel).is_file());
        fs::write(s.src.join(rel), "recreated").unwrap();
        assert_eq!(s.sync(100001).updated, 1);
        fs::remove_file(s.src.join(rel)).unwrap();
        s.sync(100002);
        s.sync(100003);
        assert!(s.sync(200000).pending_delete.is_some());
    }

    #[test]
    fn reject_overlapping_tasks_and_other_devices() {
        let mut s = Setup::new();
        s.sync(0);
        let mut other = s.c.pairs[0].clone();
        other.id = "other".into();
        other.gdrive_subfolder = "WPS Docs/other".into();
        let second = s.base.path().join("second");
        fs::create_dir(&second).unwrap();
        other.local_wps_dir = second.display().to_string();
        s.c.pairs.push(other);
        assert!(validate(&s.c).is_err());
        s.c.pairs.pop();
        fs::rename(s.base.path().join("cfg"), s.base.path().join("old-config")).unwrap();
        assert!(s.tick(1, None, false).is_err());
        assert_eq!(fs::read(s.dst.join("手机.docx")).unwrap(), b"test");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_cannot_escape() {
        let s = Setup::new();
        s.sync(0);
        let outside = s.base.path().join("outside");
        fs::write(&outside, "untouched").unwrap();
        std::os::unix::fs::symlink(&outside, s.dst.join("link.docx")).unwrap();
        fs::write(s.src.join("link.docx"), "attack").unwrap();
        assert!(s.tick(1, None, false).is_err());
        assert_eq!(fs::read(outside).unwrap(), b"untouched");
    }
}
