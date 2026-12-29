use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GDriveMode {
    LocalFolder,
    GoogleApi,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeletePolicy {
    Trash,
    Permanent,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NotifyMode {
    All,
    ErrorsAndWarnings,
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SyncStatusCode {
    Idle,
    Scanning,
    Syncing,
    Paused,
    PausedLowData,
    AwaitingDeleteConfirm,
    Offline,
    Unconfigured,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FolderPair {
    pub id: String,
    pub name: String,
    pub local_wps_dir: String,
    pub gdrive_subfolder: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GoogleApiConfig {
    pub client_id: String,
    pub client_secret: String,
    pub refresh_token: String,
    pub account_email: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub sync_enabled: bool,
    pub sync_in_low_data_mode: bool,
    pub launch_at_login: bool,
    pub hide_dock_icon: bool,
    pub theme: ThemeMode,
    pub notify_mode: NotifyMode,
    pub gdrive_mode: GDriveMode,
    pub gdrive_local_root: String,
    pub pairs: Vec<FolderPair>,
    pub google_api: GoogleApiConfig,
    pub ignore_patterns: Vec<String>,
    pub max_file_size_mb: u64,
    pub delete_policy: DeletePolicy,
    pub bulk_delete_guard_enabled: bool,
    pub bulk_delete_threshold: usize,
    pub bulk_delete_ratio_percent: u8,
    pub ai_pullback_enabled: bool,
    pub ai_pullback_subfolder: String,
    pub proxy_url: String,
    pub debounce_ms: u64,
    pub reconcile_interval_sec: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkStatus {
    pub online: bool,
    pub low_data_mode: bool,
    pub expensive: bool,
    pub source: String,
    pub checked_at: String,
}

impl Default for NetworkStatus {
    fn default() -> Self {
        Self {
            online: true,
            low_data_mode: false,
            expensive: false,
            source: "init".to_string(),
            checked_at: chrono::Utc::now().to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncProgress {
    pub phase: String,
    pub current_pair: String,
    pub current_file: String,
    pub completed_ops: usize,
    pub total_ops: usize,
    pub percent: u8,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub added_count: usize,
    pub updated_count: usize,
    pub deleted_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDeleteWarning {
    pub pair_id: String,
    pub pair_name: String,
    pub delete_count: usize,
    pub total_remote_files: usize,
    pub sample_paths: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncActivityItem {
    pub id: String,
    pub timestamp: String,
    pub pair_name: String,
    pub action: String, // added | updated | deleted | folder_created | folder_deleted | pullback | error
    pub relative_path: String,
    pub local_full_path: Option<String>,
    pub size_bytes: Option<u64>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncStats {
    pub tracked_files: usize,
    pub tracked_folders: usize,
    pub last_sync_at: Option<String>,
    pub last_sync_duration_ms: u64,
    pub last_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStateSnapshot {
    pub status: SyncStatusCode,
    pub status_message: String,
    pub last_error: Option<String>,
    pub progress: SyncProgress,
    pub stats: SyncStats,
    pub network: NetworkStatus,
    pub pending_delete: Option<PendingDeleteWarning>,
    pub activities: Vec<SyncActivityItem>,
    pub active_pair_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub timestamp: String,
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedPaths {
    pub wps_candidates: Vec<String>,
    pub gdrive_candidates: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub release_url: String,
    pub release_notes: String,
}
