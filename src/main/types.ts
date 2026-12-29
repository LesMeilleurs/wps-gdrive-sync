export type GDriveMode = "local_folder" | "google_api";

export type SyncStatusCode =
  | "idle"
  | "scanning"
  | "syncing"
  | "paused"
  | "paused_low_data"
  | "offline"
  | "unconfigured"
  | "error";

export interface GoogleApiConfig {
  clientId: string;
  clientSecret: string;
  refreshToken: string;
  accountEmail: string;
}

export interface AppConfig {
  syncEnabled: boolean;
  syncInLowDataMode: boolean;
  launchAtLogin: boolean;
  localWpsDir: string;
  gdriveMode: GDriveMode;
  gdriveLocalRoot: string;
  gdriveSubfolder: string;
  googleApi: GoogleApiConfig;
  debounceMs: number;
  reconcileIntervalSec: number;
}

export interface NetworkStatus {
  online: boolean;
  lowDataMode: boolean;
  expensive: boolean;
  source: string;
  checkedAt: string;
}

export interface SyncProgress {
  phase: "idle" | "scanning" | "uploading" | "deleting" | "finalizing";
  currentFile: string;
  completedOps: number;
  totalOps: number;
  percent: number;
  bytesTransferred: number;
  totalBytes: number;
  addedCount: number;
  updatedCount: number;
  deletedCount: number;
}

export interface SyncActivityItem {
  id: string;
  timestamp: string;
  action: "added" | "updated" | "deleted" | "folder_created" | "folder_deleted" | "error";
  relativePath: string;
  sizeBytes?: number;
  message?: string;
}

export interface SyncStats {
  trackedFiles: number;
  trackedFolders: number;
  lastSyncAt: string | null;
  lastSyncDurationMs: number;
  lastSummary: string;
}

export interface SyncStateSnapshot {
  status: SyncStatusCode;
  statusMessage: string;
  lastError: string | null;
  progress: SyncProgress;
  stats: SyncStats;
  network: NetworkStatus;
  activities: SyncActivityItem[];
  targetDisplayPath: string;
}

export interface LogEntry {
  timestamp: string;
  level: "INFO" | "WARN" | "ERROR" | "DEBUG";
  message: string;
}

export interface SyncRunResult {
  added: number;
  updated: number;
  deleted: number;
  foldersCreated: number;
  foldersDeleted: number;
  trackedFiles: number;
  trackedFolders: number;
  bytesTransferred: number;
}

export interface SyncAdapterCallbacks {
  onProgress: (patch: Partial<SyncProgress>) => void;
  onActivity: (item: Omit<SyncActivityItem, "id" | "timestamp">) => void;
}

export interface DriveSyncAdapter {
  readonly name: string;
  syncMirror(
    localRoot: string,
    isIgnored: (relPosix: string) => boolean,
    callbacks: SyncAdapterCallbacks,
    signal: AbortSignal
  ): Promise<SyncRunResult>;
}
