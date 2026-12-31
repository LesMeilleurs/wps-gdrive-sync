use crate::types::{
    AppConfig, DeletePolicy, FolderPair, GDriveMode, GoogleApiConfig, NotifyMode, PairSyncMode,
    ThemeMode,
};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

pub const DEFAULT_SUBFOLDER: &str = "WPS Docs";
pub const DEFAULT_CACHE_SUBFOLDER: &str = "WPS 云文档缓存";
pub const DEFAULT_AI_PULLBACK: &str = "_AI润色回传";

pub fn default_allowed_extensions() -> Vec<String> {
    vec![
        // Word / 文字
        "doc", "docx", "wps", "wpt", "rtf", "odt", "dot", "dotx",
        // Excel / 表格
        "xls", "xlsx", "xlsm", "xlsb", "et", "ett", "csv", "tsv", "ods",
        // PPT / 演示
        "ppt", "pptx", "dps", "dpt", "pps", "ppsx", "odp",
        // PDF / 电子公文（含 CEB / OFD）
        "pdf", "ceb", "cebx", "ofd",
        // Visio / 流程图 / 思维导图
        "vsd", "vsdx", "vss", "vssx", "vst", "vstx", "vdx", "xmind", "mmap", "pos", "drawio",
        // 纯文本 / Markdown
        "txt", "md", "markdown",
        // 图片
        "png", "jpg", "jpeg", "gif", "bmp", "webp", "tif", "tiff", "svg", "heic", "heif", "ico",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

pub fn default_ignore_patterns() -> Vec<String> {
    vec![
        "~$*",
        ".~*",
        "*.tmp",
        "*.temp",
        "*.bak",
        "*.swp",
        "*.part",
        "*.crdownload",
        "*.lock",
        "*.db",
        "*.db-wal",
        "*.db-shm",
        "*.sqlite*",
        "*.log",
        ".DS_Store",
        "Thumbs.db",
        "desktop.ini",
        ".localized",
        ".wps*",
        ".wpssync_tmp_*",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

pub fn normalize_subfolder(input: &str) -> String {
    let cleaned: Vec<&str> = input
        .split(['/', '\\'])
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .collect();
    if cleaned.is_empty() {
        DEFAULT_SUBFOLDER.to_string()
    } else {
        cleaned.join("/")
    }
}

pub fn normalize_single_folder_name(input: &str, fallback: &str) -> String {
    let cleaned: String = input
        .trim()
        .replace(['/', '\\', ':'], "")
        .trim_matches('.')
        .to_string();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

pub fn normalize_extensions(raw: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in raw {
        for part in item.split([',', ';', ' ', '\t', '\n', '\r']) {
            let ext = part.trim().trim_start_matches('.').to_ascii_lowercase();
            if !ext.is_empty() && seen.insert(ext.clone()) {
                out.push(ext);
            }
        }
    }
    out
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            sync_enabled: true,
            sync_in_low_data_mode: true, // 默认开启：低数据模式下仍然保持同步
            launch_at_login: false,
            hide_dock_icon: false,
            theme: ThemeMode::System,
            notify_mode: NotifyMode::ErrorsAndWarnings,
            gdrive_mode: GDriveMode::LocalFolder,
            gdrive_local_root: String::new(),
            pairs: vec![FolderPair {
                id: "default".to_string(),
                name: "WPS 同步目录 / 本地文档".to_string(),
                local_wps_dir: String::new(),
                gdrive_subfolder: DEFAULT_SUBFOLDER.to_string(),
                enabled: true,
                sync_mode: PairSyncMode::SafeMirror,
                flatten_date_archive: true,
            }],
            google_api: GoogleApiConfig::default(),
            office_whitelist_enabled: true, // 默认开启：仅同步办公文档与图片，过滤缓存杂项
            allowed_extensions: default_allowed_extensions(),
            ignore_patterns: default_ignore_patterns(),
            max_file_size_mb: 0,
            delete_policy: DeletePolicy::Trash,
            bulk_delete_guard_enabled: true,
            bulk_delete_threshold: 15,
            bulk_delete_ratio_percent: 30,
            ai_pullback_enabled: false,
            ai_pullback_subfolder: DEFAULT_AI_PULLBACK.to_string(),
            proxy_url: String::new(),
            debounce_ms: 2500,
            reconcile_interval_sec: 120,
        }
    }
}

pub fn sanitize_config(mut cfg: AppConfig) -> AppConfig {
    cfg.gdrive_local_root = cfg.gdrive_local_root.trim().to_string();
    cfg.proxy_url = cfg.proxy_url.trim().to_string();
    cfg.google_api.client_id = cfg.google_api.client_id.trim().to_string();
    cfg.google_api.client_secret = cfg.google_api.client_secret.trim().to_string();
    cfg.google_api.refresh_token = cfg.google_api.refresh_token.trim().to_string();
    cfg.google_api.account_email = cfg.google_api.account_email.trim().to_string();
    cfg.debounce_ms = cfg.debounce_ms.clamp(500, 30_000);
    cfg.reconcile_interval_sec = cfg.reconcile_interval_sec.clamp(15, 3_600);
    cfg.bulk_delete_threshold = cfg.bulk_delete_threshold.clamp(2, 10_000);
    cfg.bulk_delete_ratio_percent = cfg.bulk_delete_ratio_percent.clamp(5, 100);
    cfg.ai_pullback_subfolder =
        normalize_single_folder_name(&cfg.ai_pullback_subfolder, DEFAULT_AI_PULLBACK);

    if cfg.pairs.is_empty() {
        cfg.pairs.push(FolderPair {
            id: "default".to_string(),
            name: "WPS 同步目录 / 本地文档".to_string(),
            local_wps_dir: String::new(),
            gdrive_subfolder: DEFAULT_SUBFOLDER.to_string(),
            enabled: true,
            sync_mode: PairSyncMode::SafeMirror,
            flatten_date_archive: true,
        });
    } else {
        for (i, pair) in cfg.pairs.iter_mut().enumerate() {
            if pair.id.trim().is_empty() {
                pair.id = format!("pair_{}", i + 1);
            }
            if pair.name.trim().is_empty() {
                pair.name = format!("同步任务 {}", i + 1);
            }
            pair.local_wps_dir = pair.local_wps_dir.trim().to_string();
            pair.gdrive_subfolder = normalize_subfolder(&pair.gdrive_subfolder);
        }
    }

    cfg.allowed_extensions = normalize_extensions(cfg.allowed_extensions);
    if cfg.allowed_extensions.is_empty() {
        cfg.allowed_extensions = default_allowed_extensions();
    }

    cfg.ignore_patterns = cfg
        .ignore_patterns
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if cfg.ignore_patterns.is_empty() {
        cfg.ignore_patterns = default_ignore_patterns();
    }

    cfg
}

pub struct ConfigStore {
    path: PathBuf,
    inner: RwLock<AppConfig>,
}

impl ConfigStore {
    pub fn new(config_dir: impl AsRef<Path>) -> Self {
        let dir = config_dir.as_ref();
        let _ = fs::create_dir_all(dir);
        let path = dir.join("config.v2.json");
        let loaded = Self::load_from_disk(&path);
        Self {
            path,
            inner: RwLock::new(loaded),
        }
    }

    fn load_from_disk(path: &Path) -> AppConfig {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<AppConfig>(&content) {
                return sanitize_config(parsed);
            }
        }
        AppConfig::default()
    }

    pub fn config_path(&self) -> &Path {
        &self.path
    }

    pub fn config_dir(&self) -> PathBuf {
        self.path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub fn get(&self) -> AppConfig {
        self.inner.read().unwrap().clone()
    }

    pub fn replace(&self, next: AppConfig) -> Result<AppConfig, String> {
        if next.sync_enabled {
            crate::bridge::validate(&next)?;
        }
        let clean = sanitize_config(next);
        if clean.sync_enabled {
            crate::bridge::validate(&clean)?;
        }
        {
            let mut guard = self.inner.write().unwrap();
            self.save(&clean)?;
            *guard = clean.clone();
        }
        Ok(clean)
    }

    pub fn update_with<F>(&self, f: F) -> Result<AppConfig, String>
    where
        F: FnOnce(&mut AppConfig),
    {
        let mut current = self.get();
        f(&mut current);
        self.replace(current)
    }

    pub fn export_json(&self, include_secrets: bool) -> Result<String, String> {
        let mut cfg = self.get();
        if !include_secrets {
            cfg.google_api.client_secret.clear();
            cfg.google_api.refresh_token.clear();
        }
        serde_json::to_string_pretty(&cfg).map_err(|e| format!("序列化配置失败: {e}"))
    }

    pub fn import_json(&self, raw: &str) -> Result<AppConfig, String> {
        let mut imported: AppConfig =
            serde_json::from_str(raw).map_err(|e| format!("配置文件格式无效: {e}"))?;
        let current = self.get();
        // Preserve existing OAuth secrets if imported JSON omitted them
        if imported.google_api.client_secret.trim().is_empty()
            && imported.google_api.client_id.trim() == current.google_api.client_id.trim()
        {
            imported.google_api.client_secret = current.google_api.client_secret;
        }
        if imported.google_api.refresh_token.trim().is_empty()
            && imported.google_api.client_id.trim() == current.google_api.client_id.trim()
        {
            imported.google_api.refresh_token = current.google_api.refresh_token;
        }
        self.replace(imported)
    }

    fn save(&self, cfg: &AppConfig) -> Result<(), String> {
        let json = serde_json::to_string_pretty(cfg).map_err(|e| format!("保存配置失败: {e}"))?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| format!("写入临时配置失败: {e}"))?;
        fs::rename(&tmp, &self.path).map_err(|e| format!("替换配置文件失败: {e}"))?;
        Ok(())
    }
}
