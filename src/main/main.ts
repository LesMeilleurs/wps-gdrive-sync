import {
  app,
  BrowserWindow,
  dialog,
  ipcMain,
  Menu,
  nativeImage,
  shell,
  Tray,
} from "electron";
import fs from "fs";
import path from "path";
import { ConfigStore } from "./config";
import { runGoogleOAuthLoopback } from "./gdriveApiAdapter";
import { AppLogger } from "./logger";
import { NetworkDetector } from "./network";
import { detectLocalPaths } from "./pathDetector";
import { SyncEngine } from "./syncEngine";
import { AppConfig, LogEntry, SyncStateSnapshot } from "./types";

let mainWindow: BrowserWindow | null = null;
let tray: Tray | null = null;
let isQuitting = false;

let configStore: ConfigStore;
let logger: AppLogger;
let networkDetector: NetworkDetector;
let syncEngine: SyncEngine;

function getAssetPath(fileName: string): string {
  const candidates = [
    path.join(__dirname, "..", "assets", fileName),
    path.join(app.getAppPath(), "dist", "assets", fileName),
    path.join(process.cwd(), "build", fileName),
  ];
  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }
  return candidates[0];
}

function getTrayIcon(status: SyncStateSnapshot["status"]) {
  if (process.platform === "darwin") {
    const img = nativeImage.createFromPath(getAssetPath("trayTemplate.png"));
    img.setTemplateImage(true);
    return img;
  }
  let file = "tray-win.png";
  if (status === "syncing" || status === "scanning") file = "tray-syncing.png";
  else if (status === "paused" || status === "paused_low_data") file = "tray-paused.png";
  else if (status === "error") file = "tray-error.png";
  return nativeImage.createFromPath(getAssetPath(file));
}

function applyAutoLaunch(enabled: boolean): void {
  try {
    app.setLoginItemSettings({
      openAtLogin: enabled,
      openAsHidden: true,
      args: ["--hidden"],
    });
    logger.info(`开机自启动已设置为：${enabled ? "开启" : "关闭"}`);
  } catch (err) {
    logger.warn(`设置开机自启动失败：${err instanceof Error ? err.message : String(err)}`);
  }
}

function showMainWindow(tab?: string): void {
  if (!mainWindow || mainWindow.isDestroyed()) {
    createMainWindow();
  }
  if (!mainWindow) return;

  if (mainWindow.isMinimized()) {
    mainWindow.restore();
  }
  mainWindow.show();
  mainWindow.focus();

  if (tab) {
    mainWindow.webContents.send("ui:navigate", tab);
  }
}

function createMainWindow(): void {
  const iconPath = getAssetPath("icon.png");
  mainWindow = new BrowserWindow({
    width: 820,
    height: 620,
    minWidth: 680,
    minHeight: 520,
    show: false,
    title: "WPS Drive Sync",
    icon: fs.existsSync(iconPath) ? iconPath : undefined,
    titleBarStyle: process.platform === "darwin" ? "hiddenInset" : "default",
    backgroundColor: "#f5f7fb",
    webPreferences: {
      preload: path.join(__dirname, "preload.js"),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: false,
    },
  });

  const htmlPath = path.join(__dirname, "..", "renderer", "index.html");
  void mainWindow.loadFile(htmlPath);

  mainWindow.on("close", (event) => {
    if (!isQuitting) {
      event.preventDefault();
      mainWindow?.hide();
    }
  });

  mainWindow.on("closed", () => {
    mainWindow = null;
  });
}

function updateTrayVisuals(snapshot: SyncStateSnapshot): void {
  if (!tray) return;

  const cfg = configStore.get();
  tray.setImage(getTrayIcon(snapshot.status));

  let tooltip = "WPS Drive Sync";
  let statusLine = snapshot.statusMessage;
  if (snapshot.status === "syncing") {
    tooltip = `WPS Drive Sync — 同步中 (${snapshot.progress.percent}%)`;
  } else if (snapshot.status === "scanning") {
    tooltip = "WPS Drive Sync — 正在扫描变更...";
  } else if (snapshot.status === "paused") {
    tooltip = "WPS Drive Sync — 同步已暂停";
  } else if (snapshot.status === "paused_low_data") {
    tooltip = "WPS Drive Sync — 低数据模式已暂停";
  } else if (snapshot.status === "error") {
    tooltip = "WPS Drive Sync — 同步出错";
  } else if (snapshot.status === "idle") {
    tooltip = "WPS Drive Sync — 已同步";
  }

  tray.setToolTip(tooltip);

  if (process.platform === "darwin") {
    if (snapshot.status === "syncing") {
      tray.setTitle(` ${snapshot.progress.percent}%`);
    } else if (snapshot.status === "scanning") {
      tray.setTitle(" …");
    } else {
      tray.setTitle("");
    }
  }

  const menu = Menu.buildFromTemplate([
    {
      label: statusLine.length > 42 ? `${statusLine.slice(0, 42)}…` : statusLine,
      enabled: false,
    },
    { type: "separator" },
    {
      label: "打开主界面（查看进度与详情）",
      click: () => showMainWindow("overview"),
    },
    {
      label: "立即同步",
      enabled: cfg.syncEnabled && snapshot.status !== "syncing",
      click: () => void syncEngine.syncNow("tray_manual"),
    },
    {
      label: "开启实时同步",
      type: "checkbox",
      checked: cfg.syncEnabled,
      click: (item) => {
        configStore.update({ syncEnabled: item.checked });
        void syncEngine.reloadConfiguration(item.checked);
      },
    },
    { type: "separator" },
    {
      label: "设置...",
      click: () => showMainWindow("settings"),
    },
    {
      label: "查看同步日志",
      click: () => showMainWindow("logs"),
    },
    { type: "separator" },
    {
      label: "退出 WPS Drive Sync",
      click: () => {
        isQuitting = true;
        app.quit();
      },
    },
  ]);

  tray.setContextMenu(menu);
}

function createTray(): void {
  tray = new Tray(getTrayIcon("idle"));
  tray.setToolTip("WPS Drive Sync");

  // Click tray icon -> open / toggle main GUI showing progress & details
  tray.on("click", () => {
    if (mainWindow && mainWindow.isVisible() && mainWindow.isFocused()) {
      mainWindow.hide();
    } else {
      showMainWindow("overview");
    }
  });

  tray.on("double-click", () => {
    showMainWindow("overview");
  });

  updateTrayVisuals(syncEngine.getSnapshot());
}

function registerIpcHandlers(): void {
  ipcMain.handle("app:info", () => ({
    version: app.getVersion(),
    platform: process.platform,
    logFilePath: logger.logFilePath,
  }));

  ipcMain.handle("config:get", () => configStore.get());

  ipcMain.handle("config:update", async (_evt, patch: Partial<AppConfig>) => {
    const prev = configStore.get();
    const updated = configStore.update(patch);

    if (patch.launchAtLogin !== undefined && patch.launchAtLogin !== prev.launchAtLogin) {
      applyAutoLaunch(updated.launchAtLogin);
    }

    const syncRelevantChanged =
      patch.syncEnabled !== undefined ||
      patch.syncInLowDataMode !== undefined ||
      patch.localWpsDir !== undefined ||
      patch.gdriveMode !== undefined ||
      patch.gdriveLocalRoot !== undefined ||
      patch.gdriveSubfolder !== undefined ||
      patch.googleApi !== undefined ||
      patch.debounceMs !== undefined ||
      patch.reconcileIntervalSec !== undefined;

    if (syncRelevantChanged) {
      logger.info(
        `配置已更新：syncEnabled=${updated.syncEnabled}, syncInLowDataMode=${updated.syncInLowDataMode}, subfolder="${updated.gdriveSubfolder}", mode=${updated.gdriveMode}`
      );
      await syncEngine.reloadConfiguration(updated.syncEnabled);
    }
    updateTrayVisuals(syncEngine.getSnapshot());
    return updated;
  });

  ipcMain.handle("sync:state", () => syncEngine.getSnapshot());

  ipcMain.handle("sync:now", () => syncEngine.syncNow("ui_manual"));

  ipcMain.handle("network:refresh", () => syncEngine.refreshNetworkStatus());

  ipcMain.handle("paths:detect", () => detectLocalPaths(process.platform));

  ipcMain.handle("dialog:pickDir", async (_evt, title: string) => {
    const res = await dialog.showOpenDialog(mainWindow || undefined!, {
      title: title || "选择文件夹",
      properties: ["openDirectory", "createDirectory"],
    });
    if (res.canceled || res.filePaths.length === 0) return null;
    return res.filePaths[0];
  });

  ipcMain.handle("google:importCredentials", async () => {
    const res = await dialog.showOpenDialog(mainWindow || undefined!, {
      title: "选择 Google Cloud OAuth credentials.json",
      filters: [{ name: "JSON", extensions: ["json"] }],
      properties: ["openFile"],
    });
    if (res.canceled || res.filePaths.length === 0) return null;
    try {
      const parsed = JSON.parse(fs.readFileSync(res.filePaths[0], "utf-8"));
      const block = parsed.installed || parsed.web || parsed;
      if (!block.client_id || !block.client_secret) {
        throw new Error("JSON 文件中未找到 client_id 或 client_secret");
      }
      return {
        clientId: String(block.client_id),
        clientSecret: String(block.client_secret),
      };
    } catch (err) {
      throw new Error(`解析凭据文件失败：${err instanceof Error ? err.message : String(err)}`);
    }
  });

  ipcMain.handle(
    "google:authorize",
    async (_evt, payload: { clientId: string; clientSecret: string }) => {
      try {
        logger.info("发起 Google Drive OAuth 2.0 浏览器授权...");
        const auth = await runGoogleOAuthLoopback(
          payload.clientId,
          payload.clientSecret,
          async (url) => {
            await shell.openExternal(url);
          }
        );
        const cfg = configStore.get();
        configStore.update({
          gdriveMode: "google_api",
          googleApi: {
            ...cfg.googleApi,
            clientId: payload.clientId.trim(),
            clientSecret: payload.clientSecret.trim(),
            refreshToken: auth.refreshToken,
            accountEmail: auth.accountEmail,
          },
        });
        logger.info(`Google Drive API 授权成功：${auth.accountEmail || "已连接"}`);
        await syncEngine.reloadConfiguration(true);
        return { ok: true, email: auth.accountEmail };
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        logger.error(`Google 授权失败：${message}`);
        return { ok: false, error: message };
      }
    }
  );

  ipcMain.handle("google:disconnect", async () => {
    const cfg = configStore.get();
    const updated = configStore.update({
      googleApi: {
        ...cfg.googleApi,
        refreshToken: "",
        accountEmail: "",
      },
    });
    logger.info("已断开 Google Drive API 账号授权。");
    await syncEngine.reloadConfiguration(false);
    return updated;
  });

  ipcMain.handle("shell:openPath", async (_evt, targetPath: string) => {
    if (targetPath && fs.existsSync(targetPath)) {
      await shell.openPath(targetPath);
    }
  });

  ipcMain.handle("logs:get", (_evt, limit = 400) => logger.getEntries(limit));

  ipcMain.handle("logs:clear", () => {
    logger.clear();
    logger.info("日志已清空。");
  });

  ipcMain.handle("logs:reveal", () => {
    if (fs.existsSync(logger.logFilePath)) {
      shell.showItemInFolder(logger.logFilePath);
    }
  });
}

// Single-instance lock
const gotLock = app.requestSingleInstanceLock();
if (!gotLock) {
  app.quit();
} else {
  app.on("second-instance", () => {
    showMainWindow("overview");
  });

  app.whenReady().then(async () => {
    const userDataDir = app.getPath("userData");
    configStore = new ConfigStore(userDataDir);
    logger = new AppLogger(path.join(userDataDir, "logs"));
    networkDetector = new NetworkDetector({
      resourcesPath: process.resourcesPath,
    });

    // Auto-fill detected paths on first run if empty
    const initialCfg = configStore.get();
    if (!initialCfg.localWpsDir || !initialCfg.gdriveLocalRoot) {
      const detected = detectLocalPaths(process.platform);
      const patch: Partial<AppConfig> = {};
      if (!initialCfg.localWpsDir && detected.wpsCandidates.length > 0) {
        patch.localWpsDir = detected.wpsCandidates[0];
      }
      if (!initialCfg.gdriveLocalRoot && detected.gdriveCandidates.length > 0) {
        patch.gdriveLocalRoot = detected.gdriveCandidates[0];
      }
      if (Object.keys(patch).length > 0) {
        configStore.update(patch);
        logger.info(`首次启动自动识别路径：${JSON.stringify(patch)}`);
      }
    }

    // Sync login item setting
    if (app.isPackaged) {
      applyAutoLaunch(configStore.get().launchAtLogin);
    }

    syncEngine = new SyncEngine(configStore, logger, networkDetector);

    syncEngine.on("state", (snapshot: SyncStateSnapshot) => {
      updateTrayVisuals(snapshot);
      if (mainWindow && !mainWindow.isDestroyed()) {
        mainWindow.webContents.send("sync:stateUpdate", snapshot);
      }
    });

    logger.on("entry", (entry: LogEntry) => {
      if (mainWindow && !mainWindow.isDestroyed()) {
        mainWindow.webContents.send("logs:entry", entry);
      }
    });

    registerIpcHandlers();
    createMainWindow();
    createTray();

    const launchedHidden =
      process.argv.includes("--hidden") ||
      (process.platform === "darwin" && app.getLoginItemSettings().wasOpenedAsHidden);

    if (!launchedHidden && mainWindow) {
      mainWindow.once("ready-to-show", () => {
        mainWindow?.show();
      });
    }

    logger.info(`WPS Drive Sync v${app.getVersion()} 已启动 (${process.platform}/${process.arch})`);
    await syncEngine.start();
  });

  app.on("activate", () => {
    showMainWindow("overview");
  });

  app.on("before-quit", async () => {
    isQuitting = true;
    if (syncEngine) {
      await syncEngine.stop();
    }
  });

  app.on("window-all-closed", () => {
    // Keep alive in system tray on both macOS and Windows
  });
}
