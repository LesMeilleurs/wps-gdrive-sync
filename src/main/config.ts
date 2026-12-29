import fs from "fs";
import path from "path";
import { AppConfig } from "./types";

export const DEFAULT_SUBFOLDER = "WPS Docs";

export function normalizeSubfolder(input: string): string {
  const cleaned = (input || "")
    .replace(/\\/g, "/")
    .split("/")
    .map((seg) => seg.trim())
    .filter((seg) => seg.length > 0 && seg !== "." && seg !== "..");
  return cleaned.length > 0 ? cleaned.join("/") : DEFAULT_SUBFOLDER;
}

export function createDefaultConfig(): AppConfig {
  return {
    syncEnabled: true,
    syncInLowDataMode: true, // 默认开启：低数据模式下仍然保持同步
    launchAtLogin: false,
    localWpsDir: "",
    gdriveMode: "local_folder",
    gdriveLocalRoot: "",
    gdriveSubfolder: DEFAULT_SUBFOLDER,
    googleApi: {
      clientId: "",
      clientSecret: "",
      refreshToken: "",
      accountEmail: "",
    },
    debounceMs: 2500,
    reconcileIntervalSec: 120,
  };
}

export class ConfigStore {
  public readonly configPath: string;
  private config: AppConfig;

  constructor(configDir: string) {
    fs.mkdirSync(configDir, { recursive: true });
    this.configPath = path.join(configDir, "config.json");
    this.config = this.load();
  }

  private load(): AppConfig {
    const defaults = createDefaultConfig();
    try {
      if (!fs.existsSync(this.configPath)) {
        return defaults;
      }
      const raw = JSON.parse(fs.readFileSync(this.configPath, "utf-8"));
      return this.mergeAndSanitize(defaults, raw);
    } catch {
      return defaults;
    }
  }

  private mergeAndSanitize(base: AppConfig, patch: Partial<AppConfig>): AppConfig {
    const merged: AppConfig = {
      ...base,
      ...patch,
      googleApi: {
        ...base.googleApi,
        ...(patch.googleApi || {}),
      },
    };
    merged.syncEnabled = Boolean(merged.syncEnabled);
    merged.syncInLowDataMode = Boolean(merged.syncInLowDataMode);
    merged.launchAtLogin = Boolean(merged.launchAtLogin);
    merged.localWpsDir = typeof merged.localWpsDir === "string" ? merged.localWpsDir.trim() : "";
    merged.gdriveMode = merged.gdriveMode === "google_api" ? "google_api" : "local_folder";
    merged.gdriveLocalRoot =
      typeof merged.gdriveLocalRoot === "string" ? merged.gdriveLocalRoot.trim() : "";
    merged.gdriveSubfolder = normalizeSubfolder(merged.gdriveSubfolder);
    merged.debounceMs = Math.max(500, Math.min(30000, Number(merged.debounceMs) || 2500));
    merged.reconcileIntervalSec = Math.max(
      15,
      Math.min(3600, Number(merged.reconcileIntervalSec) || 120)
    );
    return merged;
  }

  public get(): AppConfig {
    return {
      ...this.config,
      googleApi: { ...this.config.googleApi },
    };
  }

  public update(patch: Partial<AppConfig>): AppConfig {
    this.config = this.mergeAndSanitize(this.config, patch);
    this.save();
    return this.get();
  }

  private save(): void {
    const tmp = `${this.configPath}.tmp`;
    fs.writeFileSync(tmp, JSON.stringify(this.config, null, 2), "utf-8");
    fs.renameSync(tmp, this.configPath);
  }
}
