use crate::config::ConfigStore;
use crate::gdrive_api::{sync_google_api_mirror, GoogleApiSyncOptions};
use crate::ignore::IgnoreMatcher;
use crate::local_adapter::{sync_local_folder_mirror, LocalSyncOptions, PairSyncOutcome};
use crate::logger::AppLogger;
use crate::network::{NetworkProbe, SystemNetworkProbe};
use crate::types::{
    AppConfig, GDriveMode, NetworkStatus, PendingDeleteWarning, SyncActivityItem, SyncProgress,
    SyncStateSnapshot, SyncStats, SyncStatusCode,
};
use chrono::Utc;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, Mutex as AsyncMutex};

const MAX_ACTIVITIES: usize = 120;

struct EngineStateInner {
    status: SyncStatusCode,
    status_message: String,
    last_error: Option<String>,
    progress: SyncProgress,
    stats: SyncStats,
    network: NetworkStatus,
    pending_delete: Option<PendingDeleteWarning>,
    activities: VecDeque<SyncActivityItem>,
    active_pair_count: usize,
}

impl Default for EngineStateInner {
    fn default() -> Self {
        Self {
            status: SyncStatusCode::Unconfigured,
            status_message: "请先配置本机 WPS 目录与 Google Drive 目标".to_string(),
            last_error: None,
            progress: SyncProgress::default(),
            stats: SyncStats {
                last_summary: "尚未执行同步".to_string(),
                ..Default::default()
            },
            network: NetworkStatus::default(),
            pending_delete: None,
            activities: VecDeque::with_capacity(MAX_ACTIVITIES),
            active_pair_count: 0,
        }
    }
}

pub struct SyncEngine {
    pub config_store: Arc<ConfigStore>,
    pub logger: Arc<AppLogger>,
    network_probe: Arc<dyn NetworkProbe>,
    state: Arc<RwLock<EngineStateInner>>,
    state_tx: broadcast::Sender<SyncStateSnapshot>,
    sync_mutex: AsyncMutex<()>,
    cancel_flag: Arc<AtomicBool>,
    approved_delete_pairs: Mutex<HashSet<String>>,
    watchers: Mutex<Vec<RecommendedWatcher>>,
    reconcile_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    debounce_tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
}

impl SyncEngine {
    pub fn new(
        config_store: Arc<ConfigStore>,
        logger: Arc<AppLogger>,
        resource_dir: Option<PathBuf>,
    ) -> Arc<Self> {
        let probe: Arc<dyn NetworkProbe> = Arc::new(SystemNetworkProbe::new(resource_dir));
        Self::with_network_probe(config_store, logger, probe)
    }

    pub fn with_network_probe(
        config_store: Arc<ConfigStore>,
        logger: Arc<AppLogger>,
        network_probe: Arc<dyn NetworkProbe>,
    ) -> Arc<Self> {
        let (state_tx, _) = broadcast::channel(64);
        Arc::new(Self {
            config_store,
            logger,
            network_probe,
            state: Arc::new(RwLock::new(EngineStateInner::default())),
            state_tx,
            sync_mutex: AsyncMutex::new(()),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            approved_delete_pairs: Mutex::new(HashSet::new()),
            watchers: Mutex::new(Vec::new()),
            reconcile_handle: Mutex::new(None),
            debounce_tx: Mutex::new(None),
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SyncStateSnapshot> {
        self.state_tx.subscribe()
    }

    pub fn snapshot(&self) -> SyncStateSnapshot {
        let g = self.state.read().unwrap();
        SyncStateSnapshot {
            status: g.status.clone(),
            status_message: g.status_message.clone(),
            last_error: g.last_error.clone(),
            progress: g.progress.clone(),
            stats: g.stats.clone(),
            network: g.network.clone(),
            pending_delete: g.pending_delete.clone(),
            activities: g.activities.iter().take(60).cloned().collect(),
            active_pair_count: g.active_pair_count,
        }
    }

    fn emit_snapshot(&self) {
        let _ = self.state_tx.send(self.snapshot());
    }

    fn push_activity(&self, item: SyncActivityItem) {
        {
            let mut g = self.state.write().unwrap();
            if g.activities.len() >= MAX_ACTIVITIES {
                g.activities.pop_back();
            }
            g.activities.push_front(item);
        }
        self.emit_snapshot();
    }

    pub fn refresh_network(&self) -> NetworkStatus {
        let status = self.network_probe.probe();
        {
            let mut g = self.state.write().unwrap();
            g.network = status.clone();
        }
        self.emit_snapshot();
        status
    }

    pub async fn start(self: &Arc<Self>) {
        self.reload_configuration(true).await;
    }

    pub fn stop(&self) {
        self.cancel_flag.store(true, Ordering::Relaxed);
        self.watchers.lock().unwrap().clear();
        if let Some(handle) = self.reconcile_handle.lock().unwrap().take() {
            handle.abort();
        }
        *self.debounce_tx.lock().unwrap() = None;
    }

    pub async fn reload_configuration(self: &Arc<Self>, run_initial_sync: bool) {
        self.watchers.lock().unwrap().clear();
        if let Some(handle) = self.reconcile_handle.lock().unwrap().take() {
            handle.abort();
        }
        *self.debounce_tx.lock().unwrap() = None;
        self.cancel_flag.store(false, Ordering::Relaxed);

        let cfg = self.config_store.get();
        let net = self.network_probe.probe();
        let enabled_pairs: Vec<_> = cfg
            .pairs
            .iter()
            .filter(|p| p.enabled && !p.local_wps_dir.is_empty())
            .cloned()
            .collect();

        {
            let mut g = self.state.write().unwrap();
            g.network = net;
            g.active_pair_count = enabled_pairs.len();
            g.pending_delete = None;
        }

        if !cfg.sync_enabled {
            self.cancel_flag.store(true, Ordering::Relaxed);
            {
                let mut g = self.state.write().unwrap();
                g.status = SyncStatusCode::Paused;
                g.status_message = "同步已关闭（可在设置或托盘重新开启）".to_string();
                g.progress = SyncProgress::default();
            }
            self.logger.info("同步开关已关闭，暂停实时监听与同步。");
            self.emit_snapshot();
            return;
        }

        if let Err(reason) = self.validate_config(&cfg) {
            {
                let mut g = self.state.write().unwrap();
                g.status = SyncStatusCode::Unconfigured;
                g.status_message = reason;
                g.progress = SyncProgress::default();
            }
            self.emit_snapshot();
            return;
        }

        // Start debounced fs watcher channel
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        *self.debounce_tx.lock().unwrap() = Some(tx.clone());

        let engine_for_debounce = Arc::clone(self);
        let debounce_ms = cfg.debounce_ms;
        let reconcile_sec = cfg.reconcile_interval_sec;

        let handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(reconcile_sec));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await; // consume immediate first tick

            loop {
                tokio::select! {
                    Some(reason) = rx.recv() => {
                        // Drain burst events during debounce window
                        let deadline = tokio::time::sleep(Duration::from_millis(debounce_ms));
                        tokio::pin!(deadline);
                        loop {
                            tokio::select! {
                                _ = &mut deadline => break,
                                msg = rx.recv() => {
                                    if msg.is_none() { return; }
                                }
                            }
                        }
                        let _ = engine_for_debounce.sync_now(&reason).await;
                    }
                    _ = interval.tick() => {
                        let _ = engine_for_debounce.sync_now("periodic_reconcile").await;
                    }
                }
            }
        });
        *self.reconcile_handle.lock().unwrap() = Some(handle);

        // Register native OS filesystem watchers for every enabled pair
        let mut created_watchers = Vec::new();
        for pair in &enabled_pairs {
            let watch_root = PathBuf::from(&pair.local_wps_dir);
            if !watch_root.exists() {
                continue;
            }
            let excluded_top = if cfg.ai_pullback_enabled {
                vec![cfg.ai_pullback_subfolder.clone()]
            } else {
                vec![]
            };
            let matcher = IgnoreMatcher::new(&cfg.ignore_patterns, excluded_top, 0);
            let tx_clone = tx.clone();
            let root_clone = watch_root.clone();
            let pair_name = pair.name.clone();

            let watcher_res = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                if let Ok(event) = res {
                    let relevant = event.paths.iter().any(|p| {
                        p.strip_prefix(&root_clone)
                            .ok()
                            .map(|rel| {
                                let rel_posix = rel
                                    .components()
                                    .map(|c| c.as_os_str().to_string_lossy())
                                    .collect::<Vec<_>>()
                                    .join("/");
                                !rel_posix.is_empty() && !matcher.is_ignored_path(&rel_posix)
                            })
                            .unwrap_or(true)
                    });
                    if relevant {
                        let _ = tx_clone.send(format!("fs:{pair_name}"));
                    }
                }
            });

            match watcher_res {
                Ok(mut w) => {
                    if let Err(e) = w.watch(&watch_root, RecursiveMode::Recursive) {
                        self.logger
                            .warn(format!("监听目录 {} 失败：{}", watch_root.display(), e));
                    } else {
                        self.logger
                            .info(format!("已启动实时监听「{}」：{}", pair.name, watch_root.display()));
                        created_watchers.push(w);
                    }
                }
                Err(e) => {
                    self.logger.warn(format!("初始化文件监听器失败：{e}"));
                }
            }
        }
        *self.watchers.lock().unwrap() = created_watchers;

        if run_initial_sync {
            let _ = self.sync_now("startup").await;
        } else {
            {
                let mut g = self.state.write().unwrap();
                g.status = SyncStatusCode::Idle;
                g.status_message = "实时监听运行中".to_string();
            }
            self.emit_snapshot();
        }
    }

    fn validate_config(&self, cfg: &AppConfig) -> Result<(), String> {
        let active: Vec<_> = cfg
            .pairs
            .iter()
            .filter(|p| p.enabled && !p.local_wps_dir.is_empty())
            .collect();
        if active.is_empty() {
            return Err("请至少配置并启用一个本机 WPS 同步目录".to_string());
        }
        for pair in &active {
            if !Path::new(&pair.local_wps_dir).exists() {
                return Err(format!("本地 WPS 目录不存在：{}", pair.local_wps_dir));
            }
        }
        match cfg.gdrive_mode {
            GDriveMode::LocalFolder => {
                if cfg.gdrive_local_root.is_empty() {
                    return Err("请选择 Google Drive 桌面端根目录，或切换至 API 直连模式".to_string());
                }
                if !Path::new(&cfg.gdrive_local_root).exists() {
                    return Err(format!(
                        "Google Drive 根目录不可访问：{}",
                        cfg.gdrive_local_root
                    ));
                }
            }
            GDriveMode::GoogleApi => {
                if cfg.google_api.client_id.is_empty()
                    || cfg.google_api.client_secret.is_empty()
                    || cfg.google_api.refresh_token.is_empty()
                {
                    return Err("请在设置中完成 Google Drive API 账号授权".to_string());
                }
            }
        }
        Ok(())
    }

    pub async fn approve_pending_delete(self: &Arc<Self>, pair_id: &str) -> bool {
        self.approved_delete_pairs
            .lock()
            .unwrap()
            .insert(pair_id.to_string());
        {
            let mut g = self.state.write().unwrap();
            g.pending_delete = None;
        }
        self.logger
            .info(format!("用户已确认大批量删除任务 ({pair_id})，继续执行同步。"));
        self.emit_snapshot();
        self.sync_now("approved_bulk_delete").await
    }

    pub fn cancel_pending_delete(&self) {
        {
            let mut g = self.state.write().unwrap();
            g.pending_delete = None;
            g.status = SyncStatusCode::Idle;
            g.status_message = "已取消本次大批量删除，文件保持原状".to_string();
        }
        self.logger.info("用户取消了大批量删除操作。");
        self.emit_snapshot();
    }

    pub async fn sync_now(self: &Arc<Self>, reason: &str) -> bool {
        let _guard = self.sync_mutex.lock().await;
        self.cancel_flag.store(false, Ordering::Relaxed);

        let cfg = self.config_store.get();
        if !cfg.sync_enabled {
            {
                let mut g = self.state.write().unwrap();
                g.status = SyncStatusCode::Paused;
                g.status_message = "同步已暂停".to_string();
            }
            self.emit_snapshot();
            return false;
        }

        if let Err(msg) = self.validate_config(&cfg) {
            {
                let mut g = self.state.write().unwrap();
                g.status = SyncStatusCode::Unconfigured;
                g.status_message = msg;
            }
            self.emit_snapshot();
            return false;
        }

        // Network & Low Data Mode check
        let net = self.network_probe.probe();
        {
            let mut g = self.state.write().unwrap();
            g.network = net.clone();
        }
        if !net.online && cfg.gdrive_mode == GDriveMode::GoogleApi {
            {
                let mut g = self.state.write().unwrap();
                g.status = SyncStatusCode::Offline;
                g.status_message = "当前处于离线状态，恢复联网后将自动同步".to_string();
            }
            self.logger.warn("当前无网络连接，跳过本次 Google Drive API 同步。");
            self.emit_snapshot();
            return false;
        }
        if net.low_data_mode && !cfg.sync_in_low_data_mode {
            {
                let mut g = self.state.write().unwrap();
                g.status = SyncStatusCode::PausedLowData;
                g.status_message = "当前处于低数据/按流量计费模式，已按设置暂停同步".to_string();
            }
            self.logger
                .info("检测到低数据模式且未开启低数据同步开关，已暂停本次同步。");
            self.emit_snapshot();
            return false;
        }

        let started = Instant::now();
        {
            let mut g = self.state.write().unwrap();
            g.status = SyncStatusCode::Scanning;
            g.status_message = "正在扫描 WPS 与 Google Drive 差异...".to_string();
            g.last_error = None;
            g.progress = SyncProgress {
                phase: "scanning".to_string(),
                current_file: "扫描目录结构...".to_string(),
                ..Default::default()
            };
        }
        self.emit_snapshot();

        let excluded_top = if cfg.ai_pullback_enabled {
            vec![cfg.ai_pullback_subfolder.clone()]
        } else {
            vec![]
        };

        let mut total_added = 0usize;
        let mut total_updated = 0usize;
        let mut total_deleted = 0usize;
        let mut total_folder_changes = 0usize;
        let mut total_pullback = 0usize;
        let mut tracked_files = 0usize;
        let mut tracked_folders = 0usize;

        let active_pairs: Vec<_> = cfg
            .pairs
            .iter()
            .filter(|p| p.enabled && !p.local_wps_dir.is_empty())
            .cloned()
            .collect();

        self.logger.info(format!(
            "开始镜像同步 [{}]：共 {} 个活跃目录任务",
            reason,
            active_pairs.len()
        ));

        for pair in &active_pairs {
            let matcher = IgnoreMatcher::new(
                &cfg.ignore_patterns,
                excluded_top.clone(),
                cfg.max_file_size_mb,
            );
            let force_delete = self
                .approved_delete_pairs
                .lock()
                .unwrap()
                .remove(&pair.id);

            let engine_ref = Arc::clone(self);
            let on_prog = move |prog: SyncProgress| {
                {
                    let mut g = engine_ref.state.write().unwrap();
                    g.progress = prog.clone();
                    if prog.phase == "uploading" || prog.phase == "deleting" {
                        g.status = SyncStatusCode::Syncing;
                        g.status_message = if prog.phase == "deleting" {
                            format!(
                                "正在同步删除「{}」({}/{})",
                                prog.current_pair, prog.completed_ops, prog.total_ops
                            )
                        } else {
                            format!(
                                "正在同步「{}」({}/{})",
                                prog.current_pair, prog.completed_ops, prog.total_ops
                            )
                        };
                    }
                }
                engine_ref.emit_snapshot();
            };

            let engine_act = Arc::clone(self);
            let on_act = move |act: SyncActivityItem| {
                engine_act.push_activity(act);
            };

            let outcome = match cfg.gdrive_mode {
                GDriveMode::LocalFolder => {
                    let gdrive_root = PathBuf::from(&cfg.gdrive_local_root);
                    let opts = LocalSyncOptions {
                        pair,
                        gdrive_local_root: &gdrive_root,
                        ignore: &matcher,
                        delete_policy: &cfg.delete_policy,
                        bulk_delete_guard_enabled: cfg.bulk_delete_guard_enabled,
                        bulk_delete_threshold: cfg.bulk_delete_threshold,
                        bulk_delete_ratio_percent: cfg.bulk_delete_ratio_percent,
                        force_allow_bulk_delete: force_delete,
                        ai_pullback_enabled: cfg.ai_pullback_enabled,
                        ai_pullback_subfolder: &cfg.ai_pullback_subfolder,
                        cancel_flag: &self.cancel_flag,
                        logger: &self.logger,
                    };
                    sync_local_folder_mirror(opts, on_prog, on_act)
                }
                GDriveMode::GoogleApi => {
                    let opts = GoogleApiSyncOptions {
                        pair,
                        api_config: &cfg.google_api,
                        proxy_url: &cfg.proxy_url,
                        ignore: &matcher,
                        delete_policy: &cfg.delete_policy,
                        bulk_delete_guard_enabled: cfg.bulk_delete_guard_enabled,
                        bulk_delete_threshold: cfg.bulk_delete_threshold,
                        bulk_delete_ratio_percent: cfg.bulk_delete_ratio_percent,
                        force_allow_bulk_delete: force_delete,
                        ai_pullback_enabled: cfg.ai_pullback_enabled,
                        ai_pullback_subfolder: &cfg.ai_pullback_subfolder,
                        cancel_flag: &self.cancel_flag,
                        logger: &self.logger,
                    };
                    sync_google_api_mirror(opts, on_prog, on_act).await
                }
            };

            match outcome {
                Ok(PairSyncOutcome::Completed(res)) => {
                    total_added += res.added;
                    total_updated += res.updated;
                    total_deleted += res.deleted;
                    total_folder_changes += res.folders_created + res.folders_deleted;
                    total_pullback += res.pullback_count;
                    tracked_files += res.tracked_files;
                    tracked_folders += res.tracked_folders;
                }
                Ok(PairSyncOutcome::NeedsDeleteConfirm(warning)) => {
                    {
                        let mut g = self.state.write().unwrap();
                        g.status = SyncStatusCode::AwaitingDeleteConfirm;
                        g.status_message = format!(
                            "防误删保护：任务「{}」将同步删除 {} 个文件，请确认",
                            warning.pair_name, warning.delete_count
                        );
                        g.pending_delete = Some(warning);
                    }
                    self.emit_snapshot();
                    return false;
                }
                Err(err_msg) => {
                    self.logger.error(format!("任务「{}」同步失败：{}", pair.name, err_msg));
                    self.push_activity(SyncActivityItem {
                        id: format!("{:x}", rand::random::<u64>()),
                        timestamp: Utc::now().to_rfc3339(),
                        pair_name: pair.name.clone(),
                        action: "error".to_string(),
                        relative_path: String::new(),
                        local_full_path: None,
                        size_bytes: None,
                        message: Some(err_msg.clone()),
                    });
                    {
                        let mut g = self.state.write().unwrap();
                        g.last_error = Some(err_msg.clone());
                        g.status = SyncStatusCode::Error;
                        g.status_message = format!("同步出错：{}", err_msg);
                    }
                    self.emit_snapshot();
                    return false;
                }
            }
        }

        let duration_ms = started.elapsed().as_millis() as u64;
        let total_changes =
            total_added + total_updated + total_deleted + total_folder_changes + total_pullback;
        let summary = if total_changes == 0 {
            format!("已是最新（共 {} 个文件，{} 个目录）", tracked_files, tracked_folders)
        } else if total_pullback > 0 {
            format!(
                "新增 {}，更新 {}，删除 {}，目录变更 {}，AI回传 {}",
                total_added, total_updated, total_deleted, total_folder_changes, total_pullback
            )
        } else {
            format!(
                "新增 {}，更新 {}，删除 {}，目录变更 {}",
                total_added, total_updated, total_deleted, total_folder_changes
            )
        };

        {
            let mut g = self.state.write().unwrap();
            g.status = SyncStatusCode::Idle;
            g.status_message = if net.low_data_mode && cfg.sync_in_low_data_mode {
                format!("已同步（低数据模式下保持同步）· {}", summary)
            } else {
                format!("已同步 · {}", summary)
            };
            g.stats = SyncStats {
                tracked_files,
                tracked_folders,
                last_sync_at: Some(Utc::now().to_rfc3339()),
                last_sync_duration_ms: duration_ms,
                last_summary: summary.clone(),
            };
            g.progress = SyncProgress {
                percent: 100,
                added_count: total_added,
                updated_count: total_updated,
                deleted_count: total_deleted,
                ..Default::default()
            };
        }
        self.logger
            .info(format!("同步完成 ({}ms)：{}", duration_ms, summary));
        self.emit_snapshot();
        true
    }
}
