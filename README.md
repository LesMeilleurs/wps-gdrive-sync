# WPS Drive Sync

跨平台桌面端托盘应用（**macOS** + **Windows 11 x64**），将本机 WPS 云文档本地同步目录与 Google Drive 进行**真镜像实时同步**，保持完全一致的文件夹结构。

## 核心功能

- **托盘图标 + 图形化进度界面**：常驻 macOS 顶部菜单栏与 Windows 11 系统托盘，点击图标即可查看实时同步进度、当前同步文件、统计概览与最近同步记录。
- **真镜像同步（新增 / 修改 / 删除全同步）**：
  - 本机 WPS 目录新增或修改的文件实时同步到 Google Drive；
  - 本机 WPS 删除的文件和目录同步从 Google Drive 删除；
  - 自动跳过 `~$*`、`.~*`、`*.tmp`、`.DS_Store`、`Thumbs.db` 等临时锁文件；
  - 文件夹层级结构 1:1 保持一致，默认同步到 Google Drive 下的 **`WPS Docs`** 子文件夹，并可在设置里随时修改。
- **完善的控制开关**：
  - **同步开关**：一键暂停或恢复实时监听与同步；
  - **低数据模式下仍然保持同步（默认开启）**：原生检测 macOS「低数据模式 / 个人热点」（`Network.framework` `nw_path_is_constrained`）与 Windows 11「按流量计费的连接」（WinRT `ConnectionCost`）；
  - **开机自启动开关**：随系统登录自动在后台托盘运行；
  - **查看同步日志**：内置可视化实时日志查看器，支持级别筛选、关键词搜索及一键打开 `sync.log`。
- **两种 Google Drive 连接方式**：
  1. **Google Drive 桌面端目录（推荐，免配置）**：自动检测 macOS `~/Library/CloudStorage/GoogleDrive-*/My Drive` 或 Windows `G:\我的云端硬盘`，零配置即用。
  2. **Google Drive API 云端直连**：内置 OAuth 2.0 (PKCE) 浏览器授权，支持导入 Google Cloud `credentials.json`，无需安装 Google Drive 桌面端。

---

## 安装与使用

### 1. 从 GitHub Releases 下载安装包

前往本仓库的 [Releases 页面](https://github.com/LesMeilleurs/wps-gdrive-sync/releases)：

- **macOS (Apple Silicon M1/M2/M3/M4)**：下载 `WPS-Drive-Sync-*-macOS-arm64.dmg`
- **macOS (Intel)**：下载 `WPS-Drive-Sync-*-macOS-x64.dmg`
- **Windows 11 (x64)**：下载 `WPS-Drive-Sync-*-Windows-x64-Setup.exe`（安装版）或 `WPS-Drive-Sync-*-Windows-x64-Portable.exe`（免安装便携版）

> **macOS 首次打开提示**：开源构建未经过付费 Apple Developer 证书公证。将 `WPS Drive Sync.app` 拖入「应用程序」后，若系统提示无法打开，请在终端执行一次：
> ```bash
> xattr -cr "/Applications/WPS Drive Sync.app"
> ```
> 然后正常双击打开即可。

### 2. 配置同步目录

1. 打开 **WPS 客户端**，将需要同步的云文档文件夹开启本地同步。
2. 打开 **WPS Drive Sync** → 点击顶部「设置」：
   - 点击「自动检测」或「选择文件夹」指定本机 WPS 同步目录；
   - 确认 Google Drive 目标子文件夹（默认为 `WPS Docs`，支持改为如 `Work/WPS Docs`）；
   - 选择「Google Drive 桌面端目录」点击「自动检测」（或切换「Google Drive API 云端直连」完成 OAuth 登录）；
   - 点击「保存设置并立即同步」。

---

## 本地开发与构建

```bash
npm install
npm test
npm start

# 打包当前平台安装包
npm run dist:mac   # macOS (arm64 + x64)
npm run dist:win   # Windows 11 (x64)
```

## License

[MIT](./LICENSE)
