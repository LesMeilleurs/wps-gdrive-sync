pub mod bridge;
pub mod config;
pub mod engine;
pub mod gdrive_api;
pub mod ignore;
pub mod local_adapter;
pub mod logger;
pub mod network;
pub mod paths;
pub mod state;
pub mod types;

#[cfg(test)]
mod tests {
    use crate::config::{ConfigStore, DEFAULT_CACHE_SUBFOLDER, DEFAULT_SUBFOLDER};
    use crate::engine::SyncEngine;
    use crate::ignore::IgnoreMatcher;
    use crate::logger::AppLogger;
    use crate::network::NetworkProbe;
    use crate::state::date_folder_from_mtime;
    use crate::types::{
        DeletePolicy, FolderPair, GDriveMode, NetworkStatus, PairSyncMode, SyncStatusCode,
    };
    use std::fs::{self, File};
    use std::sync::{Arc, RwLock};
    use std::time::{Duration, SystemTime};
    use tempfile::tempdir;

    struct StubProbe {
        status: RwLock<NetworkStatus>,
    }

    impl StubProbe {
        fn new(low_data_mode: bool) -> Arc<Self> {
            Arc::new(Self {
                status: RwLock::new(NetworkStatus {
                    online: true,
                    low_data_mode,
                    expensive: low_data_mode,
                    source: "test".to_string(),
                    checked_at: chrono::Utc::now().to_rfc3339(),
                }),
            })
        }
    }

    impl NetworkProbe for StubProbe {
        fn probe(&self) -> NetworkStatus {
            self.status.read().unwrap().clone()
        }
    }

    fn set_mtime(path: &std::path::Path, time: SystemTime) {
        let f = File::options().write(true).open(path).unwrap();
        f.set_modified(time).unwrap();
    }

    #[test]
    fn defaults_and_import_export() {
        let dir = tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        let cfg = store.get();
        assert!(cfg.sync_enabled);
        assert!(cfg.sync_in_low_data_mode);
        assert!(cfg.office_whitelist_enabled);
        assert!(cfg.allowed_extensions.contains(&"docx".to_string()));
        assert!(cfg.allowed_extensions.contains(&"ceb".to_string()));
        assert!(cfg.allowed_extensions.contains(&"vsdx".to_string()));
        assert!(!cfg.launch_at_login);
        assert_eq!(cfg.pairs.len(), 1);
        assert_eq!(cfg.pairs[0].gdrive_subfolder, DEFAULT_SUBFOLDER);
        assert_eq!(cfg.pairs[0].sync_mode, PairSyncMode::SafeMirror);

        let exported = store.export_json(false).unwrap();
        let imported = store.import_json(&exported).unwrap();
        assert_eq!(imported.pairs[0].gdrive_subfolder, "WPS Docs");
    }

    #[test]
    fn ignore_patterns_whitelist_and_size_limit() {
        let patterns = vec!["~$*".to_string(), "*.mp4".to_string(), "临时/".to_string()];
        let allowed = vec![
            "docx".to_string(),
            "ceb".to_string(),
            "vsdx".to_string(),
            "png".to_string(),
            "txt".to_string(),
        ];
        let matcher = IgnoreMatcher::with_whitelist(
            &patterns,
            vec!["_AI润色回传".to_string()],
            10,
            Some(&allowed),
        );
        assert!(!matcher.is_allowed_file("~$report.docx"));
        assert!(!matcher.is_allowed_file("sub/video.mp4"));
        assert!(!matcher.is_allowed_file("临时/a.txt"));
        assert!(!matcher.is_allowed_file("_AI润色回传/output.docx"));
        assert!(!matcher.is_allowed_file("cache/index.db"));
        assert!(!matcher.is_allowed_file("cache/raw_hash_blob"));
        assert!(!matcher.is_allowed_file(".hidden.docx"));
        assert!(matcher.is_allowed_file("项目/方案.DOCX"));
        assert!(matcher.is_allowed_file("公文/通知.ceb"));
        assert!(matcher.is_allowed_file("流程图/架构.vsdx"));
        assert!(matcher.is_allowed_file("截图/预览.png"));
        assert!(matcher.exceeds_max_size(11 * 1024 * 1024));
        assert!(!matcher.exceeds_max_size(5 * 1024 * 1024));
    }

    #[tokio::test]
    async fn true_mirror_sync_deletes_and_ai_pullback() {
        let base = tempdir().unwrap();
        let cfg_dir = base.path().join("cfg");
        let log_dir = base.path().join("logs");
        let wps_dir = base.path().join("wps");
        let gd_root = base.path().join("gdrive");

        fs::create_dir_all(wps_dir.join("项目A/子目录")).unwrap();
        fs::create_dir_all(wps_dir.join("空目录")).unwrap();
        fs::create_dir_all(&gd_root).unwrap();

        fs::write(wps_dir.join("notes.md"), "v1").unwrap();
        fs::write(wps_dir.join("项目A/子目录/报告.docx"), "doc v1").unwrap();
        fs::write(wps_dir.join("项目A/~$报告.docx"), "lock").unwrap();

        let store = Arc::new(ConfigStore::new(&cfg_dir));
        store
            .update_with(|c| {
                c.gdrive_mode = GDriveMode::LocalFolder;
                c.gdrive_local_root = gd_root.to_string_lossy().to_string();
                c.delete_policy = DeletePolicy::Permanent;
                c.bulk_delete_guard_enabled = false;
                c.ai_pullback_enabled = true;
                c.pairs = vec![FolderPair {
                    id: "p1".to_string(),
                    name: "默认".to_string(),
                    local_wps_dir: wps_dir.to_string_lossy().to_string(),
                    gdrive_subfolder: "WPS Docs".to_string(),
                    enabled: true,
                    sync_mode: PairSyncMode::SafeMirror,
                    flatten_date_archive: true,
                }];
            })
            .unwrap();

        let logger = Arc::new(AppLogger::new(&log_dir, "sync.log"));
        let probe = StubProbe::new(false);
        let engine = SyncEngine::with_network_probe(store.clone(), logger, probe);

        assert!(engine.sync_now("test_1").await);

        let target = gd_root.join("WPS Docs");
        assert_eq!(fs::read_to_string(target.join("notes.md")).unwrap(), "v1");
        assert_eq!(
            fs::read_to_string(target.join("项目A/子目录/报告.docx")).unwrap(),
            "doc v1"
        );
        assert!(target.join("空目录").is_dir());
        assert!(!target.join("项目A/~$报告.docx").exists());

        // Add AI polished file in Google Drive -> should pull back to WPS/_AI润色回传
        fs::create_dir_all(target.join("_AI润色回传")).unwrap();
        fs::write(target.join("_AI润色回传/报告_润色版.docx"), "polished").unwrap();

        // Update + add + delete locally
        fs::write(wps_dir.join("notes.md"), "v2 updated").unwrap();
        fs::write(wps_dir.join("new.txt"), "brand new").unwrap();
        fs::remove_file(wps_dir.join("项目A/子目录/报告.docx")).unwrap();
        fs::remove_dir_all(wps_dir.join("空目录")).unwrap();

        assert!(engine.sync_now("test_2").await);
        assert_eq!(
            fs::read_to_string(target.join("notes.md")).unwrap(),
            "v2 updated"
        );
        assert_eq!(fs::read_to_string(target.join("new.txt")).unwrap(), "brand new");
        assert!(!target.join("项目A/子目录/报告.docx").exists());
        assert!(!target.join("空目录").exists());
        assert_eq!(
            fs::read_to_string(wps_dir.join("_AI润色回传/报告_润色版.docx")).unwrap(),
            "polished"
        );
    }

    #[tokio::test]
    async fn multi_device_safe_mirror_protects_unseen_and_newer_remote() {
        let base = tempdir().unwrap();
        let store = Arc::new(ConfigStore::new(base.path().join("cfg")));
        let logger = Arc::new(AppLogger::new(base.path().join("logs"), "sync.log"));
        let laptop_wps = base.path().join("laptop_wps");
        let gd_root = base.path().join("gd");
        let gd_target = gd_root.join("WPS Docs");
        fs::create_dir_all(&laptop_wps).unwrap();
        fs::create_dir_all(&gd_target).unwrap();

        // Simulate files already uploaded by Desktop / Work PC to Google Drive:
        // 1) Brand-new file not yet downloaded by Laptop WPS
        fs::write(gd_target.join("公司新材料.docx"), "new from work pc").unwrap();
        // 2) Newer version on Google Drive vs older cached copy on Laptop
        let now = SystemTime::now();
        let older = now - Duration::from_secs(3600);
        fs::write(gd_target.join("周报.docx"), "newer version from work").unwrap();
        set_mtime(&gd_target.join("周报.docx"), now);
        fs::write(laptop_wps.join("周报.docx"), "old cached on laptop").unwrap();
        set_mtime(&laptop_wps.join("周报.docx"), older);
        // 3) Laptop's own new file
        fs::write(laptop_wps.join("家里笔记.md"), "home notes").unwrap();

        store
            .update_with(|c| {
                c.gdrive_local_root = gd_root.to_string_lossy().to_string();
                c.delete_policy = DeletePolicy::Permanent;
                c.bulk_delete_guard_enabled = true;
                c.bulk_delete_threshold = 2;
                c.pairs[0].local_wps_dir = laptop_wps.to_string_lossy().to_string();
                c.pairs[0].sync_mode = PairSyncMode::SafeMirror;
            })
            .unwrap();

        let engine = SyncEngine::with_network_probe(store.clone(), logger, StubProbe::new(false));
        assert!(engine.sync_now("laptop_first_sync").await);

        // Must NOT trigger any delete warning!
        assert_eq!(engine.snapshot().status, SyncStatusCode::Idle);
        assert!(engine.snapshot().pending_delete.is_none());
        // Work PC's unseen file MUST still exist on Google Drive!
        assert_eq!(
            fs::read_to_string(gd_target.join("公司新材料.docx")).unwrap(),
            "new from work pc"
        );
        // Newer remote file MUST NOT be overwritten by stale local copy!
        assert_eq!(
            fs::read_to_string(gd_target.join("周报.docx")).unwrap(),
            "newer version from work"
        );
        // Laptop's own new file MUST be uploaded normally!
        assert_eq!(
            fs::read_to_string(gd_target.join("家里笔记.md")).unwrap(),
            "home notes"
        );
    }

    #[tokio::test]
    async fn non_blocking_guard_skip_and_pull_and_low_data() {
        let base = tempdir().unwrap();
        let store = Arc::new(ConfigStore::new(base.path().join("cfg")));
        let logger = Arc::new(AppLogger::new(base.path().join("logs"), "sync.log"));
        let wps_dir = base.path().join("wps");
        let gd_root = base.path().join("gd");
        fs::create_dir_all(&wps_dir).unwrap();
        fs::create_dir_all(&gd_root).unwrap();

        for i in 0..5 {
            fs::write(wps_dir.join(format!("f{i}.txt")), format!("content {i}")).unwrap();
        }

        store
            .update_with(|c| {
                c.gdrive_local_root = gd_root.to_string_lossy().to_string();
                c.delete_policy = DeletePolicy::Permanent;
                c.bulk_delete_guard_enabled = true;
                c.bulk_delete_threshold = 3;
                c.bulk_delete_ratio_percent = 50;
                c.sync_in_low_data_mode = true;
                c.pairs[0].local_wps_dir = wps_dir.to_string_lossy().to_string();
            })
            .unwrap();

        let probe = StubProbe::new(true); // Low Data Mode ON
        let engine = SyncEngine::with_network_probe(store.clone(), logger, probe);

        // Low Data Mode + toggle ON (default) => syncs cleanly
        assert!(engine.sync_now("low_data_on").await);
        assert!(gd_root.join("WPS Docs/f0.txt").exists());

        // Turn Low Data Mode toggle OFF => pauses
        store.update_with(|c| c.sync_in_low_data_mode = false).unwrap();
        assert!(!engine.sync_now("low_data_off").await);
        assert_eq!(engine.snapshot().status, SyncStatusCode::PausedLowData);

        // Re-enable low data sync, delete 4 out of 5 files AND add a brand new file ->
        // Non-blocking guard MUST still sync the brand new file while deferring the 4 deletes!
        store.update_with(|c| c.sync_in_low_data_mode = true).unwrap();
        for i in 0..4 {
            fs::remove_file(wps_dir.join(format!("f{i}.txt"))).unwrap();
        }
        fs::write(wps_dir.join("brand_new.docx"), "still synced!").unwrap();

        assert!(!engine.sync_now("bulk_delete").await);
        assert_eq!(engine.snapshot().status, SyncStatusCode::AwaitingDeleteConfirm);
        assert!(gd_root.join("WPS Docs/f0.txt").exists());
        assert_eq!(
            fs::read_to_string(gd_root.join("WPS Docs/brand_new.docx")).unwrap(),
            "still synced!"
        );

        // Test 1: Pull pending-delete files back to local
        let pair_id = store.get().pairs[0].id.clone();
        let pulled = engine.pull_pending_delete(&pair_id).await.unwrap();
        assert_eq!(pulled, 4);
        assert!(wps_dir.join("f0.txt").exists());
        assert_eq!(engine.snapshot().status, SyncStatusCode::Idle);

        // Test 2: Delete again -> choose "保留云端并跳过" -> next sync does NOT nag!
        for i in 0..4 {
            fs::remove_file(wps_dir.join(format!("f{i}.txt"))).unwrap();
        }
        assert!(!engine.sync_now("bulk_delete_2").await);
        assert_eq!(engine.snapshot().status, SyncStatusCode::AwaitingDeleteConfirm);

        engine.skip_pending_delete();
        assert_eq!(engine.snapshot().status, SyncStatusCode::Idle);
        assert!(gd_root.join("WPS Docs/f0.txt").exists());

        // Subsequent sync MUST succeed cleanly without nagging again!
        assert!(engine.sync_now("after_skip").await);
        assert_eq!(engine.snapshot().status, SyncStatusCode::Idle);
        assert!(gd_root.join("WPS Docs/f0.txt").exists());
    }

    #[tokio::test]
    async fn date_archive_cache_with_office_whitelist_and_no_deletes() {
        let base = tempdir().unwrap();
        let store = Arc::new(ConfigStore::new(base.path().join("cfg")));
        let logger = Arc::new(AppLogger::new(base.path().join("logs"), "sync.log"));
        let cache_dir = base.path().join("wps_cache");
        let gd_root = base.path().join("gd");

        fs::create_dir_all(cache_dir.join("289103/a8f9b")).unwrap();
        fs::create_dir_all(cache_dir.join("999111/c0ffee")).unwrap();
        fs::create_dir_all(&gd_root).unwrap();

        // Real office documents buried in hash cache folders
        fs::write(cache_dir.join("289103/a8f9b/季度汇报.docx"), "report").unwrap();
        fs::write(cache_dir.join("289103/a8f9b/公文.ceb"), "ceb content").unwrap();
        fs::write(cache_dir.join("999111/c0ffee/架构图.vsdx"), "visio").unwrap();
        fs::write(cache_dir.join("999111/c0ffee/截图.png"), "png").unwrap();

        // Junk WPS cache files that MUST be filtered out
        fs::write(cache_dir.join("meta.db"), "sqlite").unwrap();
        fs::write(cache_dir.join("289103/index.dat"), "bin").unwrap();
        fs::write(cache_dir.join("289103/extensionless_blob"), "junk").unwrap();
        fs::write(cache_dir.join("289103/a8f9b/~$季度汇报.docx"), "lock").unwrap();
        fs::write(cache_dir.join("debug.log"), "logs").unwrap();

        let today = date_folder_from_mtime(0);

        store
            .update_with(|c| {
                c.gdrive_local_root = gd_root.to_string_lossy().to_string();
                c.office_whitelist_enabled = true;
                c.pairs = vec![FolderPair {
                    id: "cache_pair".to_string(),
                    name: "WPS 云文档缓存".to_string(),
                    local_wps_dir: cache_dir.to_string_lossy().to_string(),
                    gdrive_subfolder: DEFAULT_CACHE_SUBFOLDER.to_string(),
                    enabled: true,
                    sync_mode: PairSyncMode::DateArchive,
                    flatten_date_archive: true,
                }];
            })
            .unwrap();

        let engine = SyncEngine::with_network_probe(store.clone(), logger, StubProbe::new(false));
        assert!(engine.sync_now("cache_1").await);

        let date_dir = gd_root.join(DEFAULT_CACHE_SUBFOLDER).join(&today);
        assert_eq!(fs::read_to_string(date_dir.join("季度汇报.docx")).unwrap(), "report");
        assert_eq!(fs::read_to_string(date_dir.join("公文.ceb")).unwrap(), "ceb content");
        assert_eq!(fs::read_to_string(date_dir.join("架构图.vsdx")).unwrap(), "visio");
        assert_eq!(fs::read_to_string(date_dir.join("截图.png")).unwrap(), "png");

        // Junk files MUST NOT exist in Google Drive
        assert!(!date_dir.join("meta.db").exists());
        assert!(!date_dir.join("index.dat").exists());
        assert!(!date_dir.join("extensionless_blob").exists());
        assert!(!date_dir.join("~$季度汇报.docx").exists());
        assert!(!date_dir.join("debug.log").exists());

        // Simulate WPS clearing local cache -> Google Drive archives MUST remain intact!
        fs::remove_dir_all(cache_dir.join("289103")).unwrap();
        assert!(engine.sync_now("cache_after_evict").await);
        assert_eq!(engine.snapshot().status, SyncStatusCode::Idle);
        assert!(date_dir.join("季度汇报.docx").exists());
        assert!(date_dir.join("公文.ceb").exists());
    }

    #[tokio::test]
    async fn bidirectional_mode_pulls_new_remote_and_preserves_conflicts() {
        let base = tempdir().unwrap();
        let store = Arc::new(ConfigStore::new(base.path().join("cfg")));
        let logger = Arc::new(AppLogger::new(base.path().join("logs"), "sync.log"));
        let laptop_wps = base.path().join("laptop");
        let gd_root = base.path().join("gd");
        let gd_target = gd_root.join("WPS Docs");
        fs::create_dir_all(&laptop_wps).unwrap();
        fs::create_dir_all(&gd_target).unwrap();

        fs::write(gd_target.join("台式机新文件.docx"), "from desktop").unwrap();

        store
            .update_with(|c| {
                c.gdrive_local_root = gd_root.to_string_lossy().to_string();
                c.pairs[0].local_wps_dir = laptop_wps.to_string_lossy().to_string();
                c.pairs[0].sync_mode = PairSyncMode::Bidirectional;
            })
            .unwrap();

        let engine = SyncEngine::with_network_probe(store.clone(), logger, StubProbe::new(false));
        assert!(engine.sync_now("bidi_pull").await);
        assert_eq!(
            fs::read_to_string(laptop_wps.join("台式机新文件.docx")).unwrap(),
            "from desktop"
        );
    }

    #[tokio::test]
    async fn bridge_engine_resumes_after_network_and_source_recover() {
        let base = tempdir().unwrap();
        let store = Arc::new(ConfigStore::new(base.path().join("cfg")));
        let logger = Arc::new(AppLogger::new(base.path().join("logs"), "sync.log"));
        let src = base.path().join("WPS");
        let drive = base.path().join("Drive");
        fs::create_dir_all(src.join("子目录")).unwrap();
        fs::create_dir(&drive).unwrap();
        fs::write(src.join("子目录/文件.docx"), "v1").unwrap();
        store
            .update_with(|c| {
                c.gdrive_local_root = drive.display().to_string();
                c.pairs[0].local_wps_dir = src.display().to_string();
                c.pairs[0].sync_mode = PairSyncMode::WpsBridge;
            })
            .unwrap();
        let probe = StubProbe::new(false);
        let engine = SyncEngine::with_network_probe(store.clone(), logger, probe.clone());
        probe.status.write().unwrap().online = false;
        assert!(!engine.sync_now("offline").await);
        assert_eq!(engine.snapshot().status, SyncStatusCode::Offline);
        assert!(!drive.join("WPS Docs").exists());
        probe.status.write().unwrap().online = true;
        assert!(engine.sync_now("reconnect").await);
        let target = drive.join("WPS Docs/子目录/文件.docx");
        assert_eq!(fs::read(&target).unwrap(), b"v1");
        let unplugged = base.path().join("unplugged");
        fs::rename(&src, &unplugged).unwrap();
        assert!(!engine.sync_now("missing").await);
        assert!(target.exists());
        store.update_with(|c| c.sync_enabled = false).unwrap();
        fs::rename(&unplugged, &src).unwrap();
        fs::write(src.join("子目录/文件.docx"), "v2 revised").unwrap();
        store.update_with(|c| c.sync_enabled = true).unwrap();
        assert!(engine.sync_now("resume").await);
        assert_eq!(fs::read(&target).unwrap(), b"v2 revised");
    }
}
