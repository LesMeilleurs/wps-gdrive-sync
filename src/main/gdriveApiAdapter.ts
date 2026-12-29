import crypto from "crypto";
import fs from "fs";
import http from "http";
import path from "path";
import { AppLogger } from "./logger";
import {
  DriveSyncAdapter,
  GoogleApiConfig,
  SyncAdapterCallbacks,
  SyncRunResult,
} from "./types";

const FOLDER_MIME = "application/vnd.google-apps.folder";
const DRIVE_API_BASE = "https://www.googleapis.com/drive/v3";
const DRIVE_UPLOAD_BASE = "https://www.googleapis.com/upload/drive/v3";
const OAUTH_AUTH_URL = "https://accounts.google.com/o/oauth2/v2/auth";
const OAUTH_TOKEN_URL = "https://oauth2.googleapis.com/token";
const OAUTH_SCOPES = ["https://www.googleapis.com/auth/drive"];

interface RemoteItem {
  id: string;
  name: string;
  mimeType: string;
  size: number;
  modifiedTimeMs: number;
  md5Checksum?: string;
}

interface RemoteTree {
  rootFolderId: string;
  dirs: Map<string, string>; // relPosix -> folderId
  files: Map<string, RemoteItem>; // relPosix -> RemoteItem
}

interface LocalScan {
  dirs: Set<string>;
  files: Map<string, { size: number; mtimeMs: number }>;
}

function escapeDriveQueryValue(value: string): string {
  return value.replace(/\\/g, "\\\\").replace(/'/g, "\\'");
}

function computeFileMd5(filePath: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const hash = crypto.createHash("md5");
    const stream = fs.createReadStream(filePath);
    stream.on("data", (chunk) => hash.update(chunk));
    stream.on("error", reject);
    stream.on("end", () => resolve(hash.digest("hex")));
  });
}

function scanLocalTree(
  root: string,
  isIgnored: (relPosix: string) => boolean
): LocalScan {
  const dirs = new Set<string>();
  const files = new Map<string, { size: number; mtimeMs: number }>();

  const walk = (dir: string, prefix: string) => {
    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      const relPosix = prefix ? `${prefix}/${entry.name}` : entry.name;
      if (isIgnored(relPosix)) continue;
      const fullPath = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        dirs.add(relPosix);
        walk(fullPath, relPosix);
      } else if (entry.isFile()) {
        try {
          const st = fs.statSync(fullPath);
          files.set(relPosix, { size: st.size, mtimeMs: st.mtimeMs });
        } catch {
          // Ignore transient disappearance
        }
      }
    }
  };

  walk(root, "");
  return { dirs, files };
}

export interface OAuthResult {
  refreshToken: string;
  accountEmail: string;
}

/**
 * 在本地启动一次性 loopback HTTP 服务，拉起浏览器完成 Google Drive OAuth 2.0 (PKCE) 授权。
 */
export async function runGoogleOAuthLoopback(
  clientId: string,
  clientSecret: string,
  openUrl: (url: string) => Promise<void>
): Promise<OAuthResult> {
  if (!clientId.trim() || !clientSecret.trim()) {
    throw new Error("请先填写 Google OAuth Client ID 和 Client Secret（桌面应用类型）。");
  }

  const codeVerifier = crypto.randomBytes(32).toString("base64url");
  const codeChallenge = crypto.createHash("sha256").update(codeVerifier).digest("base64url");
  const state = crypto.randomBytes(16).toString("hex");

  return new Promise<OAuthResult>((resolve, reject) => {
    let settled = false;
    const server = http.createServer();

    const finish = (err: Error | null, res?: OAuthResult) => {
      if (settled) return;
      settled = true;
      clearTimeout(timeoutHandle);
      server.close();
      if (err) reject(err);
      else if (res) resolve(res);
    };

    const timeoutHandle = setTimeout(() => {
      finish(new Error("Google 授权超时（3 分钟内未完成登录），请重试。"));
    }, 3 * 60 * 1000);

    server.on("request", async (req, res) => {
      try {
        const reqUrl = new URL(req.url || "/", "http://127.0.0.1");
        if (reqUrl.pathname !== "/oauth/callback") {
          res.writeHead(404);
          res.end("Not Found");
          return;
        }
        const errParam = reqUrl.searchParams.get("error");
        const code = reqUrl.searchParams.get("code");
        const returnedState = reqUrl.searchParams.get("state");

        if (errParam) {
          res.writeHead(400, { "Content-Type": "text/html; charset=utf-8" });
          res.end("<h2>授权已取消或失败，请返回 WPS Drive Sync 重试。</h2>");
          finish(new Error(`Google 授权失败: ${errParam}`));
          return;
        }
        if (!code || returnedState !== state) {
          res.writeHead(400, { "Content-Type": "text/html; charset=utf-8" });
          res.end("<h2>授权校验失败，请返回 WPS Drive Sync 重试。</h2>");
          finish(new Error("OAuth 回调 state 校验失败"));
          return;
        }

        const addr = server.address();
        const port = typeof addr === "object" && addr ? addr.port : 0;
        const redirectUri = `http://127.0.0.1:${port}/oauth/callback`;

        const tokenResp = await fetch(OAUTH_TOKEN_URL, {
          method: "POST",
          headers: { "Content-Type": "application/x-www-form-urlencoded" },
          body: new URLSearchParams({
            code,
            client_id: clientId.trim(),
            client_secret: clientSecret.trim(),
            redirect_uri: redirectUri,
            grant_type: "authorization_code",
            code_verifier: codeVerifier,
          }),
        });

        const tokenJson = (await tokenResp.json()) as {
          access_token?: string;
          refresh_token?: string;
          error_description?: string;
          error?: string;
        };

        if (!tokenResp.ok || !tokenJson.access_token) {
          throw new Error(tokenJson.error_description || tokenJson.error || "换取访问令牌失败");
        }
        if (!tokenJson.refresh_token) {
          throw new Error("Google 未返回 refresh_token，请在同意页面确认授权或撤回旧授权后重试。");
        }

        // Fetch account email
        let accountEmail = "";
        try {
          const aboutResp = await fetch(`${DRIVE_API_BASE}/about?fields=user(emailAddress)`, {
            headers: { Authorization: `Bearer ${tokenJson.access_token}` },
          });
          if (aboutResp.ok) {
            const aboutJson = (await aboutResp.json()) as { user?: { emailAddress?: string } };
            accountEmail = aboutJson.user?.emailAddress || "";
          }
        } catch {
          // Optional email
        }

        res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
        res.end(
          `<!doctype html><html><body style="font-family:-apple-system,BlinkMacSystemFont,Segoe UI,sans-serif;text-align:center;padding:48px;">
            <h2>Google Drive 授权成功</h2>
            <p>已连接账号：${accountEmail || "Google 账号"}</p>
            <p>你可以关闭此标签页并返回 <strong>WPS Drive Sync</strong>。</p>
          </body></html>`
        );

        finish(null, {
          refreshToken: tokenJson.refresh_token,
          accountEmail,
        });
      } catch (err) {
        res.writeHead(500, { "Content-Type": "text/html; charset=utf-8" });
        res.end("<h2>授权处理出错，请返回 WPS Drive Sync 查看详情。</h2>");
        finish(err instanceof Error ? err : new Error(String(err)));
      }
    });

    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      if (!addr || typeof addr === "string") {
        finish(new Error("无法监听本地 OAuth 回调端口"));
        return;
      }
      const redirectUri = `http://127.0.0.1:${addr.port}/oauth/callback`;
      const authUrl = new URL(OAUTH_AUTH_URL);
      authUrl.searchParams.set("client_id", clientId.trim());
      authUrl.searchParams.set("redirect_uri", redirectUri);
      authUrl.searchParams.set("response_type", "code");
      authUrl.searchParams.set("scope", OAUTH_SCOPES.join(" "));
      authUrl.searchParams.set("access_type", "offline");
      authUrl.searchParams.set("prompt", "consent");
      authUrl.searchParams.set("state", state);
      authUrl.searchParams.set("code_challenge", codeChallenge);
      authUrl.searchParams.set("code_challenge_method", "S256");

      openUrl(authUrl.toString()).catch((err) => {
        finish(err instanceof Error ? err : new Error(String(err)));
      });
    });
  });
}

export class GoogleDriveApiAdapter implements DriveSyncAdapter {
  public readonly name = "Google Drive API 云端直连";
  private accessToken = "";
  private accessTokenExpiresAt = 0;

  constructor(
    private readonly apiConfig: GoogleApiConfig,
    private readonly subfolder: string,
    private readonly logger: AppLogger
  ) {}

  private async getAccessToken(): Promise<string> {
    if (this.accessToken && Date.now() < this.accessTokenExpiresAt - 60_000) {
      return this.accessToken;
    }
    if (!this.apiConfig.clientId || !this.apiConfig.clientSecret || !this.apiConfig.refreshToken) {
      throw new Error("Google Drive API 尚未完成授权，请在设置中连接 Google 账号。");
    }

    const resp = await fetch(OAUTH_TOKEN_URL, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({
        client_id: this.apiConfig.clientId,
        client_secret: this.apiConfig.clientSecret,
        refresh_token: this.apiConfig.refreshToken,
        grant_type: "refresh_token",
      }),
    });

    const data = (await resp.json()) as {
      access_token?: string;
      expires_in?: number;
      error_description?: string;
      error?: string;
    };
    if (!resp.ok || !data.access_token) {
      throw new Error(`刷新 Google 访问令牌失败：${data.error_description || data.error || resp.status}`);
    }

    this.accessToken = data.access_token;
    this.accessTokenExpiresAt = Date.now() + (data.expires_in || 3600) * 1000;
    return this.accessToken;
  }

  private async apiJson<T>(url: string, init: RequestInit = {}, signal?: AbortSignal): Promise<T> {
    const token = await this.getAccessToken();
    const headers = new Headers(init.headers || {});
    headers.set("Authorization", `Bearer ${token}`);
    const resp = await fetch(url, { ...init, headers, signal });
    if (!resp.ok) {
      const text = await resp.text();
      throw new Error(`Google Drive API 错误 (${resp.status}): ${text.slice(0, 300)}`);
    }
    if (resp.status === 204) {
      return {} as T;
    }
    return (await resp.json()) as T;
  }

  private async findOrCreateFolder(
    name: string,
    parentId: string,
    signal: AbortSignal
  ): Promise<string> {
    const q = `name='${escapeDriveQueryValue(name)}' and '${escapeDriveQueryValue(parentId)}' in parents and mimeType='${FOLDER_MIME}' and trashed=false`;
    const listUrl = `${DRIVE_API_BASE}/files?q=${encodeURIComponent(q)}&fields=files(id,name)&pageSize=5`;
    const found = await this.apiJson<{ files?: Array<{ id: string; name: string }> }>(
      listUrl,
      {},
      signal
    );
    if (found.files && found.files.length > 0) {
      return found.files[0].id;
    }

    const created = await this.apiJson<{ id: string }>(
      `${DRIVE_API_BASE}/files?fields=id`,
      {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          name,
          mimeType: FOLDER_MIME,
          parents: [parentId],
        }),
      },
      signal
    );
    return created.id;
  }

  private async ensureRootPath(signal: AbortSignal): Promise<string> {
    const segments = this.subfolder.split("/").filter(Boolean);
    let currentParent = "root";
    for (const seg of segments) {
      currentParent = await this.findOrCreateFolder(seg, currentParent, signal);
    }
    return currentParent;
  }

  private async listChildren(parentId: string, signal: AbortSignal): Promise<RemoteItem[]> {
    const out: RemoteItem[] = [];
    let pageToken: string | undefined;
    const q = `'${escapeDriveQueryValue(parentId)}' in parents and trashed=false`;
    do {
      const params = new URLSearchParams({
        q,
        fields: "nextPageToken,files(id,name,mimeType,size,modifiedTime,md5Checksum)",
        pageSize: "1000",
      });
      if (pageToken) params.set("pageToken", pageToken);
      const data = await this.apiJson<{
        nextPageToken?: string;
        files?: Array<{
          id: string;
          name: string;
          mimeType: string;
          size?: string;
          modifiedTime?: string;
          md5Checksum?: string;
        }>;
      }>(`${DRIVE_API_BASE}/files?${params.toString()}`, {}, signal);

      for (const f of data.files || []) {
        out.push({
          id: f.id,
          name: f.name,
          mimeType: f.mimeType,
          size: Number(f.size || 0),
          modifiedTimeMs: f.modifiedTime ? Date.parse(f.modifiedTime) : 0,
          md5Checksum: f.md5Checksum,
        });
      }
      pageToken = data.nextPageToken;
    } while (pageToken);

    return out;
  }

  private async scanRemoteTree(rootFolderId: string, signal: AbortSignal): Promise<RemoteTree> {
    const dirs = new Map<string, string>();
    const files = new Map<string, RemoteItem>();

    const walk = async (folderId: string, prefix: string) => {
      const children = await this.listChildren(folderId, signal);
      for (const item of children) {
        const relPosix = prefix ? `${prefix}/${item.name}` : item.name;
        if (item.mimeType === FOLDER_MIME) {
          dirs.set(relPosix, item.id);
          await walk(item.id, relPosix);
        } else {
          files.set(relPosix, item);
        }
      }
    };

    await walk(rootFolderId, "");
    return { rootFolderId, dirs, files };
  }

  private async uploadFile(
    localFilePath: string,
    fileName: string,
    parentId: string,
    existingFileId: string | null,
    signal: AbortSignal
  ): Promise<void> {
    const token = await this.getAccessToken();
    const stat = fs.statSync(localFilePath);
    const modifiedTime = new Date(stat.mtimeMs).toISOString();
    const fileBuffer = fs.readFileSync(localFilePath);

    if (stat.size <= 5 * 1024 * 1024) {
      // Multipart upload for <= 5MB
      const boundary = `wpssync_${crypto.randomBytes(12).toString("hex")}`;
      const metadata = existingFileId
        ? { name: fileName, modifiedTime }
        : { name: fileName, parents: [parentId], modifiedTime };

      const preamble = Buffer.from(
        `--${boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n${JSON.stringify(metadata)}\r\n--${boundary}\r\nContent-Type: application/octet-stream\r\n\r\n`,
        "utf-8"
      );
      const closing = Buffer.from(`\r\n--${boundary}--`, "utf-8");
      const body = Buffer.concat([preamble, fileBuffer, closing]);

      const url = existingFileId
        ? `${DRIVE_UPLOAD_BASE}/files/${existingFileId}?uploadType=multipart`
        : `${DRIVE_UPLOAD_BASE}/files?uploadType=multipart`;

      const resp = await fetch(url, {
        method: existingFileId ? "PATCH" : "POST",
        headers: {
          Authorization: `Bearer ${token}`,
          "Content-Type": `multipart/related; boundary=${boundary}`,
        },
        body,
        signal,
      });
      if (!resp.ok) {
        const errText = await resp.text();
        throw new Error(`上传文件失败 (${resp.status}): ${errText.slice(0, 300)}`);
      }
      return;
    }

    // Resumable upload for > 5MB
    const metadata = existingFileId
      ? { name: fileName, modifiedTime }
      : { name: fileName, parents: [parentId], modifiedTime };
    const initUrl = existingFileId
      ? `${DRIVE_UPLOAD_BASE}/files/${existingFileId}?uploadType=resumable`
      : `${DRIVE_UPLOAD_BASE}/files?uploadType=resumable`;

    const initResp = await fetch(initUrl, {
      method: existingFileId ? "PATCH" : "POST",
      headers: {
        Authorization: `Bearer ${token}`,
        "Content-Type": "application/json; charset=UTF-8",
        "X-Upload-Content-Length": String(fileBuffer.length),
      },
      body: JSON.stringify(metadata),
      signal,
    });
    if (!initResp.ok) {
      throw new Error(`初始化断点上传失败 (${initResp.status}): ${await initResp.text()}`);
    }
    const uploadSessionUrl = initResp.headers.get("location");
    if (!uploadSessionUrl) {
      throw new Error("Google Drive 未返回 resumable upload location");
    }

    const putResp = await fetch(uploadSessionUrl, {
      method: "PUT",
      headers: {
        "Content-Type": "application/octet-stream",
        "Content-Length": String(fileBuffer.length),
      },
      body: fileBuffer,
      signal,
    });
    if (!putResp.ok) {
      throw new Error(`大文件上传失败 (${putResp.status}): ${await putResp.text()}`);
    }
  }

  private async trashRemoteItem(fileId: string, signal: AbortSignal): Promise<void> {
    await this.apiJson(
      `${DRIVE_API_BASE}/files/${fileId}`,
      {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ trashed: true }),
      },
      signal
    );
  }

  public async syncMirror(
    localRoot: string,
    isIgnored: (relPosix: string) => boolean,
    callbacks: SyncAdapterCallbacks,
    signal: AbortSignal
  ): Promise<SyncRunResult> {
    const resolvedLocal = path.resolve(localRoot);
    if (!fs.existsSync(resolvedLocal) || !fs.statSync(resolvedLocal).isDirectory()) {
      throw new Error(`本地 WPS 目录不存在或不可访问：${resolvedLocal}`);
    }

    callbacks.onProgress({
      phase: "scanning",
      currentFile: `正在连接 Google Drive (${this.subfolder})...`,
      completedOps: 0,
      totalOps: 0,
      percent: 0,
    });

    const rootFolderId = await this.ensureRootPath(signal);
    const localTree = scanLocalTree(resolvedLocal, isIgnored);
    const remoteTree = await this.scanRemoteTree(rootFolderId, signal);

    const dirsToCreate = Array.from(localTree.dirs)
      .filter((d) => !remoteTree.dirs.has(d))
      .sort((a, b) => a.split("/").length - b.split("/").length);

    const filesToAdd: string[] = [];
    const filesToUpdate: Array<{ rel: string; remoteId: string }> = [];
    let totalBytes = 0;

    for (const [relPosix, localMeta] of localTree.files.entries()) {
      const remoteItem = remoteTree.files.get(relPosix);
      if (!remoteItem) {
        filesToAdd.push(relPosix);
        totalBytes += localMeta.size;
      } else {
        let changed = remoteItem.size !== localMeta.size;
        if (!changed && remoteItem.md5Checksum) {
          const localPath = path.join(resolvedLocal, ...relPosix.split("/"));
          const localMd5 = await computeFileMd5(localPath);
          changed = localMd5 !== remoteItem.md5Checksum;
        } else if (!changed) {
          changed = Math.abs(localMeta.mtimeMs - remoteItem.modifiedTimeMs) > 2000;
        }
        if (changed) {
          filesToUpdate.push({ rel: relPosix, remoteId: remoteItem.id });
          totalBytes += localMeta.size;
        }
      }
    }

    const filesToDelete: Array<{ rel: string; remoteId: string }> = [];
    for (const [relPosix, remoteItem] of remoteTree.files.entries()) {
      if (!localTree.files.has(relPosix)) {
        filesToDelete.push({ rel: relPosix, remoteId: remoteItem.id });
      }
    }

    const dirsToDelete = Array.from(remoteTree.dirs.entries())
      .filter(([relDir]) => !localTree.dirs.has(relDir))
      .sort((a, b) => b[0].split("/").length - a[0].split("/").length);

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

    const getParentId = (relPosix: string): string => {
      const idx = relPosix.lastIndexOf("/");
      if (idx === -1) return rootFolderId;
      const parentRel = relPosix.slice(0, idx);
      return remoteTree.dirs.get(parentRel) || rootFolderId;
    };

    // 1. Create folders
    for (const relDir of dirsToCreate) {
      if (signal.aborted) throw new Error("同步已取消");
      reportProgress("uploading", `创建云端目录: ${relDir}`);
      const folderName = relDir.split("/").pop() || relDir;
      const parentId = getParentId(relDir);
      const id = await this.findOrCreateFolder(folderName, parentId, signal);
      remoteTree.dirs.set(relDir, id);
      foldersCreated++;
      completedOps++;
      this.logger.info(`[云端目录新增] ${relDir}`);
      callbacks.onActivity({ action: "folder_created", relativePath: relDir });
    }

    // 2. Upload new files
    for (const relFile of filesToAdd) {
      if (signal.aborted) throw new Error("同步已取消");
      const localPath = path.join(resolvedLocal, ...relFile.split("/"));
      if (!fs.existsSync(localPath)) {
        completedOps++;
        continue;
      }
      reportProgress("uploading", relFile);
      const size = localTree.files.get(relFile)?.size ?? 0;
      const fileName = relFile.split("/").pop() || relFile;
      await this.uploadFile(localPath, fileName, getParentId(relFile), null, signal);
      bytesTransferred += size;
      added++;
      completedOps++;
      this.logger.info(`[云端新增上传] ${relFile} (${size} B)`);
      callbacks.onActivity({ action: "added", relativePath: relFile, sizeBytes: size });
      reportProgress("uploading", relFile);
    }

    // 3. Update modified files
    for (const item of filesToUpdate) {
      if (signal.aborted) throw new Error("同步已取消");
      const localPath = path.join(resolvedLocal, ...item.rel.split("/"));
      if (!fs.existsSync(localPath)) {
        completedOps++;
        continue;
      }
      reportProgress("uploading", item.rel);
      const size = localTree.files.get(item.rel)?.size ?? 0;
      const fileName = item.rel.split("/").pop() || item.rel;
      await this.uploadFile(localPath, fileName, getParentId(item.rel), item.remoteId, signal);
      bytesTransferred += size;
      updated++;
      completedOps++;
      this.logger.info(`[云端更新上传] ${item.rel} (${size} B)`);
      callbacks.onActivity({ action: "updated", relativePath: item.rel, sizeBytes: size });
      reportProgress("uploading", item.rel);
    }

    // 4. Delete files removed locally
    for (const item of filesToDelete) {
      if (signal.aborted) throw new Error("同步已取消");
      reportProgress("deleting", `云端删除: ${item.rel}`);
      await this.trashRemoteItem(item.remoteId, signal);
      deleted++;
      completedOps++;
      this.logger.info(`[云端同步删除] ${item.rel}`);
      callbacks.onActivity({ action: "deleted", relativePath: item.rel });
      reportProgress("deleting", item.rel);
    }

    // 5. Delete folders removed locally (deepest first)
    for (const [relDir, folderId] of dirsToDelete) {
      if (signal.aborted) throw new Error("同步已取消");
      reportProgress("deleting", `云端删除目录: ${relDir}`);
      await this.trashRemoteItem(folderId, signal);
      foldersDeleted++;
      completedOps++;
      this.logger.info(`[云端同步删除目录] ${relDir}`);
      callbacks.onActivity({ action: "folder_deleted", relativePath: relDir });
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
