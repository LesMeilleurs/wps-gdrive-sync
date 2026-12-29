import fs from "fs";
import os from "os";
import path from "path";

export interface DetectedPaths {
  wpsCandidates: string[];
  gdriveCandidates: string[];
}

function existingDirs(paths: string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const p of paths) {
    if (!p) continue;
    const resolved = path.resolve(p);
    if (seen.has(resolved)) continue;
    try {
      if (fs.existsSync(resolved) && fs.statSync(resolved).isDirectory()) {
        seen.add(resolved);
        out.push(resolved);
      }
    } catch {
      // Ignore permission errors
    }
  }
  return out;
}

export function detectLocalPaths(platform: NodeJS.Platform = process.platform): DetectedPaths {
  const home = os.homedir();
  const wpsRaw: string[] = [];
  const gdriveRaw: string[] = [];

  if (platform === "darwin") {
    // Common WPS Cloud sync paths on macOS
    wpsRaw.push(
      path.join(home, "WPS云文档"),
      path.join(home, "WPS Cloud"),
      path.join(home, "Documents", "WPS云文档"),
      path.join(home, "Documents", "WPS"),
      path.join(
        home,
        "Library",
        "Containers",
        "com.kingsoft.wpsoffice.mac",
        "Data",
        "Library",
        "Application Support",
        "Kingsoft",
        "WPS Cloud Files"
      )
    );

    // Google Drive for Desktop on macOS (File Provider CloudStorage)
    const cloudStorage = path.join(home, "Library", "CloudStorage");
    if (fs.existsSync(cloudStorage)) {
      try {
        for (const name of fs.readdirSync(cloudStorage)) {
          if (name.toLowerCase().startsWith("googledrive")) {
            const driveRoot = path.join(cloudStorage, name);
            gdriveRaw.push(
              path.join(driveRoot, "My Drive"),
              path.join(driveRoot, "我的云端硬盘"),
              driveRoot
            );
          }
        }
      } catch {
        // Ignore
      }
    }
    gdriveRaw.push(path.join(home, "Google Drive", "My Drive"), path.join(home, "Google Drive"));
  } else if (platform === "win32") {
    const userProfile = process.env.USERPROFILE || home;
    const appData = process.env.APPDATA || path.join(userProfile, "AppData", "Roaming");

    wpsRaw.push(
      path.join(userProfile, "WPS云文档"),
      path.join(userProfile, "WPS Cloud"),
      path.join(userProfile, "Documents", "WPS云文档"),
      path.join(userProfile, "Desktop", "WPS云文档"),
      path.join(appData, "kingsoft", "office6", "cloudfiles")
    );

    // Common Windows drive letters for Google Drive for Desktop
    for (const letter of ["G", "H", "I", "J", "D", "E", "F"]) {
      gdriveRaw.push(
        `${letter}:\\我的云端硬盘`,
        `${letter}:\\My Drive`
      );
    }
    gdriveRaw.push(
      path.join(userProfile, "Google Drive"),
      path.join(userProfile, "Google 云端硬盘")
    );
  } else {
    wpsRaw.push(path.join(home, "WPS云文档"), path.join(home, "Documents", "WPS"));
    gdriveRaw.push(path.join(home, "Google Drive"));
  }

  return {
    wpsCandidates: existingDirs(wpsRaw),
    gdriveCandidates: existingDirs(gdriveRaw),
  };
}
