import { execFile } from "child_process";
import fs from "fs";
import path from "path";
import { NetworkStatus } from "./types";

function execFileAsync(
  file: string,
  args: string[],
  timeoutMs = 3000
): Promise<{ stdout: string; stderr: string }> {
  return new Promise((resolve, reject) => {
    execFile(file, args, { timeout: timeoutMs, windowsHide: true }, (err, stdout, stderr) => {
      if (err) {
        reject(err);
      } else {
        resolve({ stdout: stdout.toString(), stderr: stderr.toString() });
      }
    });
  });
}

export interface NetworkDetectorOptions {
  resourcesPath?: string;
  cacheTtlMs?: number;
  platform?: NodeJS.Platform;
}

export class NetworkDetector {
  private readonly resourcesPath: string;
  private readonly cacheTtlMs: number;
  private readonly platform: NodeJS.Platform;
  private cached: { status: NetworkStatus; expiresAt: number } | null = null;

  constructor(opts: NetworkDetectorOptions = {}) {
    this.resourcesPath = opts.resourcesPath || "";
    this.cacheTtlMs = opts.cacheTtlMs ?? 15000;
    this.platform = opts.platform || process.platform;
  }

  public async getStatus(forceRefresh = false): Promise<NetworkStatus> {
    const now = Date.now();
    if (!forceRefresh && this.cached && now < this.cached.expiresAt) {
      return this.cached.status;
    }

    let status: NetworkStatus;
    if (this.platform === "darwin") {
      status = await this.checkMacOS();
    } else if (this.platform === "win32") {
      status = await this.checkWindows();
    } else {
      status = {
        online: true,
        lowDataMode: false,
        expensive: false,
        source: "linux-default",
        checkedAt: new Date().toISOString(),
      };
    }

    this.cached = {
      status,
      expiresAt: now + this.cacheTtlMs,
    };
    return status;
  }

  private resolveMacHelperPath(): string | null {
    const candidates = [
      this.resourcesPath ? path.join(this.resourcesPath, "macos", "check_low_data") : "",
      path.resolve(__dirname, "../../build/macos/check_low_data"),
      path.resolve(process.cwd(), "build/macos/check_low_data"),
    ].filter(Boolean);

    for (const candidate of candidates) {
      if (fs.existsSync(candidate)) {
        return candidate;
      }
    }
    return null;
  }

  private async checkMacOS(): Promise<NetworkStatus> {
    const checkedAt = new Date().toISOString();
    const helper = this.resolveMacHelperPath();
    if (helper) {
      try {
        const { stdout } = await execFileAsync(helper, [], 3000);
        const parsed = JSON.parse(stdout.trim());
        return {
          online: Boolean(parsed.online),
          lowDataMode: Boolean(parsed.lowDataMode || parsed.expensive),
          expensive: Boolean(parsed.expensive),
          source: "macOS Network.framework",
          checkedAt,
        };
      } catch {
        // Fallback below
      }
    }

    return {
      online: true,
      lowDataMode: false,
      expensive: false,
      source: "macOS fallback",
      checkedAt,
    };
  }

  private async checkWindows(): Promise<NetworkStatus> {
    const checkedAt = new Date().toISOString();
    const psScript = [
      "$ErrorActionPreference='Stop'",
      "Add-Type -AssemblyName System.Runtime.WindowsRuntime | Out-Null",
      "$null = [Windows.Networking.Connectivity.NetworkInformation,Windows.Networking.Connectivity,ContentType=WindowsRuntime]",
      "$profile = [Windows.Networking.Connectivity.NetworkInformation]::GetInternetConnectionProfile()",
      "if ($null -eq $profile) { Write-Output '{\"online\":false,\"lowDataMode\":false,\"expensive\":false}' }",
      "else {",
      "  $cost = $profile.GetConnectionCost()",
      "  $t = $cost.NetworkCostType.ToString()",
      "  $m = ($t -eq 'Fixed') -or ($t -eq 'Variable') -or $cost.OverDataLimit -or $cost.ApproachingDataLimit -or $cost.Roaming",
      "  Write-Output ('{\"online\":true,\"lowDataMode\":' + $m.ToString().ToLower() + ',\"expensive\":' + $m.ToString().ToLower() + '}')",
      "}",
    ].join("; ");

    try {
      const { stdout } = await execFileAsync(
        "powershell.exe",
        ["-NoProfile", "-NonInteractive", "-Command", psScript],
        4000
      );
      const parsed = JSON.parse(stdout.trim());
      return {
        online: Boolean(parsed.online),
        lowDataMode: Boolean(parsed.lowDataMode),
        expensive: Boolean(parsed.expensive),
        source: "Windows WinRT ConnectionCost",
        checkedAt,
      };
    } catch {
      return {
        online: true,
        lowDataMode: false,
        expensive: false,
        source: "Windows fallback",
        checkedAt,
      };
    }
  }
}
