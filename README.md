# WPS Drive Sync v2.0

基于 **Tauri v2 + Rust** 打造的极轻量跨平台托盘应用（**macOS** + **Windows 11 x64**），安装包仅 **~5–12MB**、后台内存仅 **~15–25MB**，将本机 WPS 云文档同步目录与 Google Drive 进行**真镜像实时同步**。

## 核心特性

### 1. 轻量易部署
- **Rust 原生同步引擎 + 系统原生 WebView**：彻底告别 Electron ~95MB 大包，启动秒开，后台常驻几乎无感。
- **30 秒自动扫描引导**：首次启动一键自动侦测本机 WPS 目录与 Google Drive 桌面端挂载路径。
- **跨设备一键迁移**：支持导出/导入脱敏 JSON 配置，macOS 与 Windows 11 快速复用同步规则。
- **代理支持 & 自动查更新**：内置 HTTP / SOCKS5 代理配置与连通性测试，自动检测 GitHub Releases 新版本。

### 2. 界面友好
- **托盘图标 + 精简/标准双视图**：常驻 macOS 顶部菜单栏与 Windows 11 系统托盘，支持一键切换精简浮窗或完整管理界面；macOS 支持**隐藏 Dock 图标（纯菜单栏驻留）**。
- **字节级流式进度与速率**：实时显示当前文件、传输进度百分比、字节数与实时速率（MB/s）。
- **防误删护栏**：真镜像同步默认开启大批量删除保护（数量或占比超阈值时暂停并弹窗确认），杜绝 WPS 异常清缓存导致云端误删。
- **便捷交互**：支持浅色 / 深色 / 跟随系统主题、桌面通知策略，以及点击最近同步文件直接定位到 Finder / 资源管理器。

### 3. 设置功能齐全
- **全部核心开关**：同步总开关、**低数据模式下仍然保持同步（默认开启）**、开机自启动开关、查看同步日志与一键打开 `sync.log`。
- **多文件夹同步任务**：支持配置多组 `本机 WPS 目录 ↔ Google Drive 子文件夹`（默认 `WPS Docs`，支持自定义多级路径）。
- **双模式对接 Google Drive**：
  1. **Google Drive 桌面端目录（推荐，免配置）**
  2. **Google Drive v3 API 云端直连（内置 OAuth 2.0 PKCE 浏览器授权）**
- **精细化策略**：移入回收站 / 彻底删除可选、自定义 Glob 忽略规则、单文件大小上限（MB）、变更防抖与定时校准、以及可选的 **AI 润色回传目录**（将 Google Drive 中 AI 修改后的文档自动拉回本机 WPS）。

---

## 下载与安装

前往 [GitHub Releases](https://github.com/LesMeilleurs/wps-gdrive-sync/releases) 下载对应版本：

- **macOS (Apple Silicon M1–M4)**：`WPS-Drive-Sync-2.0.0-macOS-arm64.dmg`
- **macOS (Intel)**：`WPS-Drive-Sync-2.0.0-macOS-x64.dmg`
- **Windows 11 (x64 安装版)**：`WPS-Drive-Sync-2.0.0-Windows-x64-Setup.exe`
- **Windows 11 (x64 单文件便携版)**：`WPS-Drive-Sync-2.0.0-Windows-x64-Portable.exe`

> **macOS 首次打开提示**：由于开源构建未经过付费 Apple Developer 证书公证，拖入「应用程序」后若系统提示无法打开，请在终端执行一次：
> ```bash
> xattr -cr "/Applications/WPS Drive Sync.app"
> ```

---

## 本地开发与构建

```bash
# 运行 Rust 核心同步单元测试
cargo test -p sync-core

# 启动开发模式
npm install
npm run dev

# 打包发布版
npm run build
```

## License

[MIT](./LICENSE)
