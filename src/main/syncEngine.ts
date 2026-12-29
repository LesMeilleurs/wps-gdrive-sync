import crypto from "crypto";
import { EventEmitter } from "events";
import fs from "fs";
import path from "path";
import chokidar, { FSWatcher } from "chokidar";
import { ConfigStore } from "./config";
import { GoogleDriveApiAdapter } from "./gdriveApiAdapter";
import { LocalFolderDriveAdapter } from "./localDriveAdapter";
import { AppLogger } from "./logger";
import { NetworkDetector } from "./network";
import {
  AppConfig,
  DriveSyncAdapter,
  NetworkStatus,
  SyncActivityItem,
  SyncProgress,
  SyncStateSnapshot,
  SyncStatusCode,
} from "./types";

const MAX_ACTIVITIES = 120;

const IGNORED_EXACT = new Set([".DS_Store", "Thumbs.db", "desktop.ini", ".localized"]);

export function isIgnoredRelativePath(relPosix: string): boolean {
  if (!relPosix) return false;
  const parts = relPosix.split("/");
  for (const part of parts) {
    if (!part) continue;
    if (IGNORED_EXACT.has(part)) return true;
    if (
      part.startsWith("~$") ||
      part.startsWith(".~") ||
      part.startsWith(".wps") ||
      part.startsWith(".wpssync_tmp_")
    ) {
      return true;
    }
    const lower = part.toLowerCase();
    if (
      lower.endsWith(".tmp") ||
      lower.endsWith(".temp") ||
      lower.endsWith(".bak") ||
      lower.endsWith(".swp") ||
      lower.endsWith(".part") ||
      lower.endsWith(".crdownload") ||
      lower.endsWith(".lock")
    ) {
      return true;
    }
  }
  return false;
}

function createEmptyProgress(): SyncProgress {
  return {
    phase: "idle",
    currentFile: "",
    completedOps: 0,
    totalOps: 0,
    percent: 0,
    bytesTransferred: 0,
    totalBytes: 0,
    addedCount: 0,
    updatedCount: 0,
    deletedCount: 0,
  };
}

export class SyncEngine extends EventEmitter {
  private watcher: FSWatcher | null = null;
  private debounceTimer: NodeJS.Timeout | null = null;
  private reconcileTimer: NodeJS.Timeout | null = null;
  private currentAbort: AbortController | null = null;
  private running = false;
  private pendingResync = false;
  private destroyed = false;

  private status: SyncStatusCode = "unconfigured";
  private statusMessage = "请先配置本地 WPS 目录与 Google Drive 目标";
  private lastError: string | null = null;
  private progress: SyncProgress = createEmptyProgress();
  private activities: SyncActivityItem[] = [];
  private network: NetworkStatus = {
    online: true,
    lowDataMode: false,
    expensive: false,
    source: "init",
    checkedAt: new Date().toISOString(),
  };
  private stats = {
    trackedFiles: 0,
    trackedFolders: 0,
    lastSyncAt: null as string | null,
    lastSyncDurationMs: 0,
    lastSummary: "尚未执行同步",
  };

  constructor(
    private readonly configStore: ConfigStore,
    private readonly logger: AppLogger,
    private readonly networkDetector: NetworkDetector,
    private readonly customAdapterFactory?: (cfg: AppConfig) => DriveSyncAdapter | null
  ) {
    super();
  }

  public getTargetDisplayPath(cfg: AppConfig = this.configStore.get()): string {
    if (cfg.gdriveMode === "google_api") {
      const acct = cfg.googleApi.accountEmail ? ` (${cfg.googleApi.accountEmail})` : "";
      return `Google Drive${acct} / ${cfg.gdriveSubfolder}`;
    }
    if (!cfg.gdriveLocalRoot) {
      return `Google Drive / ${cfg.gdriveSubfolder}（未选择根目录）`;
    }
    return path.join(cfg.gdriveLocalRoot, ...cfg.gdriveSubfolder.split("/").filter(Boolean));
  }

  public getSnapshot(): SyncStateSnapshot {
    return {
      status: this.status,
      statusMessage: this.statusMessage,
      lastError: this.lastError,
      progress: { ...this.progress },
      stats: { ...this.stats },
      network: { ...this.network },
      activities: this.activities.slice(0, 60),
      targetDisplayPath: this.getTargetDisplayPath(),
    };
  }

  private emitState(): void {
    this.emit("state", this.getSnapshot());
  }

  private pushActivity(item: Omit<SyncActivityItem, "id" | "timestamp">): void {
    const entry: SyncActivityItem = {
      id: crypto.randomBytes(6).toString("hex"),
      timestamp: new Date().toISOString(),
      ...item,
    };
    this.activities.unshift(entry);
    if (this.activities.length > MAX_ACTIVITIES) {
      this.activities.length = MAX_ACTIVITIES;
    }
    this.emitState();
  }

  private isConfigured(cfg: AppConfig): { ok: boolean; reason?: string } {
    if (!cfg.localWpsDir) {
      return { ok: false, reason: "请选择本地 WPS 同步目录" };
    }
    if (!fs.existsSync(cfg.localWpsDir)) {
      return { ok: false, reason: `本地 WPS 目录不存在：${cfg.localWpsDir}` };
    }
    if (cfg.gdriveMode === "local_folder") {
      if (!cfg.gdriveLocalRoot) {
        return { ok: false, reason: "请选择 Google Drive 桌面端根目录，或切换至 API 直连模式" };
      }
      if (!fs.existsSync(cfg.gdriveLocalRoot)) {
        return { ok: false, reason: `Google Drive 根目录不可访问：${cfg.gdriveLocalRoot}` };
      }
    } else {
      if (!cfg.googleApi.clientId || !cfg.googleApi.clientSecret || !cfg.googleApi.refreshToken) {
        return { ok: false, reason: "请在设置中完成 Google Drive API 账号授权" };
      }
    }
    return { ok: true };
  }

  private createAdapter(cfg: AppConfig): DriveSyncAdapter | null {
    if (this.customAdapterFactory) {
      return this.customAdapterFactory(cfg);
    }
    if (cfg.gdriveMode === "google_api") {
      return new GoogleDriveApiAdapter(cfg.googleApi, cfg.gdriveSubfolder, this.logger);
    }
    return new LocalFolderDriveAdapter(cfg.gdriveLocalRoot, cfg.gdriveSubfolder, this.logger);
  }

  public async start(): Promise<void> {
    this.destroyed = false;
    await this.reloadConfiguration(true);
  }

  public async stop(): Promise<void> {
    this.destroyed = true;
    this.clearTimers();
    await this.stopWatcher();
    if (this.currentAbort) {
      this.currentAbort.abort();
    }
  }

  private clearTimers(): void {
    if (this.debounceTimer) {
      clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }
    if (this.reconcileTimer) {
      clearInterval(this.reconcileTimer);
      this.reconcileTimer = null;
    }
  }

  private async stopWatcher(): Promise<void> {
    if (this.watcher) {
      try {
        await this.watcher.close();
      } catch {
        // Ignore close errors
      }
      this.watcher = null;
    }
  }

  public async reloadConfiguration(runInitialSync = true): Promise<void> {
    this.clearTimers();
    await this.stopWatcher();

    const cfg = this.configStore.get();
    this.network = await this.networkDetector.getStatus(true);

    if (!cfg.syncEnabled) {
      if (this.currentAbort) this.currentAbort.abort();
      this.status = "paused";
      this.statusMessage = "同步已关闭（可在设置或托盘重新开启）";
      this.progress = createEmptyProgress();
      this.logger.info("同步开关已关闭，暂停实时监听与同步。");
      this.emitState();
      return;
    }

    const check = this.isConfigured(cfg);
    if (!check.ok) {
      this.status = "unconfigured";
      this.statusMessage = check.reason || "请先完成同步路径配置";
      this.progress = createEmptyProgress();
      this.emitState();
      return;
    }

    this.setupWatcher(cfg);
    this.reconcileTimer = setInterval(() => {
      if (!this.destroyed) {
        void this.syncNow("periodic_reconcile");
      }
    }, cfg.reconcileIntervalSec * 1000);

    if (runInitialSync) {
      await this.syncNow("startup");
    } else {
      this.status = "idle";
      this.statusMessage = "实时监听运行中";
      this.emitState();
    }
  }

  private setupWatcher(cfg: AppConfig): void {
    this.logger.info(`启动目录实时监听：${cfg.localWpsDir}`);
    this.watcher = chokidar.watch(cfg.localWpsDir, {
      ignoreInitial: true,
      persistent: true,
      awaitWriteFinish: {
        stabilityThreshold: 800,
        pollInterval: 200,
      },
      ignored: (targetPath: string) => {
        const rel = path.relative(cfg.localWpsDir, targetPath).split(path.sep).join("/");
        return rel ? isIgnoredRelativePath(rel) : false;
      },
    });

    const schedule = (eventName: string, changedPath: string) => {
      const rel = path.relative(cfg.localWpsDir, changedPath).split(path.sep).join("/");
      if (rel && isIgnoredRelativePath(rel)) return;
      this.logger.debug(`监听到变化 [${eventName}]: ${rel || changedPath}`);
      if (this.debounceTimer) {
        clearTimeout(this.debounceTimer);
      }
      this.debounceTimer = setTimeout(() => {
        this.debounceTimer = null;
        void this.syncNow(`fs:${eventName}`);
      }, cfg.debounceMs);
    };

    this.watcher
      .on("add", (p) => schedule("add", p))
      .on("change", (p) => schedule("change", p))
      .on("unlink", (p) => schedule("unlink", p))
      .on("addDir", (p) => schedule("addDir", p))
      .on("unlinkDir", (p) => schedule("unlinkDir", p))
      .on("error", (err) => {
        this.logger.error(`文件监听异常：${err instanceof Error ? err.message : String(err)}`);
      });
  }

  public async refreshNetworkStatus(): Promise<NetworkStatus> {
    this.network = await this.networkDetector.getStatus(true);
    this.emitState();
    return this.network;
  }

  public async syncNow(reason = "manual"): Promise<boolean> {
    const cfg = this.configStore.get();
    if (!cfg.syncEnabled) {
      this.status = "paused";
      this.statusMessage = "同步已暂停";
      this.emitState();
      return false;
    }

    const check = this.isConfigured(cfg);
    if (!check.ok) {
      this.status = "unconfigured";
      this.statusMessage = check.reason || "请先完成目录配置";
      this.emitState();
      return false;
    }

    // Check network / Low Data Mode
    this.network = await this.networkDetector.getStatus(reason === "manual" || reason === "startup");
    if (!this.network.online && cfg.gdriveMode === "google_api") {
      this.status = "offline";
      this.statusMessage = "当前无网络连接，恢复联网后将自动同步";
      this.logger.warn("检测到离线状态，跳过本次云端 API 同步。");
      this.emitState();
      return false;
    }

    if (this.network.lowDataMode && !cfg.syncInLowDataMode) {
      this.status = "paused_low_data";
      this.statusMessage = "当前处于低数据/按流量计费模式，已按设置暂停同步";
      this.logger.info("检测到低数据模式且未开启低数据同步开关，已暂停本次同步。");
      this.emitState();
      return false;
    }

    if (this.running) {
      this.pendingResync = true;
      return true;
    }

    const adapter = this.createAdapter(cfg);
    if (!adapter) {
      return false;
    }

    this.running = true;
    this.pendingResync = false;
    this.lastError = null;
    this.currentAbort = new AbortController();
    const startedAt = Date.now();

    this.status = "scanning";
    this.statusMessage = "正在扫描文件差异...";
    this.progress = {
      ...createEmptyProgress(),
      phase: "scanning",
      currentFile: "正在比对 WPS 与 Google Drive 目录结构...",
    };
    this.emitState();

    this.logger.info(
      `开始镜像同步 [${reason}] (${adapter.name})：${cfg.localWpsDir} -> ${this.getTargetDisplayPath(cfg)}`
    );

    try {
      const result = await adapter.syncMirror(
        cfg.localWpsDir,
        isIgnoredRelativePath,
        {
          onProgress: (patch) => {
            this.progress = { ...this.progress, ...patch };
            if (patch.phase === "uploading" || patch.phase === "deleting") {
              this.status = "syncing";
              this.statusMessage =
                patch.phase === "deleting"
                  ? `正在同步删除 (${this.progress.completedOps}/${this.progress.totalOps})`
                  : `正在同步文件 (${this.progress.completedOps}/${this.progress.totalOps})`;
            }
            this.emitState();
          },
          onActivity: (item) => {
            this.pushActivity(item);
          },
        },
        this.currentAbort.signal
      );

      const durationMs = Date.now() - startedAt;
      const totalChanges =
        result.added +
        result.updated +
        result.deleted +
        result.foldersCreated +
        result.foldersDeleted;

      const summary =
        totalChanges === 0
          ? `已是最新（共 ${result.trackedFiles} 个文件，${result.trackedFolders} 个目录）`
          : `新增 ${result.added}，更新 ${result.updated}，删除 ${result.deleted}，目录变更 ${result.foldersCreated + result.foldersDeleted}`;

      this.stats = {
        trackedFiles: result.trackedFiles,
        trackedFolders: result.trackedFolders,
        lastSyncAt: new Date().toISOString(),
        lastSyncDurationMs: durationMs,
        lastSummary: summary,
      };

      this.status = "idle";
      this.statusMessage =
        this.network.lowDataMode && cfg.syncInLowDataMode
          ? `已同步（低数据模式下保持同步）· ${summary}`
          : `已同步 · ${summary}`;
      this.progress = {
        ...createEmptyProgress(),
        percent: 100,
        addedCount: result.added,
        updatedCount: result.updated,
        deletedCount: result.deleted,
      };
      this.logger.info(`同步完成 (${durationMs}ms)：${summary}`);
      this.emitState();
      return true;
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      this.lastError = msg;
      this.status = cfg.syncEnabled ? "error" : "paused";
      this.statusMessage = cfg.syncEnabled ? `同步失败：${msg}` : "同步已暂停";
      this.logger.error(`同步失败：${msg}`);
      this.pushActivity({
        action: "error",
        relativePath: "",
        message: msg,
      });
      this.emitState();
      return false;
    } finally {
      this.running = false;
      this.currentAbort = null;
      if (this.pendingResync && !this.destroyed && this.configStore.get().syncEnabled) {
        this.pendingResync = false;
        setTimeout(() => void this.syncNow("queued_change"), 300);
      }
    }
  }
}
