use crate::ignore::IgnoreMatcher;
use crate::local_adapter::{
    delete_path_with_policy, mtime_millis, scan_local_tree, FileMeta, PairSyncResult,
};
use crate::logger::AppLogger;
use crate::state::{
    compute_date_archive_path, make_conflict_copy_path, BaselineEntry, BaselineStore,
    DateArchiveEntry, PairBaseline,
};
use crate::types::{
    DeletePolicy, FolderPair, GoogleApiConfig, PairSyncMode, PendingDeleteWarning,
    SyncActivityItem, SyncProgress,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Utc};
use md5::{Digest as Md5Digest, Md5};
use rand::RngCore;
use reqwest::{Client, Proxy};
use serde::Deserialize;
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";
const DRIVE_UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";
const OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const OAUTH_SCOPE: &str = "https://www.googleapis.com/auth/drive";

pub fn build_http_client(proxy_url: &str) -> Result<Client, String> {
    let mut builder = Client::builder().timeout(Duration::from_secs(120));
    let trimmed = proxy_url.trim();
    if !trimmed.is_empty() {
        let proxy = Proxy::all(trimmed).map_err(|e| format!("代理地址格式无效 ({trimmed}): {e}"))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))
}

pub async fn test_proxy_connectivity(proxy_url: &str) -> Result<String, String> {
    let client = build_http_client(proxy_url)?;
    let started = Instant::now();
    let resp = client
        .get("https://www.googleapis.com/discovery/v1/apis/drive/v3/rest")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("无法连接 Google Drive API：{e}"))?;
    let ms = started.elapsed().as_millis();
    if resp.status().is_success() {
        Ok(format!("连通正常（延迟 {ms} ms）"))
    } else {
        Err(format!("Google API 返回状态码 {}", resp.status()))
    }
}

#[derive(Debug, Clone)]
pub struct OAuthSuccess {
    pub refresh_token: String,
    pub account_email: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct AboutResponse {
    user: Option<AboutUser>,
}

#[derive(Deserialize)]
struct AboutUser {
    #[serde(rename = "emailAddress")]
    email_address: Option<String>,
}

pub async fn run_google_oauth_loopback<F>(
    client_id: &str,
    client_secret: &str,
    proxy_url: &str,
    open_browser: F,
) -> Result<OAuthSuccess, String>
where
    F: FnOnce(String) -> Result<(), String>,
{
    let cid = client_id.trim();
    let csec = client_secret.trim();
    if cid.is_empty() || csec.is_empty() {
        return Err("请先填写 Google OAuth Client ID 和 Client Secret（桌面应用类型）。".to_string());
    }

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("无法监听本地 OAuth 回调端口: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("获取回调端口失败: {e}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/oauth/callback");

    let mut verifier_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut verifier_bytes);
    let code_verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
    let challenge_hash = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(challenge_hash);

    let mut state_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut state_bytes);
    let state = URL_SAFE_NO_PAD.encode(state_bytes);

    let mut auth_url = Url::parse(OAUTH_AUTH_URL).unwrap();
    auth_url
        .query_pairs_mut()
        .append_pair("client_id", cid)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", OAUTH_SCOPE)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("state", &state)
        .append_pair("code_challenge", &code_challenge)
        .append_pair("code_challenge_method", "S256");

    open_browser(auth_url.to_string())?;

    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(180), listener.accept())
        .await
        .map_err(|_| "Google 授权超时（3 分钟内未完成登录），请重试。".to_string())?
        .map_err(|e| format!("接收回调连接失败: {e}"))?;

    let mut req_buf = vec![0u8; 8192];
    let n = socket
        .read(&mut req_buf)
        .await
        .map_err(|e| format!("读取回调请求失败: {e}"))?;
    let req_str = String::from_utf8_lossy(&req_buf[..n]);
    let first_line = req_str.lines().next().unwrap_or("");
    let path_and_query = first_line.split_whitespace().nth(1).unwrap_or("/");
    let parsed_url = Url::parse(&format!("http://127.0.0.1:{port}{path_and_query}"))
        .map_err(|e| format!("解析回调 URL 失败: {e}"))?;

    let params: HashMap<String, String> = parsed_url.query_pairs().into_owned().collect();

    let send_html = |mut sock: tokio::net::TcpStream, status: &'static str, body: String| async move {
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    };

    if let Some(err) = params.get("error") {
        send_html(
            socket,
            "400 Bad Request",
            "<h2>Google 授权已取消，请返回 WPS Drive Sync。</h2>".to_string(),
        )
        .await;
        return Err(format!("Google 授权失败：{err}"));
    }

    let code = params
        .get("code")
        .cloned()
        .ok_or_else(|| "OAuth 回调缺少 code 参数".to_string())?;
    if params.get("state").map(|s| s.as_str()) != Some(state.as_str()) {
        send_html(
            socket,
            "400 Bad Request",
            "<h2>OAuth 校验失败，请重试。</h2>".to_string(),
        )
        .await;
        return Err("OAuth 回调 state 校验失败".to_string());
    }

    let client = build_http_client(proxy_url)?;
    let token_resp = client
        .post(OAUTH_TOKEN_URL)
        .form(&[
            ("code", code.as_str()),
            ("client_id", cid),
            ("client_secret", csec),
            ("redirect_uri", redirect_uri.as_str()),
            ("grant_type", "authorization_code"),
            ("code_verifier", code_verifier.as_str()),
        ])
        .send()
        .await
        .map_err(|e| format!("换取 Google 访问令牌失败: {e}"))?;

    let token_data: TokenResponse = token_resp
        .json()
        .await
        .map_err(|e| format!("解析令牌响应失败: {e}"))?;

    let access_token = token_data.access_token.ok_or_else(|| {
        token_data
            .error_description
            .or(token_data.error)
            .unwrap_or_else(|| "Google 未返回 access_token".to_string())
    })?;
    let refresh_token = token_data.refresh_token.ok_or_else(|| {
        "Google 未返回 refresh_token，请在授权页确认或撤销旧授权后重试。".to_string()
    })?;

    let mut account_email = String::new();
    if let Ok(about_resp) = client
        .get(format!("{DRIVE_API_BASE}/about?fields=user(emailAddress)"))
        .bearer_auth(&access_token)
        .send()
        .await
    {
        if let Ok(about) = about_resp.json::<AboutResponse>().await {
            if let Some(email) = about.user.and_then(|u| u.email_address) {
                account_email = email;
            }
        }
    }

    send_html(
        socket,
        "200 OK",
        format!(
            "<!doctype html><html><body style='font-family:-apple-system,Segoe UI,sans-serif;text-align:center;padding:48px;'>\
             <h2>Google Drive 授权成功</h2><p>已连接账号：{}</p><p>现在可以关闭此页面并返回 <strong>WPS Drive Sync</strong>。</p></body></html>",
            if account_email.is_empty() { "Google 账号" } else { &account_email }
        ),
    )
    .await;

    Ok(OAuthSuccess {
        refresh_token,
        account_email,
    })
}

#[derive(Deserialize)]
struct DriveFileList {
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
    files: Option<Vec<DriveFileItem>>,
}

#[derive(Deserialize, Clone)]
struct DriveFileItem {
    id: String,
    name: String,
    #[serde(rename = "mimeType")]
    mime_type: String,
    size: Option<String>,
    #[serde(rename = "modifiedTime")]
    modified_time: Option<String>,
    #[serde(rename = "md5Checksum")]
    md5_checksum: Option<String>,
}

#[derive(Deserialize)]
struct IdOnly {
    id: String,
}

fn escape_q(val: &str) -> String {
    val.replace('\\', "\\\\").replace('\'', "\\'")
}

fn compute_md5(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("读取文件计算 MD5 失败: {e}"))?;
    let mut hasher = Md5::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("读取文件失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub struct GoogleApiSyncOptions<'a> {
    pub pair: &'a FolderPair,
    pub api_config: &'a GoogleApiConfig,
    pub proxy_url: &'a str,
    pub ignore: &'a IgnoreMatcher,
    pub baseline_store: &'a BaselineStore,
    pub delete_policy: &'a DeletePolicy,
    pub bulk_delete_guard_enabled: bool,
    pub bulk_delete_threshold: usize,
    pub bulk_delete_ratio_percent: u8,
    pub force_allow_bulk_delete: bool,
    pub ai_pullback_enabled: bool,
    pub ai_pullback_subfolder: &'a str,
    pub cancel_flag: &'a AtomicBool,
    pub logger: &'a AppLogger,
}

struct DriveApiClient {
    http: Client,
    api_config: GoogleApiConfig,
    access_token: String,
    expires_at: Instant,
}

impl DriveApiClient {
    fn new(api_config: GoogleApiConfig, proxy_url: &str) -> Result<Self, String> {
        let http = build_http_client(proxy_url)?;
        Ok(Self {
            http,
            api_config,
            access_token: String::new(),
            expires_at: Instant::now(),
        })
    }

    async fn token(&mut self) -> Result<String, String> {
        if !self.access_token.is_empty() && Instant::now() + Duration::from_secs(60) < self.expires_at
        {
            return Ok(self.access_token.clone());
        }
        if self.api_config.client_id.is_empty()
            || self.api_config.client_secret.is_empty()
            || self.api_config.refresh_token.is_empty()
        {
            return Err("Google Drive API 尚未授权，请在设置中完成浏览器登录授权。".to_string());
        }

        let resp = self
            .http
            .post(OAUTH_TOKEN_URL)
            .form(&[
                ("client_id", self.api_config.client_id.as_str()),
                ("client_secret", self.api_config.client_secret.as_str()),
                ("refresh_token", self.api_config.refresh_token.as_str()),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .await
            .map_err(|e| format!("刷新 Google 访问令牌失败: {e}"))?;

        let parsed: TokenResponse = resp
            .json()
            .await
            .map_err(|e| format!("解析刷新令牌响应失败: {e}"))?;
        let token = parsed.access_token.ok_or_else(|| {
            parsed
                .error_description
                .or(parsed.error)
                .unwrap_or_else(|| "无法获取 access_token".to_string())
        })?;
        self.access_token = token.clone();
        self.expires_at = Instant::now() + Duration::from_secs(parsed.expires_in.unwrap_or(3600));
        Ok(token)
    }

    async fn find_or_create_folder(&mut self, name: &str, parent_id: &str) -> Result<String, String> {
        let token = self.token().await?;
        let q = format!(
            "name='{}' and '{}' in parents and mimeType='{}' and trashed=false",
            escape_q(name),
            escape_q(parent_id),
            FOLDER_MIME
        );
        let list_resp = self
            .http
            .get(format!("{DRIVE_API_BASE}/files"))
            .bearer_auth(&token)
            .query(&[
                ("q", q.as_str()),
                ("fields", "files(id,name,mimeType)"),
                ("pageSize", "5"),
            ])
            .send()
            .await
            .map_err(|e| format!("查询云端目录失败: {e}"))?;

        if !list_resp.status().is_success() {
            return Err(format!(
                "查询云端目录错误 ({}): {}",
                list_resp.status(),
                list_resp.text().await.unwrap_or_default()
            ));
        }
        let list: DriveFileList = list_resp
            .json()
            .await
            .map_err(|e| format!("解析目录列表失败: {e}"))?;
        if let Some(first) = list.files.and_then(|mut v| v.pop()) {
            return Ok(first.id);
        }

        let create_resp = self
            .http
            .post(format!("{DRIVE_API_BASE}/files?fields=id"))
            .bearer_auth(&token)
            .json(&serde_json::json!({
                "name": name,
                "mimeType": FOLDER_MIME,
                "parents": [parent_id],
            }))
            .send()
            .await
            .map_err(|e| format!("创建云端目录失败: {e}"))?;

        if !create_resp.status().is_success() {
            return Err(format!(
                "创建云端目录错误 ({}): {}",
                create_resp.status(),
                create_resp.text().await.unwrap_or_default()
            ));
        }
        let created: IdOnly = create_resp
            .json()
            .await
            .map_err(|e| format!("解析新目录 ID 失败: {e}"))?;
        Ok(created.id)
    }

    async fn ensure_path(&mut self, subfolder: &str) -> Result<String, String> {
        let mut parent = "root".to_string();
        for seg in subfolder.split('/').filter(|s| !s.is_empty()) {
            parent = self.find_or_create_folder(seg, &parent).await?;
        }
        Ok(parent)
    }

    async fn list_children(&mut self, parent_id: &str) -> Result<Vec<DriveFileItem>, String> {
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;
        let q = format!("'{}' in parents and trashed=false", escape_q(parent_id));

        loop {
            let token = self.token().await?;
            let mut req = self
                .http
                .get(format!("{DRIVE_API_BASE}/files"))
                .bearer_auth(&token)
                .query(&[
                    ("q", q.as_str()),
                    (
                        "fields",
                        "nextPageToken,files(id,name,mimeType,size,modifiedTime,md5Checksum)",
                    ),
                    ("pageSize", "1000"),
                ]);
            if let Some(pt) = &page_token {
                req = req.query(&[("pageToken", pt.as_str())]);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("拉取云端文件列表失败: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "拉取云端列表错误 ({}): {}",
                    resp.status(),
                    resp.text().await.unwrap_or_default()
                ));
            }
            let page: DriveFileList = resp
                .json()
                .await
                .map_err(|e| format!("解析云端列表失败: {e}"))?;
            if let Some(files) = page.files {
                out.extend(files);
            }
            page_token = page.next_page_token;
            if page_token.is_none() {
                break;
            }
        }
        Ok(out)
    }

    async fn scan_remote_tree(
        &mut self,
        root_id: &str,
        ignore: &IgnoreMatcher,
    ) -> Result<(BTreeMap<String, String>, BTreeMap<String, DriveFileItem>), String> {
        let mut dirs = BTreeMap::new();
        let mut files = BTreeMap::new();
        let mut stack: Vec<(String, String)> = vec![(root_id.to_string(), String::new())];

        while let Some((folder_id, prefix)) = stack.pop() {
            let children = self.list_children(&folder_id).await?;
            for item in children {
                let rel = if prefix.is_empty() {
                    item.name.clone()
                } else {
                    format!("{}/{}", prefix, item.name)
                };
                if item.mime_type == FOLDER_MIME {
                    if ignore.is_ignored_path(&rel) {
                        continue;
                    }
                    dirs.insert(rel.clone(), item.id.clone());
                    stack.push((item.id, rel));
                } else {
                    if !ignore.is_allowed_file(&rel) {
                        continue;
                    }
                    files.insert(rel, item);
                }
            }
        }
        Ok((dirs, files))
    }

    async fn upload_file(
        &mut self,
        local_path: &Path,
        file_name: &str,
        parent_id: &str,
        existing_id: Option<&str>,
    ) -> Result<u64, String> {
        let token = self.token().await?;
        let data = fs::read(local_path).map_err(|e| format!("读取本地文件失败: {e}"))?;
        let size = data.len() as u64;
        let meta_time = fs::metadata(local_path)
            .ok()
            .and_then(|m| m.modified().ok())
            .map(DateTime::<Utc>::from)
            .unwrap_or_else(Utc::now)
            .to_rfc3339();

        let metadata = match existing_id {
            Some(_) => serde_json::json!({ "name": file_name, "modifiedTime": meta_time }),
            None => serde_json::json!({
                "name": file_name,
                "parents": [parent_id],
                "modifiedTime": meta_time,
            }),
        };

        if size <= 5 * 1024 * 1024 {
            let boundary = format!("wpssync_{:x}", rand::random::<u64>());
            let mut body = Vec::with_capacity(data.len() + 512);
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{}\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n",
                    metadata
                )
                .as_bytes(),
            );
            body.extend_from_slice(&data);
            body.extend_from_slice(format!("\r\n--{boundary}--").as_bytes());

            let req = match existing_id {
                Some(id) => self
                    .http
                    .patch(format!("{DRIVE_UPLOAD_BASE}/files/{id}?uploadType=multipart")),
                None => self
                    .http
                    .post(format!("{DRIVE_UPLOAD_BASE}/files?uploadType=multipart")),
            };
            let resp = req
                .bearer_auth(&token)
                .header(
                    "Content-Type",
                    format!("multipart/related; boundary={boundary}"),
                )
                .body(body)
                .send()
                .await
                .map_err(|e| format!("上传文件失败: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "上传文件错误 ({}): {}",
                    resp.status(),
                    resp.text().await.unwrap_or_default()
                ));
            }
            return Ok(size);
        }

        // Resumable upload for files > 5MB
        let init_req = match existing_id {
            Some(id) => self
                .http
                .patch(format!("{DRIVE_UPLOAD_BASE}/files/{id}?uploadType=resumable")),
            None => self
                .http
                .post(format!("{DRIVE_UPLOAD_BASE}/files?uploadType=resumable")),
        };
        let init_resp = init_req
            .bearer_auth(&token)
            .header("X-Upload-Content-Length", size.to_string())
            .json(&metadata)
            .send()
            .await
            .map_err(|e| format!("初始化大文件上传失败: {e}"))?;
        if !init_resp.status().is_success() {
            return Err(format!(
                "初始化大文件上传错误 ({}): {}",
                init_resp.status(),
                init_resp.text().await.unwrap_or_default()
            ));
        }
        let location = init_resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| "Google Drive 未返回 resumable upload 地址".to_string())?
            .to_string();

        let put_resp = self
            .http
            .put(&location)
            .header("Content-Type", "application/octet-stream")
            .body(data)
            .send()
            .await
            .map_err(|e| format!("上传大文件内容失败: {e}"))?;
        if !put_resp.status().is_success() {
            return Err(format!(
                "上传大文件错误 ({}): {}",
                put_resp.status(),
                put_resp.text().await.unwrap_or_default()
            ));
        }
        Ok(size)
    }

    async fn delete_remote(&mut self, file_id: &str, policy: &DeletePolicy) -> Result<(), String> {
        let token = self.token().await?;
        let resp = match policy {
            DeletePolicy::Trash => self
                .http
                .patch(format!("{DRIVE_API_BASE}/files/{file_id}"))
                .bearer_auth(&token)
                .json(&serde_json::json!({ "trashed": true }))
                .send()
                .await
                .map_err(|e| format!("移入云端回收站失败: {e}"))?,
            DeletePolicy::Permanent => self
                .http
                .delete(format!("{DRIVE_API_BASE}/files/{file_id}"))
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| format!("永久删除云端文件失败: {e}"))?,
        };
        if !resp.status().is_success() {
            return Err(format!(
                "删除云端项错误 ({}): {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            ));
        }
        Ok(())
    }

    async fn download_file(&mut self, file_id: &str, dst: &Path) -> Result<u64, String> {
        let token = self.token().await?;
        let resp = self
            .http
            .get(format!("{DRIVE_API_BASE}/files/{file_id}?alt=media"))
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| format!("下载云端文件失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("下载云端文件错误 ({})", resp.status()));
        }
        let bytes = resp.bytes().await.map_err(|e| format!("读取下载内容失败: {e}"))?;
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建本地回传目录失败: {e}"))?;
        }
        fs::write(dst, &bytes).map_err(|e| format!("写入本地回传文件失败: {e}"))?;
        Ok(bytes.len() as u64)
    }
    async fn ensure_rel_folder(
        &mut self,
        root_folder_id: &str,
        rel_dir: &str,
        remote_dirs: &mut BTreeMap<String, String>,
    ) -> Result<String, String> {
        if rel_dir.is_empty() {
            return Ok(root_folder_id.to_string());
        }
        if let Some(id) = remote_dirs.get(rel_dir) {
            return Ok(id.clone());
        }
        let mut parent_id = root_folder_id.to_string();
        let mut acc = String::new();
        for seg in rel_dir.split('/').filter(|s| !s.is_empty()) {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            if let Some(existing) = remote_dirs.get(&acc) {
                parent_id = existing.clone();
            } else {
                let id = self.find_or_create_folder(seg, &parent_id).await?;
                remote_dirs.insert(acc.clone(), id.clone());
                parent_id = id;
            }
        }
        Ok(parent_id)
    }
}

fn remote_item_size(item: &DriveFileItem) -> u64 {
    item.size
        .as_deref()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

fn remote_item_mtime_ms(item: &DriveFileItem) -> i64 {
    item.modified_time
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0)
}

fn meta_matches(a_size: u64, a_mtime: i64, b_size: u64, b_mtime: i64) -> bool {
    a_size == b_size && (a_mtime - b_mtime).abs() <= 2000
}

fn remote_matches_baseline(item: &DriveFileItem, base: &BaselineEntry) -> bool {
    let rsize = remote_item_size(item);
    let rmtime = remote_item_mtime_ms(item);
    if rsize != base.remote_size {
        return false;
    }
    if let (Some(rmd5), Some(bmd5)) = (&item.md5_checksum, &base.remote_md5) {
        return rmd5 == bmd5;
    }
    (rmtime - base.remote_mtime_ms).abs() <= 2000
}

fn local_matches_remote(local_path: &Path, lmeta: &FileMeta, ritem: &DriveFileItem) -> bool {
    let rsize = remote_item_size(ritem);
    if rsize != lmeta.size {
        return false;
    }
    if let Some(rmd5) = &ritem.md5_checksum {
        if let Ok(lmd5) = compute_md5(local_path) {
            return &lmd5 == rmd5;
        }
    }
    let rmtime = remote_item_mtime_ms(ritem);
    (lmeta.mtime_ms - rmtime).abs() <= 2000
}

fn apply_remote_mtime(dst: &Path, mtime_ms: i64) {
    if mtime_ms <= 0 {
        return;
    }
    let secs = (mtime_ms / 1000) as u64;
    let nanos = ((mtime_ms % 1000) * 1_000_000) as u32;
    let sys_time = std::time::UNIX_EPOCH + Duration::new(secs, nanos);
    if let Ok(f) = File::options().write(true).open(dst) {
        let _ = f.set_modified(sys_time);
    }
}

fn read_local_meta(path: &Path) -> Option<FileMeta> {
    fs::metadata(path).ok().map(|m| FileMeta {
        size: m.len(),
        mtime_ms: mtime_millis(&m),
    })
}

/// Pulls specific remote relative paths from Google Drive API back to the local WPS folder
/// and records them in the baseline.
pub async fn pull_remote_paths_gdrive_api(
    pair: &FolderPair,
    api_config: &GoogleApiConfig,
    proxy_url: &str,
    paths: &[String],
    baseline_store: &BaselineStore,
    cancel_flag: &AtomicBool,
    logger: &AppLogger,
) -> Result<usize, String> {
    let local_root = PathBuf::from(&pair.local_wps_dir);
    if !local_root.exists() {
        return Err(format!("本地 WPS 目录不存在：{}", local_root.display()));
    }
    let mut client = DriveApiClient::new(api_config.clone(), proxy_url)?;
    let root_id = client.ensure_path(&pair.gdrive_subfolder).await?;
    let all_ignore = IgnoreMatcher::new(&[], vec![], 0);
    let (_, remote_files) = client.scan_remote_tree(&root_id, &all_ignore).await?;

    let mut baseline = baseline_store.get_pair(&pair.id);
    let mut pulled = 0usize;

    for rel in paths {
        if cancel_flag.load(Ordering::Relaxed) {
            break;
        }
        let Some(ritem) = remote_files.get(rel) else {
            continue;
        };
        let dst = local_root.join(rel);
        let sz = client.download_file(&ritem.id, &dst).await?;
        let rmtime = remote_item_mtime_ms(ritem);
        apply_remote_mtime(&dst, rmtime);
        if let Some(lm) = read_local_meta(&dst) {
            baseline.files.insert(
                rel.clone(),
                BaselineEntry {
                    local_size: lm.size,
                    local_mtime_ms: lm.mtime_ms,
                    remote_size: remote_item_size(ritem),
                    remote_mtime_ms: rmtime,
                    remote_md5: ritem.md5_checksum.clone(),
                },
            );
            baseline.kept_remote_paths.remove(rel);
        }
        pulled += 1;
        logger.info(format!("[从云端拉回本机] {} ({} B)", rel, sz));
    }

    baseline.initialized = true;
    let _ = baseline_store.save_pair(&pair.id, baseline);
    Ok(pulled)
}

async fn sync_google_api_date_archive<FP, FA>(
    opts: &GoogleApiSyncOptions<'_>,
    canon_local: &Path,
    client: &mut DriveApiClient,
    root_folder_id: &str,
    mut on_progress: FP,
    mut on_activity: FA,
) -> Result<PairSyncResult, String>
where
    FP: FnMut(SyncProgress),
    FA: FnMut(SyncActivityItem),
{
    let local_tree = scan_local_tree(canon_local, opts.ignore);
    let (mut remote_dirs, remote_files) = client.scan_remote_tree(root_folder_id, opts.ignore).await?;
    let mut baseline = opts.baseline_store.get_pair(&opts.pair.id);

    let mut claimed_targets: BTreeMap<String, String> = BTreeMap::new();
    for (src_rel, rec) in &baseline.archive_records {
        claimed_targets.insert(rec.archived_rel_path.clone(), src_rel.clone());
    }

    let mut queue: Vec<(String, String, Option<String>, FileMeta)> = Vec::new();
    let mut total_bytes = 0u64;

    for (src_rel, lmeta) in &local_tree.files {
        let already = baseline
            .archive_records
            .get(src_rel)
            .map(|rec| {
                meta_matches(rec.size, rec.mtime_ms, lmeta.size, lmeta.mtime_ms)
                    && remote_files.contains_key(&rec.archived_rel_path)
            })
            .unwrap_or(false);
        if already {
            continue;
        }

        let target_rel = compute_date_archive_path(
            src_rel,
            lmeta.mtime_ms,
            opts.pair.flatten_date_archive,
            &mut claimed_targets,
        );
        let existing_id = if let Some(ritem) = remote_files.get(&target_rel) {
            if local_matches_remote(&canon_local.join(src_rel), lmeta, ritem) {
                baseline.archive_records.insert(
                    src_rel.clone(),
                    DateArchiveEntry {
                        size: lmeta.size,
                        mtime_ms: lmeta.mtime_ms,
                        archived_rel_path: target_rel,
                    },
                );
                continue;
            }
            Some(ritem.id.clone())
        } else {
            None
        };

        total_bytes += lmeta.size;
        queue.push((src_rel.clone(), target_rel, existing_id, lmeta.clone()));
    }

    let total_ops = queue.len();
    let mut completed_ops = 0usize;
    let mut bytes_transferred = 0u64;
    let mut archived = 0usize;
    let started = Instant::now();

    let make_progress = |phase: &str, file: &str, done_ops: usize, done_bytes: u64, arch_c: usize| {
        let elapsed = started.elapsed().as_secs_f64().max(0.05);
        let speed = (done_bytes as f64 / elapsed) as u64;
        let percent = if total_ops == 0 {
            100
        } else {
            ((done_ops * 100) / total_ops).min(100) as u8
        };
        SyncProgress {
            phase: phase.to_string(),
            current_pair: opts.pair.name.clone(),
            current_file: file.to_string(),
            completed_ops: done_ops,
            total_ops,
            percent,
            bytes_transferred: done_bytes,
            total_bytes,
            speed_bytes_per_sec: speed,
            added_count: arch_c,
            updated_count: 0,
            deleted_count: 0,
        }
    };

    for (src_rel, target_rel, existing_id, lmeta) in queue {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let src = canon_local.join(&src_rel);
        if !src.exists() {
            completed_ops += 1;
            continue;
        }
        on_progress(make_progress(
            "uploading",
            &target_rel,
            completed_ops,
            bytes_transferred,
            archived,
        ));
        let (dir_rel, file_name) = match target_rel.rsplit_once('/') {
            Some((d, f)) => (d, f),
            None => ("", target_rel.as_str()),
        };
        let parent_id = client
            .ensure_rel_folder(root_folder_id, dir_rel, &mut remote_dirs)
            .await?;
        let sz = client
            .upload_file(&src, file_name, &parent_id, existing_id.as_deref())
            .await?;

        baseline.archive_records.insert(
            src_rel.clone(),
            DateArchiveEntry {
                size: lmeta.size,
                mtime_ms: lmeta.mtime_ms,
                archived_rel_path: target_rel.clone(),
            },
        );
        bytes_transferred += sz;
        archived += 1;
        completed_ops += 1;
        opts.logger
            .info(format!("[云端按日期归档] {} ({} B)", target_rel, sz));
        on_activity(SyncActivityItem {
            id: format!("{:x}", rand::random::<u64>()),
            timestamp: Utc::now().to_rfc3339(),
            pair_name: opts.pair.name.clone(),
            action: "archived".to_string(),
            relative_path: target_rel.clone(),
            local_full_path: Some(src.to_string_lossy().to_string()),
            size_bytes: Some(sz),
            message: None,
        });
        on_progress(make_progress(
            "uploading",
            &target_rel,
            completed_ops,
            bytes_transferred,
            archived,
        ));
    }

    baseline.initialized = true;
    let _ = opts.baseline_store.save_pair(&opts.pair.id, baseline);

    on_progress(make_progress(
        "finalizing",
        "",
        total_ops,
        bytes_transferred,
        archived,
    ));

    Ok(PairSyncResult {
        archived,
        tracked_files: local_tree.files.len(),
        tracked_folders: local_tree.dirs.len(),
        bytes_transferred,
        ..Default::default()
    })
}

pub async fn sync_google_api_mirror<FP, FA>(
    opts: GoogleApiSyncOptions<'_>,
    mut on_progress: FP,
    mut on_activity: FA,
) -> Result<PairSyncResult, String>
where
    FP: FnMut(SyncProgress),
    FA: FnMut(SyncActivityItem),
{
    let local_root = PathBuf::from(&opts.pair.local_wps_dir);
    if !local_root.exists() || !local_root.is_dir() {
        return Err(format!("本地 WPS 目录不存在或不可访问：{}", local_root.display()));
    }
    let canon_local = fs::canonicalize(&local_root).unwrap_or(local_root);

    on_progress(SyncProgress {
        phase: "scanning".to_string(),
        current_pair: opts.pair.name.clone(),
        current_file: format!("正在连接 Google Drive API ({})...", opts.pair.gdrive_subfolder),
        ..Default::default()
    });

    let mut client = DriveApiClient::new(opts.api_config.clone(), opts.proxy_url)?;
    let root_folder_id = client.ensure_path(&opts.pair.gdrive_subfolder).await?;

    if opts.pair.sync_mode == PairSyncMode::DateArchive {
        return sync_google_api_date_archive(
            &opts,
            &canon_local,
            &mut client,
            &root_folder_id,
            on_progress,
            on_activity,
        )
        .await;
    }

    let is_bidi = opts.pair.sync_mode == PairSyncMode::Bidirectional;
    let local_tree = scan_local_tree(&canon_local, opts.ignore);
    let (mut remote_dirs, remote_files) = client.scan_remote_tree(&root_folder_id, opts.ignore).await?;
    let prev_baseline = opts.baseline_store.get_pair(&opts.pair.id);
    let mut next_baseline = PairBaseline {
        initialized: true,
        files: BTreeMap::new(),
        dirs: BTreeSet::new(),
        kept_remote_paths: prev_baseline.kept_remote_paths.clone(),
        archive_records: prev_baseline.archive_records.clone(),
    };

    let mut dirs_to_create: Vec<String> = local_tree
        .dirs
        .iter()
        .filter(|d| !remote_dirs.contains_key(*d))
        .cloned()
        .collect();
    dirs_to_create.sort_by_key(|d| d.matches('/').count());

    let mut files_to_add = Vec::new();
    let mut files_to_update: Vec<(String, String)> = Vec::new();
    let mut files_to_pull: Vec<(String, DriveFileItem)> = Vec::new();
    let mut files_to_conflict: Vec<(String, DriveFileItem)> = Vec::new();
    let mut local_files_to_delete: Vec<String> = Vec::new();
    let mut candidate_remote_deletes: Vec<(String, String)> = Vec::new();
    let mut protected_count = 0usize;
    let mut total_bytes = 0u64;

    let mut remaining_remote_files: BTreeSet<String> = remote_files.keys().cloned().collect();

    // 1. Inspect local files
    for (rel, lmeta) in &local_tree.files {
        next_baseline.kept_remote_paths.remove(rel);
        let local_path = canon_local.join(rel);

        match (prev_baseline.files.get(rel), remote_files.get(rel)) {
            (Some(base), None) => {
                let local_unchanged =
                    meta_matches(lmeta.size, lmeta.mtime_ms, base.local_size, base.local_mtime_ms);
                if is_bidi && local_unchanged {
                    local_files_to_delete.push(rel.clone());
                } else {
                    files_to_add.push(rel.clone());
                    total_bytes += lmeta.size;
                }
            }
            (None, None) => {
                files_to_add.push(rel.clone());
                total_bytes += lmeta.size;
            }
            (None, Some(ritem)) => {
                let rsize = remote_item_size(ritem);
                let rmtime = remote_item_mtime_ms(ritem);
                if local_matches_remote(&local_path, lmeta, ritem) {
                    next_baseline.files.insert(
                        rel.clone(),
                        BaselineEntry {
                            local_size: lmeta.size,
                            local_mtime_ms: lmeta.mtime_ms,
                            remote_size: rsize,
                            remote_mtime_ms: rmtime,
                            remote_md5: ritem.md5_checksum.clone(),
                        },
                    );
                } else if lmeta.mtime_ms > rmtime + 2000 {
                    files_to_update.push((rel.clone(), ritem.id.clone()));
                    total_bytes += lmeta.size;
                } else if rmtime > lmeta.mtime_ms + 2000 {
                    if is_bidi {
                        files_to_pull.push((rel.clone(), ritem.clone()));
                        total_bytes += rsize;
                    } else {
                        protected_count += 1;
                        opts.logger.warn(format!(
                            "[防旧盖新保护] 云端版本较新，已跳过本机旧版覆盖：{}",
                            rel
                        ));
                    }
                } else if is_bidi {
                    files_to_conflict.push((rel.clone(), ritem.clone()));
                    total_bytes += lmeta.size + rsize;
                } else {
                    files_to_update.push((rel.clone(), ritem.id.clone()));
                    total_bytes += lmeta.size;
                }
            }
            (Some(base), Some(ritem)) => {
                let local_changed =
                    !meta_matches(lmeta.size, lmeta.mtime_ms, base.local_size, base.local_mtime_ms);
                let remote_changed = !remote_matches_baseline(ritem, base);

                if !local_changed && !remote_changed {
                    next_baseline.files.insert(rel.clone(), base.clone());
                } else if local_changed && !remote_changed {
                    files_to_update.push((rel.clone(), ritem.id.clone()));
                    total_bytes += lmeta.size;
                } else if !local_changed && remote_changed {
                    if is_bidi {
                        files_to_pull.push((rel.clone(), ritem.clone()));
                        total_bytes += remote_item_size(ritem);
                    } else {
                        next_baseline.files.insert(rel.clone(), base.clone());
                        protected_count += 1;
                        opts.logger.warn(format!(
                            "[防旧盖新保护] 另一台设备更新了云端文件，已保护不被本机旧版覆盖：{}",
                            rel
                        ));
                    }
                } else if local_matches_remote(&local_path, lmeta, ritem) {
                    next_baseline.files.insert(
                        rel.clone(),
                        BaselineEntry {
                            local_size: lmeta.size,
                            local_mtime_ms: lmeta.mtime_ms,
                            remote_size: remote_item_size(ritem),
                            remote_mtime_ms: remote_item_mtime_ms(ritem),
                            remote_md5: ritem.md5_checksum.clone(),
                        },
                    );
                } else {
                    files_to_conflict.push((rel.clone(), ritem.clone()));
                    total_bytes += lmeta.size + remote_item_size(ritem);
                }
            }
        }
    }

    // 2. Inspect remote-only files
    for (rel, ritem) in &remote_files {
        if local_tree.files.contains_key(rel) {
            continue;
        }
        match prev_baseline.files.get(rel) {
            None => {
                if is_bidi {
                    files_to_pull.push((rel.clone(), ritem.clone()));
                    total_bytes += remote_item_size(ritem);
                } else {
                    opts.logger.debug(format!(
                        "[多端保护] 云端存在本机未见过的文件，已保留不删除：{}",
                        rel
                    ));
                }
            }
            Some(base) => {
                if next_baseline.kept_remote_paths.contains(rel) {
                    continue;
                }
                if !remote_matches_baseline(ritem, base) {
                    if is_bidi {
                        files_to_pull.push((rel.clone(), ritem.clone()));
                        total_bytes += remote_item_size(ritem);
                    } else {
                        protected_count += 1;
                        opts.logger.warn(format!(
                            "[多端保护] 本机缺失但云端已有新修改，已保留云端版本：{}",
                            rel
                        ));
                    }
                } else {
                    candidate_remote_deletes.push((rel.clone(), ritem.id.clone()));
                }
            }
        }
    }

    // 3. Non-blocking Bulk Delete Guard
    let mut pending_delete_warning: Option<PendingDeleteWarning> = None;
    let files_to_delete: Vec<(String, String)>;

    if opts.bulk_delete_guard_enabled
        && !opts.force_allow_bulk_delete
        && !candidate_remote_deletes.is_empty()
    {
        let total_remote = remote_files.len().max(1);
        let ratio_pct = (candidate_remote_deletes.len() * 100) / total_remote;
        let exceeds_count = candidate_remote_deletes.len() >= opts.bulk_delete_threshold;
        let exceeds_ratio = candidate_remote_deletes.len() >= 3
            && ratio_pct >= opts.bulk_delete_ratio_percent as usize;

        if exceeds_count || exceeds_ratio {
            let all_paths: Vec<String> = candidate_remote_deletes
                .iter()
                .map(|(p, _)| p.clone())
                .collect();
            let warning = PendingDeleteWarning {
                pair_id: opts.pair.id.clone(),
                pair_name: opts.pair.name.clone(),
                delete_count: all_paths.len(),
                total_remote_files: remote_files.len(),
                sample_paths: all_paths.iter().take(8).cloned().collect(),
                all_paths,
                created_at: Utc::now().to_rfc3339(),
            };
            opts.logger.warn(format!(
                "[防误删护栏] 云端任务「{}」检测到 {} 个本机曾同步过的文件已消失（占比 {}%），已挂起删除待确认；其余新增与更新将继续同步。",
                opts.pair.name,
                candidate_remote_deletes.len(),
                ratio_pct
            ));
            for (rel, _) in &candidate_remote_deletes {
                if let Some(base) = prev_baseline.files.get(rel) {
                    next_baseline.files.insert(rel.clone(), base.clone());
                }
            }
            pending_delete_warning = Some(warning);
            files_to_delete = Vec::new();
        } else {
            files_to_delete = candidate_remote_deletes;
        }
    } else {
        files_to_delete = candidate_remote_deletes;
    }

    for (rel, _) in &files_to_delete {
        remaining_remote_files.remove(rel);
    }
    for rel in &files_to_add {
        remaining_remote_files.insert(rel.clone());
    }

    let mut dirs_to_delete: Vec<(String, String)> = if pending_delete_warning.is_some() {
        Vec::new()
    } else {
        remote_dirs
            .iter()
            .filter(|(rel, _)| {
                prev_baseline.dirs.contains(*rel)
                    && !local_tree.dirs.contains(*rel)
                    && !remaining_remote_files
                        .iter()
                        .any(|f| f.starts_with(&format!("{rel}/")))
            })
            .map(|(rel, id)| (rel.clone(), id.clone()))
            .collect()
    };
    dirs_to_delete.sort_by(|a, b| b.0.matches('/').count().cmp(&a.0.matches('/').count()));

    let total_ops = dirs_to_create.len()
        + files_to_add.len()
        + files_to_update.len()
        + files_to_pull.len()
        + files_to_conflict.len()
        + local_files_to_delete.len()
        + files_to_delete.len()
        + dirs_to_delete.len();

    let mut completed_ops = 0usize;
    let mut bytes_transferred = 0u64;
    let mut added = 0usize;
    let mut updated = 0usize;
    let mut deleted = 0usize;
    let mut pulled = 0usize;
    let mut folders_created = 0usize;
    let mut folders_deleted = 0usize;
    let started = Instant::now();

    let make_progress = |phase: &str,
                         file: &str,
                         done_ops: usize,
                         done_bytes: u64,
                         add_c: usize,
                         upd_c: usize,
                         del_c: usize|
     -> SyncProgress {
        let elapsed = started.elapsed().as_secs_f64().max(0.05);
        let speed = (done_bytes as f64 / elapsed) as u64;
        let percent = if total_ops == 0 {
            100
        } else {
            ((done_ops * 100) / total_ops).min(100) as u8
        };
        SyncProgress {
            phase: phase.to_string(),
            current_pair: opts.pair.name.clone(),
            current_file: file.to_string(),
            completed_ops: done_ops,
            total_ops,
            percent,
            bytes_transferred: done_bytes,
            total_bytes,
            speed_bytes_per_sec: speed,
            added_count: add_c,
            updated_count: upd_c,
            deleted_count: del_c,
        }
    };

    let make_activity = |action: &str,
                         rel: &str,
                         local_path: Option<PathBuf>,
                         size: Option<u64>,
                         message: Option<String>| {
        SyncActivityItem {
            id: format!("{:x}", rand::random::<u64>()),
            timestamp: Utc::now().to_rfc3339(),
            pair_name: opts.pair.name.clone(),
            action: action.to_string(),
            relative_path: rel.to_string(),
            local_full_path: local_path.map(|p| p.to_string_lossy().to_string()),
            size_bytes: size,
            message,
        }
    };

    let parent_id_for = |rel: &str, dirs_map: &BTreeMap<String, String>| -> String {
        match rel.rfind('/') {
            None => root_folder_id.clone(),
            Some(idx) => dirs_map
                .get(&rel[..idx])
                .cloned()
                .unwrap_or_else(|| root_folder_id.clone()),
        }
    };

    // Execute 1: Create remote folders
    for rel_dir in &dirs_to_create {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let name = rel_dir.rsplit('/').next().unwrap_or(rel_dir);
        let parent_id = parent_id_for(rel_dir, &remote_dirs);
        let id = client.find_or_create_folder(name, &parent_id).await?;
        remote_dirs.insert(rel_dir.clone(), id);
        folders_created += 1;
        completed_ops += 1;
        opts.logger.info(format!("[云端目录新增] {}", rel_dir));
        on_activity(make_activity(
            "folder_created",
            rel_dir,
            Some(canon_local.join(rel_dir)),
            None,
            None,
        ));
        on_progress(make_progress(
            "uploading",
            rel_dir,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
    }

    // Execute 2: Upload new files
    for rel in &files_to_add {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let src = canon_local.join(rel);
        if !src.exists() {
            completed_ops += 1;
            continue;
        }
        on_progress(make_progress(
            "uploading",
            rel,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let parent_id = parent_id_for(rel, &remote_dirs);
        let sz = client.upload_file(&src, name, &parent_id, None).await?;
        if let Some(lm) = read_local_meta(&src) {
            let md5 = compute_md5(&src).ok();
            next_baseline.files.insert(
                rel.clone(),
                BaselineEntry {
                    local_size: lm.size,
                    local_mtime_ms: lm.mtime_ms,
                    remote_size: lm.size,
                    remote_mtime_ms: lm.mtime_ms,
                    remote_md5: md5,
                },
            );
        }
        bytes_transferred += sz;
        added += 1;
        completed_ops += 1;
        opts.logger.info(format!("[云端新增上传] {} ({} B)", rel, sz));
        on_activity(make_activity("added", rel, Some(src), Some(sz), None));
        on_progress(make_progress(
            "uploading",
            rel,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
    }

    // Execute 3: Update modified files
    for (rel, file_id) in &files_to_update {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let src = canon_local.join(rel);
        if !src.exists() {
            completed_ops += 1;
            continue;
        }
        on_progress(make_progress(
            "uploading",
            rel,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let parent_id = parent_id_for(rel, &remote_dirs);
        let sz = client
            .upload_file(&src, name, &parent_id, Some(file_id))
            .await?;
        if let Some(lm) = read_local_meta(&src) {
            let md5 = compute_md5(&src).ok();
            next_baseline.files.insert(
                rel.clone(),
                BaselineEntry {
                    local_size: lm.size,
                    local_mtime_ms: lm.mtime_ms,
                    remote_size: lm.size,
                    remote_mtime_ms: lm.mtime_ms,
                    remote_md5: md5,
                },
            );
        }
        bytes_transferred += sz;
        updated += 1;
        completed_ops += 1;
        opts.logger.info(format!("[云端更新上传] {} ({} B)", rel, sz));
        on_activity(make_activity("updated", rel, Some(src), Some(sz), None));
        on_progress(make_progress(
            "uploading",
            rel,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
    }

    // Execute 4: Pull newer/new remote files (Bidirectional mode)
    for (rel, ritem) in &files_to_pull {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let dst = canon_local.join(rel);
        let sz = client.download_file(&ritem.id, &dst).await?;
        let rmtime = remote_item_mtime_ms(ritem);
        apply_remote_mtime(&dst, rmtime);
        if let Some(lm) = read_local_meta(&dst) {
            next_baseline.files.insert(
                rel.clone(),
                BaselineEntry {
                    local_size: lm.size,
                    local_mtime_ms: lm.mtime_ms,
                    remote_size: remote_item_size(ritem),
                    remote_mtime_ms: rmtime,
                    remote_md5: ritem.md5_checksum.clone(),
                },
            );
        }
        bytes_transferred += sz;
        pulled += 1;
        completed_ops += 1;
        opts.logger
            .info(format!("[双向云端拉回本机] {} ({} B)", rel, sz));
        on_activity(make_activity("pulled", rel, Some(dst), Some(sz), None));
    }

    // Execute 5: Conflict resolution without data loss
    for (rel, ritem) in &files_to_conflict {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        let local_path = canon_local.join(rel);
        let Some(lm) = read_local_meta(&local_path) else {
            completed_ops += 1;
            continue;
        };
        let rmtime = remote_item_mtime_ms(ritem);
        let conflict_rel = make_conflict_copy_path(rel);
        let conflict_local = canon_local.join(&conflict_rel);
        let conflict_name = conflict_rel.rsplit('/').next().unwrap_or(&conflict_rel);
        let parent_id = parent_id_for(rel, &remote_dirs);

        if lm.mtime_ms >= rmtime {
            // Download older remote as conflict copy, upload conflict copy + newer local
            let _ = client.download_file(&ritem.id, &conflict_local).await?;
            apply_remote_mtime(&conflict_local, rmtime);
            let _ = client
                .upload_file(&conflict_local, conflict_name, &parent_id, None)
                .await?;
            let name = rel.rsplit('/').next().unwrap_or(rel);
            let sz = client
                .upload_file(&local_path, name, &parent_id, Some(&ritem.id))
                .await?;
            updated += 1;
            bytes_transferred += sz;
            if let Some(nlm) = read_local_meta(&local_path) {
                next_baseline.files.insert(
                    rel.clone(),
                    BaselineEntry {
                        local_size: nlm.size,
                        local_mtime_ms: nlm.mtime_ms,
                        remote_size: nlm.size,
                        remote_mtime_ms: nlm.mtime_ms,
                        remote_md5: compute_md5(&local_path).ok(),
                    },
                );
            }
            on_activity(make_activity(
                "conflict",
                rel,
                Some(conflict_local.clone()),
                Some(sz),
                Some(format!("已保留云端冲突副本：{conflict_rel}")),
            ));
        } else {
            // Save local copy as conflict copy, upload it, and (if bidi) pull newer remote
            if let Some(p) = conflict_local.parent() {
                let _ = fs::create_dir_all(p);
            }
            let _ = fs::copy(&local_path, &conflict_local);
            let _ = client
                .upload_file(&conflict_local, conflict_name, &parent_id, None)
                .await?;
            if is_bidi {
                let sz = client.download_file(&ritem.id, &local_path).await?;
                apply_remote_mtime(&local_path, rmtime);
                pulled += 1;
                bytes_transferred += sz;
                if let Some(nlm) = read_local_meta(&local_path) {
                    next_baseline.files.insert(
                        rel.clone(),
                        BaselineEntry {
                            local_size: nlm.size,
                            local_mtime_ms: nlm.mtime_ms,
                            remote_size: remote_item_size(ritem),
                            remote_mtime_ms: rmtime,
                            remote_md5: ritem.md5_checksum.clone(),
                        },
                    );
                }
            }
            on_activity(make_activity(
                "conflict",
                rel,
                Some(conflict_local.clone()),
                None,
                Some(format!("已保留本机冲突副本：{conflict_rel}")),
            ));
        }
        if let Some(clm) = read_local_meta(&conflict_local) {
            next_baseline.files.insert(
                conflict_rel.clone(),
                BaselineEntry {
                    local_size: clm.size,
                    local_mtime_ms: clm.mtime_ms,
                    remote_size: clm.size,
                    remote_mtime_ms: clm.mtime_ms,
                    remote_md5: compute_md5(&conflict_local).ok(),
                },
            );
        }
        opts.logger.warn(format!(
            "[冲突保护] 两端均修改了 {}，已保留冲突副本 {}",
            rel, conflict_rel
        ));
        completed_ops += 1;
    }

    // Execute 6: Bidirectional propagation of remote deletion to local unchanged file
    for rel in &local_files_to_delete {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        delete_path_with_policy(&canon_local.join(rel), opts.delete_policy, false)?;
        deleted += 1;
        completed_ops += 1;
        opts.logger.info(format!("[双向同步删除本机] {}", rel));
        on_activity(make_activity("deleted", rel, None, None, None));
    }

    // Execute 7: Delete remote files removed locally
    for (rel, file_id) in &files_to_delete {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        client.delete_remote(file_id, opts.delete_policy).await?;
        deleted += 1;
        completed_ops += 1;
        opts.logger.info(format!("[云端同步删除] {}", rel));
        on_activity(make_activity("deleted", rel, None, None, None));
        on_progress(make_progress(
            "deleting",
            rel,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
    }

    // Execute 8: Delete remote folders removed locally
    for (rel_dir, folder_id) in &dirs_to_delete {
        if opts.cancel_flag.load(Ordering::Relaxed) {
            return Err("同步已取消".to_string());
        }
        client.delete_remote(folder_id, opts.delete_policy).await?;
        folders_deleted += 1;
        completed_ops += 1;
        opts.logger.info(format!("[云端同步删除目录] {}", rel_dir));
        on_activity(make_activity("folder_deleted", rel_dir, None, None, None));
        on_progress(make_progress(
            "deleting",
            rel_dir,
            completed_ops,
            bytes_transferred,
            added,
            updated,
            deleted,
        ));
    }

    for d in &local_tree.dirs {
        next_baseline.dirs.insert(d.clone());
    }
    if pending_delete_warning.is_some() {
        for d in &prev_baseline.dirs {
            if remote_dirs.contains_key(d) {
                next_baseline.dirs.insert(d.clone());
            }
        }
    }

    // Execute 9: Optional AI Pullback
    let mut pullback_count = 0usize;
    if opts.ai_pullback_enabled && !opts.ai_pullback_subfolder.is_empty() {
        let children = client.list_children(&root_folder_id).await.unwrap_or_default();
        if let Some(pb_folder) = children
            .into_iter()
            .find(|c| c.mime_type == FOLDER_MIME && c.name == opts.ai_pullback_subfolder)
        {
            let pb_ignore = IgnoreMatcher::new(&[], vec![], 0);
            if let Ok((_, pb_files)) = client.scan_remote_tree(&pb_folder.id, &pb_ignore).await {
                let local_pb_root = canon_local.join(opts.ai_pullback_subfolder);
                for (rel, ritem) in pb_files {
                    let dst = local_pb_root.join(&rel);
                    let rsize = remote_item_size(&ritem);
                    let needs = match fs::metadata(&dst) {
                        Err(_) => true,
                        Ok(lmeta) => lmeta.len() != rsize,
                    };
                    if needs {
                        if let Ok(sz) = client.download_file(&ritem.id, &dst).await {
                            pullback_count += 1;
                            let display = format!("{}/{}", opts.ai_pullback_subfolder, rel);
                            opts.logger
                                .info(format!("[AI 润色云端回传] {} ({} B)", display, sz));
                            on_activity(make_activity(
                                "pullback",
                                &display,
                                Some(dst),
                                Some(sz),
                                None,
                            ));
                        }
                    }
                }
            }
        }
    }

    let _ = opts.baseline_store.save_pair(&opts.pair.id, next_baseline);

    on_progress(make_progress(
        "finalizing",
        "",
        total_ops,
        bytes_transferred,
        added,
        updated,
        deleted,
    ));

    Ok(PairSyncResult {
        added,
        updated,
        deleted,
        pulled,
        archived: 0,
        protected: protected_count,
        folders_created,
        folders_deleted,
        pullback_count,
        tracked_files: local_tree.files.len(),
        tracked_folders: local_tree.dirs.len(),
        bytes_transferred,
        pending_delete: pending_delete_warning,
    })
}

