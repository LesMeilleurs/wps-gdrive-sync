(() => {
  const api = window.wpsSync;
  let currentConfig = null;
  let currentState = null;
  let selectedMode = "local_folder";
  let allLogs = [];

  const $ = (id) => document.getElementById(id);

  // Navigation
  function switchTab(tabName) {
    document.querySelectorAll(".nav-tab").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.tab === tabName);
    });
    document.querySelectorAll(".tab-panel").forEach((panel) => {
      panel.classList.toggle("active", panel.id === `panel-${tabName}`);
    });
    if (tabName === "logs") {
      void loadLogs();
    }
  }

  document.querySelectorAll(".nav-tab").forEach((btn) => {
    btn.addEventListener("click", () => switchTab(btn.dataset.tab));
  });

  function formatBytes(bytes) {
    if (!bytes || bytes <= 0) return "0 B";
    const units = ["B", "KB", "MB", "GB"];
    let idx = 0;
    let val = bytes;
    while (val >= 1024 && idx < units.length - 1) {
      val /= 1024;
      idx++;
    }
    return `${val.toFixed(idx === 0 ? 0 : 1)} ${units[idx]}`;
  }

  function formatTime(iso) {
    if (!iso) return "尚未同步";
    const d = new Date(iso);
    const pad = (n) => String(n).padStart(2, "0");
    return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  }

  const STATUS_TITLES = {
    idle: "已同步",
    scanning: "正在扫描差异",
    syncing: "正在同步",
    paused: "同步已暂停",
    paused_low_data: "低数据模式已暂停",
    offline: "当前离线",
    unconfigured: "等待配置目录",
    error: "同步出错",
  };

  const ACTION_LABELS = {
    added: "+ 新增",
    updated: "↻ 更新",
    deleted: "− 删除",
    folder_created: "+ 目录",
    folder_deleted: "− 目录",
    error: "! 错误",
  };

  function renderState(state) {
    currentState = state;
    const dot = $("statusDot");
    dot.className = `status-dot ${state.status}`;
    $("statusTitle").textContent = STATUS_TITLES[state.status] || state.status;
    $("statusMessage").textContent = state.statusMessage || "";

    const btnSync = $("btnSyncNow");
    btnSync.disabled = state.status === "syncing" || state.status === "scanning";
    btnSync.textContent =
      state.status === "syncing" || state.status === "scanning" ? "同步中..." : "立即同步";

    // Progress
    const p = state.progress;
    const pct = state.status === "idle" && state.stats.lastSyncAt ? 100 : p.percent || 0;
    $("progressPct").textContent = `${pct}%`;
    $("progressFill").style.width = `${pct}%`;
    $("progressFile").textContent =
      p.currentFile || (state.status === "idle" ? state.stats.lastSummary : state.statusMessage);
    $("cntAdded").textContent = String(p.addedCount || 0);
    $("cntUpdated").textContent = String(p.updatedCount || 0);
    $("cntDeleted").textContent = String(p.deletedCount || 0);
    $("cntOps").textContent =
      p.totalOps > 0
        ? `${p.completedOps} / ${p.totalOps} 项 (${formatBytes(p.bytesTransferred)})`
        : "空闲";

    // Error banner
    const errBanner = $("errorBanner");
    if (state.lastError) {
      errBanner.textContent = `错误详情：${state.lastError}`;
      errBanner.classList.remove("hidden");
    } else {
      errBanner.classList.add("hidden");
    }

    // Stats
    $("statFiles").textContent = String(state.stats.trackedFiles);
    $("statFolders").textContent = String(state.stats.trackedFolders);
    $("statLastSync").textContent = formatTime(state.stats.lastSyncAt);

    const netText = !state.network.online
      ? "离线"
      : state.network.lowDataMode
      ? "低数据 / 计费模式"
      : "正常网络";
    $("statNetwork").textContent = netText;
    $("settingsNetStatus").textContent = `当前网络：${netText}`;

    // Mapping paths
    $("mapLocalPath").textContent = currentConfig?.localWpsDir || "尚未选择本地 WPS 目录";
    $("mapTargetPath").textContent = state.targetDisplayPath;

    // Activities
    const list = $("activityList");
    if (!state.activities || state.activities.length === 0) {
      list.innerHTML =
        '<div class="empty-state">暂无同步变更记录。文件新增、修改或删除后会实时显示在这里。</div>';
    } else {
      list.innerHTML = "";
      for (const act of state.activities) {
        const row = document.createElement("div");
        row.className = "activity-item";

        const pill = document.createElement("span");
        pill.className = `act-pill act-${act.action}`;
        pill.textContent = ACTION_LABELS[act.action] || act.action;

        const pathEl = document.createElement("span");
        pathEl.className = "act-path";
        pathEl.textContent = act.relativePath || act.message || "";
        pathEl.title = act.relativePath || act.message || "";

        const meta = document.createElement("span");
        meta.className = "act-meta";
        const parts = [];
        if (typeof act.sizeBytes === "number" && act.sizeBytes > 0) {
          parts.push(formatBytes(act.sizeBytes));
        }
        parts.push(formatTime(act.timestamp));
        meta.textContent = parts.join(" · ");

        row.append(pill, pathEl, meta);
        list.appendChild(row);
      }
    }
  }

  function updateModePanels(mode) {
    selectedMode = mode;
    document.querySelectorAll("#modeSegmented .seg-btn").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.mode === mode);
    });
    $("modeLocalPanel").classList.toggle("hidden", mode !== "local_folder");
    $("modeApiPanel").classList.toggle("hidden", mode !== "google_api");
    updateLocalTargetPreview();
  }

  function updateLocalTargetPreview() {
    const root = $("inputGdriveLocalRoot").value.trim();
    const sub = $("inputGdriveSubfolder").value.trim() || "WPS Docs";
    if (!root) {
      $("previewLocalTarget").textContent = `<未选择 Google Drive 根目录>/${sub}`;
    } else {
      const sep = root.includes("\\") ? "\\" : "/";
      const cleanRoot = root.replace(/[\\/]+$/, "");
      const cleanSub = sub.replace(/\\/g, "/").split("/").filter(Boolean).join(sep);
      $("previewLocalTarget").textContent = `${cleanRoot}${sep}${cleanSub}`;
    }
  }

  function renderConfig(cfg) {
    currentConfig = cfg;
    $("toggleSyncEnabled").checked = Boolean(cfg.syncEnabled);
    $("toggleLowDataSync").checked = Boolean(cfg.syncInLowDataMode);
    $("toggleLaunchAtLogin").checked = Boolean(cfg.launchAtLogin);

    $("inputLocalWpsDir").value = cfg.localWpsDir || "";
    $("inputGdriveSubfolder").value = cfg.gdriveSubfolder || "WPS Docs";
    $("inputGdriveLocalRoot").value = cfg.gdriveLocalRoot || "";
    $("inputClientId").value = cfg.googleApi?.clientId || "";
    $("inputClientSecret").value = cfg.googleApi?.clientSecret || "";

    const connected = Boolean(cfg.googleApi?.refreshToken);
    $("apiStatusText").textContent = connected
      ? `已连接 Google Drive：${cfg.googleApi.accountEmail || "已授权"}`
      : "未连接 Google Drive 账号";
    $("btnDisconnectGoogle").classList.toggle("hidden", !connected);

    updateModePanels(cfg.gdriveMode || "local_folder");
    if (currentState) {
      $("mapLocalPath").textContent = cfg.localWpsDir || "尚未选择本地 WPS 目录";
    }
  }

  function showToast(text, isError = false) {
    const el = $("saveToast");
    el.textContent = text;
    el.style.color = isError ? "var(--danger)" : "var(--success)";
    setTimeout(() => {
      if (el.textContent === text) el.textContent = "";
    }, 4000);
  }

  // Logs rendering
  function renderLogs() {
    const levelFilter = $("logLevelFilter").value;
    const query = $("logSearchInput").value.trim().toLowerCase();
    const viewer = $("logViewer");
    viewer.innerHTML = "";

    const filtered = allLogs.filter((entry) => {
      if (levelFilter !== "ALL" && entry.level !== levelFilter) return false;
      if (query && !entry.message.toLowerCase().includes(query)) return false;
      return true;
    });

    if (filtered.length === 0) {
      viewer.innerHTML = '<div class="empty-state">暂无匹配的日志记录</div>';
      return;
    }

    const frag = document.createDocumentFragment();
    for (const entry of filtered) {
      const line = document.createElement("div");
      line.className = "log-line";
      const ts = document.createElement("span");
      ts.className = "log-ts";
      ts.textContent = entry.timestamp;
      const lvl = document.createElement("span");
      lvl.className = `log-lvl ${entry.level}`;
      lvl.textContent = entry.level;
      const msg = document.createElement("span");
      msg.textContent = entry.message;
      line.append(ts, lvl, msg);
      frag.appendChild(line);
    }
    viewer.appendChild(frag);
    viewer.scrollTop = viewer.scrollHeight;
  }

  async function loadLogs() {
    allLogs = await api.getLogs(500);
    renderLogs();
  }

  // Wire up events
  $("btnSyncNow").addEventListener("click", () => {
    void api.triggerSync();
  });

  $("btnOpenLocalDir").addEventListener("click", () => {
    if (currentConfig?.localWpsDir) {
      void api.openLocalFolder(currentConfig.localWpsDir);
    } else {
      switchTab("settings");
    }
  });

  $("btnGoSettings").addEventListener("click", () => switchTab("settings"));
  $("btnQuickViewLogs").addEventListener("click", () => switchTab("logs"));
  $("btnViewLogsFromSettings").addEventListener("click", () => switchTab("logs"));
  $("btnRevealLogFromSettings").addEventListener("click", () => void api.revealLogFile());
  $("btnRevealLog").addEventListener("click", () => void api.revealLogFile());

  $("toggleSyncEnabled").addEventListener("change", async (e) => {
    const updated = await api.updateConfig({ syncEnabled: e.target.checked });
    renderConfig(updated);
  });

  $("toggleLowDataSync").addEventListener("change", async (e) => {
    const updated = await api.updateConfig({ syncInLowDataMode: e.target.checked });
    renderConfig(updated);
  });

  $("toggleLaunchAtLogin").addEventListener("change", async (e) => {
    const updated = await api.updateConfig({ launchAtLogin: e.target.checked });
    renderConfig(updated);
  });

  $("btnRefreshNet").addEventListener("click", async () => {
    await api.refreshNetwork();
  });

  document.querySelectorAll("#modeSegmented .seg-btn").forEach((btn) => {
    btn.addEventListener("click", () => updateModePanels(btn.dataset.mode));
  });

  $("inputGdriveLocalRoot").addEventListener("input", updateLocalTargetPreview);
  $("inputGdriveSubfolder").addEventListener("input", updateLocalTargetPreview);

  $("btnPickWpsDir").addEventListener("click", async () => {
    const picked = await api.pickDirectory("选择本机 WPS 云文档同步目录");
    if (picked) {
      $("inputLocalWpsDir").value = picked;
    }
  });

  $("btnAutoDetectWps").addEventListener("click", async () => {
    const res = await api.detectPaths();
    if (res.wpsCandidates.length > 0) {
      $("inputLocalWpsDir").value = res.wpsCandidates[0];
      showToast(`已自动检测到 WPS 目录：${res.wpsCandidates[0]}`);
    } else {
      showToast("未自动检测到常见 WPS 目录，请手动选择", true);
    }
  });

  $("btnPickGdriveRoot").addEventListener("click", async () => {
    const picked = await api.pickDirectory("选择 Google Drive 桌面端根目录");
    if (picked) {
      $("inputGdriveLocalRoot").value = picked;
      updateLocalTargetPreview();
    }
  });

  $("btnAutoDetectGdrive").addEventListener("click", async () => {
    const res = await api.detectPaths();
    if (res.gdriveCandidates.length > 0) {
      $("inputGdriveLocalRoot").value = res.gdriveCandidates[0];
      updateLocalTargetPreview();
      showToast(`已检测到 Google Drive 目录：${res.gdriveCandidates[0]}`);
    } else {
      showToast("未检测到 Google Drive 桌面端目录，可手动选择或切换 API 直连", true);
    }
  });

  $("btnImportCreds").addEventListener("click", async () => {
    try {
      const creds = await api.importGoogleCredentials();
      if (creds) {
        $("inputClientId").value = creds.clientId;
        $("inputClientSecret").value = creds.clientSecret;
        showToast("已导入 OAuth Client ID 与 Secret，请点击浏览器授权登录");
      }
    } catch (err) {
      showToast(err.message || "导入失败", true);
    }
  });

  $("btnAuthorizeGoogle").addEventListener("click", async () => {
    const clientId = $("inputClientId").value.trim();
    const clientSecret = $("inputClientSecret").value.trim();
    if (!clientId || !clientSecret) {
      showToast("请先填写或导入 Client ID 与 Client Secret", true);
      return;
    }
    const btn = $("btnAuthorizeGoogle");
    btn.disabled = true;
    btn.textContent = "等待浏览器授权...";
    try {
      const res = await api.authorizeGoogle(clientId, clientSecret);
      if (res.ok) {
        showToast(`授权成功：${res.email || "Google Drive 已连接"}`);
        renderConfig(await api.getConfig());
      } else {
        showToast(res.error || "授权失败", true);
      }
    } finally {
      btn.disabled = false;
      btn.textContent = "浏览器授权登录 Google";
    }
  });

  $("btnDisconnectGoogle").addEventListener("click", async () => {
    const updated = await api.disconnectGoogle();
    renderConfig(updated);
    showToast("已断开 Google 账号授权");
  });

  $("btnSavePaths").addEventListener("click", async () => {
    const patch = {
      localWpsDir: $("inputLocalWpsDir").value.trim(),
      gdriveSubfolder: $("inputGdriveSubfolder").value.trim() || "WPS Docs",
      gdriveMode: selectedMode,
      gdriveLocalRoot: $("inputGdriveLocalRoot").value.trim(),
      googleApi: {
        ...(currentConfig?.googleApi || {
          clientId: "",
          clientSecret: "",
          refreshToken: "",
          accountEmail: "",
        }),
        clientId: $("inputClientId").value.trim(),
        clientSecret: $("inputClientSecret").value.trim(),
      },
    };
    const updated = await api.updateConfig(patch);
    renderConfig(updated);
    showToast("设置已保存并开始同步");
  });

  $("logLevelFilter").addEventListener("change", renderLogs);
  $("logSearchInput").addEventListener("input", renderLogs);
  $("btnRefreshLogs").addEventListener("click", () => void loadLogs());
  $("btnClearLogs").addEventListener("click", async () => {
    await api.clearLogs();
    await loadLogs();
  });

  // Subscriptions
  api.onStateChange((state) => renderState(state));
  api.onLogEntry((entry) => {
    allLogs.push(entry);
    if (allLogs.length > 1000) allLogs.shift();
    if ($("panel-logs").classList.contains("active")) {
      renderLogs();
    }
  });
  api.onNavigate((tab) => switchTab(tab));

  // Initial load
  async function init() {
    const info = await api.getAppInfo();
    document.body.classList.add(`platform-${info.platform}`);
    $("appVersionSub").textContent = `v${info.version} · 真镜像实时同步`;
    $("logFilePathBar").textContent = `日志文件：${info.logFilePath}`;

    const cfg = await api.getConfig();
    renderConfig(cfg);
    const state = await api.getState();
    renderState(state);
  }

  void init();
})();
