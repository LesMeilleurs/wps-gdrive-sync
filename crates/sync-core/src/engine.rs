use crate::config::ConfigStore;
use crate::gdrive_api::{
    pull_remote_paths_gdrive_api, sync_google_api_mirror, GoogleApiSyncOptions,
};
use crate::ignore::IgnoreMatcher;
use crate::local_adapter::{
    pull_remote_paths_local, sync_local_folder_mirror, LocalSyncOptions,
};
use crate::logger::AppLogger;
use crate::network::{NetworkProbe, SystemNetworkProbe};
use crate::state::BaselineStore;
use crate::types::{
    AppConfig, GDriveMode, NetworkStatus, PendingDeleteWarning, SyncActivityItem, SyncProgress,
    SyncStateSnapshot, SyncStats, SyncStatusCode,
};
use chrono::Utc;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::VecDeque;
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
    pub baseline_store: Arc<BaselineStore>,
    pub logger: Arc<AppLogger>,
    network_probe: Arc<dyn NetworkProbe>,
    state: Arc<RwLock<EngineStateInner>>,
    state_tx: broadcast::Sender<SyncStateSnapshot>,
    sync_mutex: AsyncMutex<()>,
    cancel_flag: Arc<AtomicBool>,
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
        let baseline_store = Arc::new(BaselineStore::new(config_store.config_dir()));
        let (state_tx, _) = broadcast::channel(64);
        Arc::new(Self {
            config_store,
            baseline_store,
            logger,
            network_probe,
            state: Arc::new(RwLock::new(EngineStateInner::default())),
            state_tx,
            sync_mutex: AsyncMutex::new(()),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            watchers: Mutex::new(Vec::new()),
            reconcile_handle: Mutex::new(None),
            debounce_tx: Mutex::new(None),
        })
    }

    fn build_matcher(cfg: &AppConfig, excluded_top: Vec<String>, max_mb: u64) -> IgnoreMatcher {
        let allowed = if cfg.office_whitelist_enabled {
            Some(cfg.allowed_extensions.as_slice())
        } else {
            None
        };
        IgnoreMatcher::with_whitelist(&cfg.ignore_patterns, excluded_top, max_mb, allowed)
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
            // A desktop volume can be missing during OS login. Retry without
            // creating the source or interpreting an unavailable tree as empty.
            if enabled_pairs
                .iter()
                .any(|p| p.sync_mode == crate::types::PairSyncMode::WpsBridge)
            {
                let engine = Arc::clone(self);
                let retry = tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_secs(cfg.reconcile_interval_sec)).await;
                        engine.sync_now("retry_mount").await;
                    }
                });
                *self.reconcile_handle.lock().unwrap() = Some(retry);
            }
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
            let matcher = Self::build_matcher(&cfg, excluded_top, 0);
            let tx_clone = tx.clone();
            let root_clone = watch_root.clone();
            let pair_name = pair.name.clone();

            let watcher_res = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                if let Ok(event) = res {
                    if matches!(event.kind, notify::EventKind::Access(_)) {
                        return;
                    }
                    let relevant = event.paths.iter().any(|p| {
                        p.strip_prefix(&root_clone)
                            .ok()
                            .map(|rel| {
                                let rel_posix = rel
                                    .components()
                                    .map(|c| c.as_os_str().to_string_lossy())
                                    .collect::<Vec<_>>()
                                    .join("/");
                                if rel_posix.is_empty() || matcher.is_ignored_path(&rel_posix) {
                                    return false;
                                }
                                if p.is_dir() {
                                    true
                                } else {
                                    matcher.is_allowed_file(&rel_posix)
                                }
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
        crate::bridge::validate(cfg)?;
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

    pub async fn approve_pending_delete(self: &Arc<Self>, pair_id: &str, created_at: &str) -> bool {
        let Some(pd) = self
            .snapshot()
            .pending_delete
            .filter(|p| p.pair_id == pair_id && p.created_at == created_at)
        else {
            return false;
        };
        self.sync_inner("approved_bulk_delete", Some(pd)).await
    }

    /// Keeps the pending-delete files on Google Drive permanently (suppresses repeated delete warnings)
    /// until those files appear locally again.
    pub fn skip_pending_delete(&self) {
        let pending = {
            let mut g = self.state.write().unwrap();
            let pd = g.pending_delete.take();
            g.status = SyncStatusCode::Idle;
            g.status_message = "已保留云端文件并跳过删除，不再重复提醒".to_string();
            pd
        };
        if let Some(pd) = pending {
            let paths = if pd.all_paths.is_empty() {
                pd.sample_paths
            } else {
                pd.all_paths
            };
            let count = paths.len();
            let _ = self.baseline_store.mark_kept_remote(&pd.pair_id, &paths);
            self.logger.info(format!(
                "用户选择「保留云端并跳过删除」：任务「{}」共保留 {} 个云端文件。",
                pd.pair_name, count
            ));
        }
        self.emit_snapshot();
    }

    /// Alias kept for IPC backward compatibility: delegates to skip_pending_delete so it stops nagging.
    pub fn cancel_pending_delete(&self) {
        self.skip_pending_delete();
    }

    /// Pulls the pending-delete files from Google Drive back into the local WPS directory.
    pub async fn pull_pending_delete(self: &Arc<Self>, pair_id: &str) -> Result<usize, String> {
        let _guard = self.sync_mutex.lock().await;
        let pending = {
            let g = self.state.read().unwrap();
            g.pending_delete.clone()
        };
        let Some(pd) = pending else {
            return Ok(0);
        };
        if pd.pair_id != pair_id {
            return Err("未找到匹配的待处理删除任务".to_string());
        }
        let cfg = self.config_store.get();
        let Some(pair) = cfg.pairs.iter().find(|p| p.id == pair_id).cloned() else {
            return Err("未找到对应的同步目录任务".to_string());
        };
        if pair.sync_mode == crate::types::PairSyncMode::WpsBridge {
            return Err("合并镜像禁止写回 WPS".into());
        }
        let paths = if pd.all_paths.is_empty() {
            pd.sample_paths.clone()
        } else {
            pd.all_paths.clone()
        };

        {
            let mut g = self.state.write().unwrap();
            g.status = SyncStatusCode::Syncing;
            g.status_message = format!("正在从 Google Drive 拉回 {} 个文件到本机...", paths.len());
        }
        self.emit_snapshot();

        let pulled_res = match cfg.gdrive_mode {
            GDriveMode::LocalFolder => {
                let gd_root = PathBuf::from(&cfg.gdrive_local_root);
                pull_remote_paths_local(
                    &pair,
                    &gd_root,
                    &paths,
                    &self.baseline_store,
                    &self.cancel_flag,
                    &self.logger,
                )
            }
            GDriveMode::GoogleApi => {
                pull_remote_paths_gdrive_api(
                    &pair,
                    &cfg.google_api,
                    &cfg.proxy_url,
                    &paths,
                    &self.baseline_store,
                    &self.cancel_flag,
                    &self.logger,
                )
                .await
            }
        };

        match pulled_res {
            Ok(n) => {
                {
                    let mut g = self.state.write().unwrap();
                    g.pending_delete = None;
                    g.status = SyncStatusCode::Idle;
                    g.status_message = format!("已从 Google Drive 拉回 {} 个文件到本机", n);
                }
                self.push_activity(SyncActivityItem {
                    id: format!("{:x}", rand::random::<u64>()),
                    timestamp: Utc::now().to_rfc3339(),
                    pair_name: pair.name,
                    action: "pulled".to_string(),
                    relative_path: format!("从云端拉回 {} 个文件", n),
                    local_full_path: Some(pair.local_wps_dir),
                    size_bytes: None,
                    message: None,
                });
                self.emit_snapshot();
                Ok(n)
            }
            Err(e) => {
                {
                    let mut g = self.state.write().unwrap();
                    g.last_error = Some(e.clone());
                    g.status = SyncStatusCode::Error;
                    g.status_message = format!("拉回失败：{e}");
                }
                self.emit_snapshot();
                Err(e)
            }
        }
    }

    pub async fn sync_now(self: &Arc<Self>, reason: &str) -> bool {
        self.sync_inner(reason, None).await
    }
    async fn sync_inner(
        self: &Arc<Self>,
        reason: &str,
        approval: Option<PendingDeleteWarning>,
    ) -> bool {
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
        if !net.online
            && (cfg.gdrive_mode == GDriveMode::GoogleApi
                || cfg
                    .pairs
                    .iter()
                    .any(|p| p.enabled && p.sync_mode == crate::types::PairSyncMode::WpsBridge))
        {
            {
                let mut g = self.state.write().unwrap();
                g.status = SyncStatusCode::Offline;
                g.status_message = "当前处于离线状态，恢复联网后将自动同步".to_string();
            }
            self.logger.warn("当前无网络连接，跳过本次同步。");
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
            g.pending_delete = None;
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
        let mut total_pulled = 0usize;
        let mut total_archived = 0usize;
        let mut total_protected = 0usize;
        let mut total_folder_changes = 0usize;
        let mut total_pullback = 0usize;
        let mut tracked_files = 0usize;
        let mut tracked_folders = 0usize;
        let mut first_pending_delete: Option<PendingDeleteWarning> = None;

        let active_pairs: Vec<_> = cfg
            .pairs
            .iter()
            .filter(|p| p.enabled && !p.local_wps_dir.is_empty())
            .cloned()
            .collect();

        self.logger.info(format!(
            "开始同步 [{}]：共 {} 个活跃任务（办公文档白名单：{}）",
            reason,
            active_pairs.len(),
            if cfg.office_whitelist_enabled { "开启" } else { "关闭" }
        ));

        for pair in &active_pairs {
            let matcher = Self::build_matcher(&cfg, excluded_top.clone(), cfg.max_file_size_mb);
            let approved_paths = approval
                .as_ref()
                .filter(|pd| pd.pair_id == pair.id)
                .map(|pd| pd.all_paths.as_slice());
            let force_delete = approved_paths.is_some();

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
                        approved_paths,
                        pair,
                        gdrive_local_root: &gdrive_root,
                        ignore: &matcher,
                        baseline_store: &self.baseline_store,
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
                        baseline_store: &self.baseline_store,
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
                Ok(res) => {
                    total_added += res.added;
                    total_updated += res.updated;
                    total_deleted += res.deleted;
                    total_pulled += res.pulled;
                    total_archived += res.archived;
                    total_protected += res.protected;
                    total_folder_changes += res.folders_created + res.folders_deleted;
                    total_pullback += res.pullback_count;
                    tracked_files += res.tracked_files;
                    tracked_folders += res.tracked_folders;
                    if first_pending_delete.is_none() && res.pending_delete.is_some() {
                        first_pending_delete = res.pending_delete;
                    }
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
        let total_changes = total_added
            + total_updated
            + total_deleted
            + total_pulled
            + total_archived
            + total_folder_changes
            + total_pullback;

        let mut parts = Vec::new();
        if total_added > 0 {
            parts.push(format!("新增 {}", total_added));
        }
        if total_updated > 0 {
            parts.push(format!("更新 {}", total_updated));
        }
        if total_archived > 0 {
            parts.push(format!("按日期归档 {}", total_archived));
        }
        if total_pulled > 0 {
            parts.push(format!("双向拉回 {}", total_pulled));
        }
        if total_deleted > 0 {
            parts.push(format!("删除 {}", total_deleted));
        }
        if total_folder_changes > 0 {
            parts.push(format!("目录变更 {}", total_folder_changes));
        }
        if total_pullback > 0 {
            parts.push(format!("AI回传 {}", total_pullback));
        }
        if total_protected > 0 {
            parts.push(format!("已保护或等待复核 {}", total_protected));
        }

        let summary = if total_changes == 0 && total_protected == 0 {
            format!("已是最新（共 {} 个办公文档，{} 个目录）", tracked_files, tracked_folders)
        } else {
            parts.join("，")
        };

        let has_pending = first_pending_delete.is_some();
        {
            let mut g = self.state.write().unwrap();
            g.stats = SyncStats {
                tracked_files,
                tracked_folders,
                last_sync_at: Some(Utc::now().to_rfc3339()),
                last_sync_duration_ms: duration_ms,
                last_summary: summary.clone(),
            };
            g.progress = SyncProgress {
                percent: 100,
                added_count: total_added + total_archived,
                updated_count: total_updated + total_pulled,
                deleted_count: total_deleted,
                ..Default::default()
            };
            if let Some(warning) = first_pending_delete {
                g.status = SyncStatusCode::AwaitingDeleteConfirm;
                g.status_message = format!(
                    "其余文件已同步；任务「{}」有 {} 个历史文件待确认删除",
                    warning.pair_name, warning.delete_count
                );
                g.pending_delete = Some(warning);
            } else {
                g.status = SyncStatusCode::Idle;
                g.status_message = if net.low_data_mode && cfg.sync_in_low_data_mode {
                    format!("已同步（低数据模式下保持同步）· {}", summary)
                } else {
                    format!("已同步 · {}", summary)
                };
            }
        }
        self.logger
            .info(format!("同步完成 ({}ms)：{}", duration_ms, summary));
        self.emit_snapshot();
        !has_pending
    }
}
