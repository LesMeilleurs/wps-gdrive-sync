pub mod config;
pub mod engine;
pub mod gdrive_api;
pub mod ignore;
pub mod local_adapter;
pub mod logger;
pub mod network;
pub mod paths;
pub mod types;

#[cfg(test)]
mod tests {
    use crate::config::{ConfigStore, DEFAULT_SUBFOLDER};
    use crate::engine::SyncEngine;
    use crate::ignore::IgnoreMatcher;
    use crate::logger::AppLogger;
    use crate::network::NetworkProbe;
    use crate::types::{DeletePolicy, FolderPair, GDriveMode, NetworkStatus, SyncStatusCode};
    use std::fs;
    use std::sync::{Arc, RwLock};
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

    #[test]
    fn defaults_and_import_export() {
        let dir = tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        let cfg = store.get();
        assert!(cfg.sync_enabled);
        assert!(cfg.sync_in_low_data_mode);
        assert!(!cfg.launch_at_login);
        assert_eq!(cfg.pairs.len(), 1);
        assert_eq!(cfg.pairs[0].gdrive_subfolder, DEFAULT_SUBFOLDER);

        let exported = store.export_json(false).unwrap();
        let imported = store.import_json(&exported).unwrap();
        assert_eq!(imported.pairs[0].gdrive_subfolder, "WPS Docs");
    }

    #[test]
    fn ignore_patterns_and_size_limit() {
        let patterns = vec!["~$*".to_string(), "*.mp4".to_string(), "临时/".to_string()];
        let matcher = IgnoreMatcher::new(&patterns, vec!["_AI润色回传".to_string()], 10);
        assert!(matcher.is_ignored_path("~$report.docx"));
        assert!(matcher.is_ignored_path("sub/video.mp4"));
        assert!(matcher.is_ignored_path("临时/a.txt"));
        assert!(matcher.is_ignored_path("_AI润色回传/output.docx"));
        assert!(!matcher.is_ignored_path("项目/方案.docx"));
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
    async fn bulk_delete_guard_and_low_data_switch() {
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

        // Re-enable low data sync, then delete 4 out of 5 files -> triggers Bulk Delete Guard!
        store.update_with(|c| c.sync_in_low_data_mode = true).unwrap();
        for i in 0..4 {
            fs::remove_file(wps_dir.join(format!("f{i}.txt"))).unwrap();
        }
        assert!(!engine.sync_now("bulk_delete").await);
        assert_eq!(engine.snapshot().status, SyncStatusCode::AwaitingDeleteConfirm);
        assert!(gd_root.join("WPS Docs/f0.txt").exists());

        // Approve pending delete -> deletes cleanly
        let pair_id = store.get().pairs[0].id.clone();
        assert!(engine.approve_pending_delete(&pair_id).await);
        assert!(!gd_root.join("WPS Docs/f0.txt").exists());
        assert!(gd_root.join("WPS Docs/f4.txt").exists());
    }
}
