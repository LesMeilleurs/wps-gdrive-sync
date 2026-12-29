import { contextBridge, ipcRenderer } from "electron";
import { AppConfig, LogEntry, NetworkStatus, SyncStateSnapshot } from "./types";

const api = {
  getAppInfo: (): Promise<{ version: string; platform: string; logFilePath: string }> =>
    ipcRenderer.invoke("app:info"),
  getConfig: (): Promise<AppConfig> => ipcRenderer.invoke("config:get"),
  updateConfig: (patch: Partial<AppConfig>): Promise<AppConfig> =>
    ipcRenderer.invoke("config:update", patch),
  getState: (): Promise<SyncStateSnapshot> => ipcRenderer.invoke("sync:state"),
  triggerSync: (): Promise<boolean> => ipcRenderer.invoke("sync:now"),
  refreshNetwork: (): Promise<NetworkStatus> => ipcRenderer.invoke("network:refresh"),
  detectPaths: (): Promise<{ wpsCandidates: string[]; gdriveCandidates: string[] }> =>
    ipcRenderer.invoke("paths:detect"),
  pickDirectory: (title: string): Promise<string | null> =>
    ipcRenderer.invoke("dialog:pickDir", title),
  importGoogleCredentials: (): Promise<{ clientId: string; clientSecret: string } | null> =>
    ipcRenderer.invoke("google:importCredentials"),
  authorizeGoogle: (clientId: string, clientSecret: string): Promise<{ ok: boolean; email?: string; error?: string }> =>
    ipcRenderer.invoke("google:authorize", { clientId, clientSecret }),
  disconnectGoogle: (): Promise<AppConfig> => ipcRenderer.invoke("google:disconnect"),
  openLocalFolder: (targetPath: string): Promise<void> =>
    ipcRenderer.invoke("shell:openPath", targetPath),
  getLogs: (limit?: number): Promise<LogEntry[]> => ipcRenderer.invoke("logs:get", limit),
  clearLogs: (): Promise<void> => ipcRenderer.invoke("logs:clear"),
  revealLogFile: (): Promise<void> => ipcRenderer.invoke("logs:reveal"),
  onStateChange: (cb: (state: SyncStateSnapshot) => void): (() => void) => {
    const listener = (_evt: Electron.IpcRendererEvent, state: SyncStateSnapshot) => cb(state);
    ipcRenderer.on("sync:stateUpdate", listener);
    return () => ipcRenderer.removeListener("sync:stateUpdate", listener);
  },
  onLogEntry: (cb: (entry: LogEntry) => void): (() => void) => {
    const listener = (_evt: Electron.IpcRendererEvent, entry: LogEntry) => cb(entry);
    ipcRenderer.on("logs:entry", listener);
    return () => ipcRenderer.removeListener("logs:entry", listener);
  },
  onNavigate: (cb: (tab: string) => void): (() => void) => {
    const listener = (_evt: Electron.IpcRendererEvent, tab: string) => cb(tab);
    ipcRenderer.on("ui:navigate", listener);
    return () => ipcRenderer.removeListener("ui:navigate", listener);
  },
};

contextBridge.exposeInMainWorld("wpsSync", api);
