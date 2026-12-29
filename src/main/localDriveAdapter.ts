import fs from "fs";
import path from "path";
import { AppLogger } from "./logger";
import { DriveSyncAdapter, SyncAdapterCallbacks, SyncRunResult } from "./types";

interface FileMeta {
  size: number;
  mtimeMs: number;
}

interface TreeSnapshot {
  dirs: Set<string>; // relative POSIX paths (excluding root "")
  files: Map<string, FileMeta>; // relative POSIX path -> meta
}

function toPosix(relPath: string): string {
  return relPath.split(path.sep).join("/");
}

function scanDirectory(
  root: string,
  isIgnored: (relPosix: string) => boolean
): TreeSnapshot {
  const dirs = new Set<string>();
  const files = new Map<string, FileMeta>();

  if (!fs.existsSync(root)) {
    return { dirs, files };
  }

  const walk = (currentDir: string, relPrefix: string) => {
    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(currentDir, { withFileTypes: true });
    } catch {
      return;
    }

    for (const entry of entries) {
      const relPosix = relPrefix ? `${relPrefix}/${entry.name}` : entry.name;
      if (isIgnored(relPosix)) {
        continue;
      }

      const fullPath = path.join(currentDir, entry.name);
      if (entry.isDirectory()) {
        dirs.add(relPosix);
        walk(fullPath, relPosix);
      } else if (entry.isFile()) {
        try {
          const st = fs.statSync(fullPath);
          files.set(relPosix, { size: st.size, mtimeMs: st.mtimeMs });
        } catch {
          // File may have been removed mid-scan
        }
      }
    }
  };

  walk(root, "");
  return { dirs, files };
}

function copyFileAtomic(srcPath: string, dstPath: string): void {
  fs.mkdirSync(path.dirname(dstPath), { recursive: true });
  const tmpName = `.wpssync_tmp_${process.pid}_${Date.now()}_${path.basename(dstPath)}`;
  const tmpPath = path.join(path.dirname(dstPath), tmpName);
  try {
    fs.copyFileSync(srcPath, tmpPath);
    const srcStat = fs.statSync(srcPath);
    try {
      fs.utimesSync(tmpPath, srcStat.atime, srcStat.mtime);
    } catch {
      // Some virtual filesystems ignore utimes
    }
    fs.renameSync(tmpPath, dstPath);
  } finally {
    if (fs.existsSync(tmpPath)) {
      try {
        fs.unlinkSync(tmpPath);
      } catch {
        // Ignore cleanup failure
      }
    }
  }
}

export class LocalFolderDriveAdapter implements DriveSyncAdapter {
  public readonly name = "Google Drive 桌面端目录";
  public readonly targetRoot: string;

  constructor(
    gdriveLocalRoot: string,
    subfolder: string,
    private readonly logger: AppLogger
  ) {
    const cleanSegments = subfolder.split("/").filter(Boolean);
    this.targetRoot = path.resolve(gdriveLocalRoot, ...cleanSegments);
  }

  public async syncMirror(
    localRoot: string,
    isIgnored: (relPosix: string) => boolean,
    callbacks: SyncAdapterCallbacks,
    signal: AbortSignal
  ): Promise<SyncRunResult> {
    const resolvedLocal = path.resolve(localRoot);
    const resolvedTarget = this.targetRoot;

    if (
      resolvedTarget === resolvedLocal ||
      resolvedTarget.startsWith(resolvedLocal + path.sep) ||
      resolvedLocal.startsWith(resolvedTarget + path.sep)
    ) {
      throw new Error("本地 WPS 目录与 Google Drive 目标目录不能相同或互相包含，请重新选择目录。");
    }

    if (!fs.existsSync(resolvedLocal) || !fs.statSync(resolvedLocal).isDirectory()) {
      throw new Error(`本地 WPS 目录不存在或不可访问：${resolvedLocal}`);
    }

    const parentDriveRoot = path.dirname(resolvedTarget);
    if (!fs.existsSync(resolvedTarget) && !fs.existsSync(parentDriveRoot)) {
      // Allow creating nested subfolders inside an existing Drive root, but check drive root mount
      const rootParts = path.parse(resolvedTarget);
      if (!fs.existsSync(rootParts.root)) {
        throw new Error(`Google Drive 挂载目录不可访问：${resolvedTarget}`);
      }
    }

    fs.mkdirSync(resolvedTarget, { recursive: true });

    callbacks.onProgress({
      phase: "scanning",
      currentFile: "正在扫描本地 WPS 与 Google Drive 目录结构...",
      completedOps: 0,
      totalOps: 0,
      percent: 0,
    });

    const localTree = scanDirectory(resolvedLocal, isIgnored);
    const remoteTree = scanDirectory(resolvedTarget, isIgnored);

    // 1. Plan folders to create (sorted shallow -> deep)
    const dirsToCreate = Array.from(localTree.dirs)
      .filter((d) => !remoteTree.dirs.has(d))
      .sort((a, b) => a.split("/").length - b.split("/").length);

    // 2. Plan files to add / update
    const filesToAdd: string[] = [];
    const filesToUpdate: string[] = [];
    let totalBytes = 0;

    for (const [relPosix, localMeta] of localTree.files.entries()) {
      const remoteMeta = remoteTree.files.get(relPosix);
      if (!remoteMeta) {
        filesToAdd.push(relPosix);
        totalBytes += localMeta.size;
      } else if (
        remoteMeta.size !== localMeta.size ||
        Math.abs(localMeta.mtimeMs - remoteMeta.mtimeMs) > 2000
      ) {
        filesToUpdate.push(relPosix);
        totalBytes += localMeta.size;
      }
    }

    // 3. Plan files to delete (true mirror: removed locally -> deleted on Google Drive)
    const filesToDelete: string[] = [];
    for (const relPosix of remoteTree.files.keys()) {
      if (!localTree.files.has(relPosix)) {
        filesToDelete.push(relPosix);
      }
    }

    // 4. Plan directories to delete (deepest -> shallowest)
    const dirsToDelete = Array.from(remoteTree.dirs)
      .filter((d) => !localTree.dirs.has(d))
      .sort((a, b) => b.split("/").length - a.split("/").length);

    const totalOps =
      dirsToCreate.length +
      filesToAdd.length +
      filesToUpdate.length +
      filesToDelete.length +
      dirsToDelete.length;

    let completedOps = 0;
    let bytesTransferred = 0;
    let added = 0;
    let updated = 0;
    let deleted = 0;
    let foldersCreated = 0;
    let foldersDeleted = 0;

    const reportProgress = (
      phase: "uploading" | "deleting" | "finalizing",
      currentFile: string
    ) => {
      const percent = totalOps === 0 ? 100 : Math.min(100, Math.round((completedOps / totalOps) * 100));
      callbacks.onProgress({
        phase,
        currentFile,
        completedOps,
        totalOps,
        percent,
        bytesTransferred,
        totalBytes,
        addedCount: added,
        updatedCount: updated,
        deletedCount: deleted,
      });
    };

    const checkAbort = () => {
      if (signal.aborted) {
        throw new Error("同步已被用户取消");
      }
    };

    // Execute folder creations
    for (const relDir of dirsToCreate) {
      checkAbort();
      reportProgress("uploading", `创建目录: ${relDir}`);
      const targetDir = path.join(resolvedTarget, ...relDir.split("/"));
      fs.mkdirSync(targetDir, { recursive: true });
      foldersCreated++;
      completedOps++;
      this.logger.info(`[目录新增] ${relDir}`);
      callbacks.onActivity({
        action: "folder_created",
        relativePath: relDir,
      });
    }

    // Execute file additions & updates
    const writeQueue: Array<{ rel: string; kind: "added" | "updated" }> = [
      ...filesToAdd.map((rel) => ({ rel, kind: "added" as const })),
      ...filesToUpdate.map((rel) => ({ rel, kind: "updated" as const })),
    ];

    for (const item of writeQueue) {
      checkAbort();
      const srcPath = path.join(resolvedLocal, ...item.rel.split("/"));
      const dstPath = path.join(resolvedTarget, ...item.rel.split("/"));
      if (!fs.existsSync(srcPath)) {
        completedOps++;
        continue;
      }
      reportProgress("uploading", item.rel);
      const size = localTree.files.get(item.rel)?.size ?? 0;
      copyFileAtomic(srcPath, dstPath);
      bytesTransferred += size;
      if (item.kind === "added") {
        added++;
        this.logger.info(`[新增同步] ${item.rel} (${size} B)`);
      } else {
        updated++;
        this.logger.info(`[更新同步] ${item.rel} (${size} B)`);
      }
      completedOps++;
      callbacks.onActivity({
        action: item.kind,
        relativePath: item.rel,
        sizeBytes: size,
      });
      reportProgress("uploading", item.rel);
    }

    // Execute file deletions
    for (const relFile of filesToDelete) {
      checkAbort();
      reportProgress("deleting", `删除: ${relFile}`);
      const dstPath = path.join(resolvedTarget, ...relFile.split("/"));
      if (fs.existsSync(dstPath)) {
        fs.unlinkSync(dstPath);
        deleted++;
        this.logger.info(`[同步删除] ${relFile}`);
        callbacks.onActivity({
          action: "deleted",
          relativePath: relFile,
        });
      }
      completedOps++;
      reportProgress("deleting", relFile);
    }

    // Execute folder deletions
    for (const relDir of dirsToDelete) {
      checkAbort();
      reportProgress("deleting", `删除目录: ${relDir}`);
      const dstDir = path.join(resolvedTarget, ...relDir.split("/"));
      if (fs.existsSync(dstDir)) {
        fs.rmSync(dstDir, { recursive: true, force: true });
        foldersDeleted++;
        this.logger.info(`[同步删除目录] ${relDir}`);
        callbacks.onActivity({
          action: "folder_deleted",
          relativePath: relDir,
        });
      }
      completedOps++;
      reportProgress("deleting", relDir);
    }

    reportProgress("finalizing", "");
    return {
      added,
      updated,
      deleted,
      foldersCreated,
      foldersDeleted,
      trackedFiles: localTree.files.size,
      trackedFolders: localTree.dirs.size,
      bytesTransferred,
    };
  }
}

export { toPosix };
