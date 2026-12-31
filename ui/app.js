(() => {
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;

  let appInfo = null;
  let config = null;
  let state = null;
  let selectedMode = "local_folder";
  let draftPairs = [];
  let allLogs = [];
  let isCompact = false;
  let latestReleaseUrl = "";

  const $ = (id) => document.getElementById(id);

  function switchTab(tab) {
    document.querySelectorAll(".nav-tab").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.tab === tab);
    });
    document.querySelectorAll(".tab-panel").forEach((panel) => {
      panel.classList.toggle("active", panel.id === `panel-${tab}`);
    });
    if (tab === "logs") {
      void loadLogs();
    }
  }

  document.querySelectorAll(".nav-tab").forEach((btn) => {
    btn.addEventListener("click", () => switchTab(btn.dataset.tab));
  });

  function applyTheme(theme) {
    if (theme === "light" || theme === "dark") {
      document.documentElement.setAttribute("data-theme", theme);
    } else {
      document.documentElement.removeAttribute("data-theme");
    }
  }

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
    awaiting_delete_confirm: "防误删护栏待确认",
    offline: "当前离线",
    unconfigured: "等待配置目录",
    error: "同步出错",
  };

  const ACTION_LABELS = {
    added: "+ 新增",
    updated: "↻ 更新",
    archived: "📅 日期归档",
    pulled: "↙ 拉回本机",
    conflict: "⚠ 冲突副本",
    protected: "🛡 已保护",
    deleted: "− 删除",
    folder_created: "+ 目录",
    folder_deleted: "− 目录",
    pullback: "↙ AI回传",
    error: "! 错误",
  };

  const PAIR_MODE_LABELS = {
    wps_bridge: "合并镜像",
    safe_mirror: "安全镜像",
    bidirectional: "双向同步",
    date_archive: "按日期归档",
  };

  const PAIR_MODE_HINTS = {
    wps_bridge: "WPS 本地完整目录 → Drive。禁止回写，缺失至少 24 小时并经三次扫描才可移入回收站。",
    safe_mirror:
      "多端三方快照：只删本机见过且真删的文件；其他电脑新写的文件自动保留不删，云端新版不被旧版覆盖。",
    bidirectional:
      "家庭台式机 ↔ 笔记本无缝协同：自动把云端新增与新版拉回本机；两边同时改自动保留冲突副本。",
    date_archive:
      "专为 WPS 云文档缓存设计：只增不删，按文件日期 YYYY-MM-DD/ 归档备份，绝不触发删除弹窗。",
  };

  const DEFAULT_ALLOWED_EXTENSIONS = [
    "doc", "docx", "wps", "wpt", "rtf", "odt", "dot", "dotx",
    "xls", "xlsx", "xlsm", "xlsb", "et", "ett", "csv", "tsv", "ods",
    "ppt", "pptx", "dps", "dpt", "pps", "ppsx", "odp",
    "pdf", "ceb", "cebx", "ofd",
    "vsd", "vsdx", "vss", "vssx", "vst", "vstx", "vdx", "xmind", "mmap", "pos", "drawio",
    "txt", "md", "markdown",
    "png", "jpg", "jpeg", "gif", "bmp", "webp", "tif", "tiff", "svg", "heic", "heif", "ico",
  ];

  function showToast(msg, isError = false) {
    const el = $("saveToast");
    el.textContent = msg;
    el.style.color = isError ? "var(--danger)" : "var(--success)";
    setTimeout(() => {
      if (el.textContent === msg) el.textContent = "";
    }, 4500);
  }

  function formatTargetPath(pair) {
    if (!config) return pair.gdriveSubfolder;
    const suffix = pair.syncMode === "date_archive" ? " / YYYY-MM-DD" : "";
    if (config.gdriveMode === "google_api") {
      const acct = config.googleApi?.accountEmail ? ` (${config.googleApi.accountEmail})` : "";
      return `Google Drive${acct} / ${pair.gdriveSubfolder}${suffix}`;
    }
    if (!config.gdriveLocalRoot) {
      return `<未选根目录> / ${pair.gdriveSubfolder}${suffix}`;
    }
    const sep = config.gdriveLocalRoot.includes("\\") ? "\\" : "/";
    const root = config.gdriveLocalRoot.replace(/[\\/]+$/, "");
    const sub = pair.gdriveSubfolder.replace(/\\/g, "/").split("/").filter(Boolean).join(sep);
    return `${root}${sep}${sub}${suffix}`;
  }

  function renderMappingsOverview() {
    const container = $("mappingList");
    const badge = $("overviewModeBadge");
    if (badge && config) {
      badge.textContent = config.officeWhitelistEnabled
        ? "多端防误删 · 仅办公文档"
        : "多端防误删 · 全部文件";
    }
    if (!config || !config.pairs || config.pairs.length === 0) {
      container.innerHTML = '<div class="empty-state">尚未配置同步任务</div>';
      return;
    }
    container.innerHTML = "";
    for (const pair of config.pairs) {
      const mode = pair.syncMode || "safe_mirror";
      const item = document.createElement("div");
      item.className = "mapping-item";

      const head = document.createElement("div");
      head.className = "mapping-item-head";
      const titleWrap = document.createElement("span");
      titleWrap.textContent = `${pair.name}${pair.enabled ? "" : "（已停用）"}`;
      const modePill = document.createElement("span");
      modePill.className = `mode-badge mode-${mode}`;
      modePill.textContent = PAIR_MODE_LABELS[mode] || mode;
      titleWrap.appendChild(modePill);

      const openBtn = document.createElement("button");
      openBtn.className = "btn btn-ghost btn-xs";
      openBtn.textContent = "打开本地目录";
      openBtn.disabled = !pair.localWpsDir;
      openBtn.addEventListener("click", () => {
        if (pair.localWpsDir) void invoke("open_path", { path: pair.localWpsDir });
      });
      head.append(titleWrap, openBtn);

      const line1 = document.createElement("div");
      line1.className = "mapping-line";
      line1.innerHTML = `<span class="mapping-tag">${mode === "date_archive" ? "WPS 缓存" : "本机 WPS"}</span>`;
      const p1 = document.createElement("span");
      p1.className = "mapping-path";
      p1.textContent = pair.localWpsDir || "未设置";
      p1.title = pair.localWpsDir || "";
      line1.appendChild(p1);

      const line2 = document.createElement("div");
      line2.className = "mapping-line";
      line2.innerHTML = `<span class="mapping-tag tag-green">Google Drive</span>`;
      const p2 = document.createElement("span");
      p2.className = "mapping-path";
      p2.textContent = formatTargetPath(pair);
      p2.title = p2.textContent;
      line2.appendChild(p2);

      item.append(head, line1, line2);
      container.appendChild(item);
    }
  }

  function renderState(nextState) {
    state = nextState;

    // Onboarding banner
    $("onboardingBanner").classList.toggle("hidden", state.status !== "unconfigured");

    // Non-blocking Bulk Delete Guard banner
    const dgBanner = $("deleteGuardBanner");
    if (state.pendingDelete) {
      const pd = state.pendingDelete;
      $("btnPullDelete").hidden = Boolean(config?.pairs.some(p => p.id === pd.pairId && p.syncMode === "wps_bridge"));
      dgBanner.classList.remove("hidden");
      $("deleteGuardTitle").textContent = `防误删保护：任务「${pd.pairName}」有 ${pd.deleteCount} 个历史文件待确认`;
      $("deleteGuardDesc").textContent = `其余新增与修改已完成同步（不阻塞）。以下 ${pd.deleteCount} / ${pd.totalRemoteFiles} 个本机曾同步过的文件已从本机消失，请选择处置方式：`;
      $("deleteGuardSamples").textContent =
        (pd.allPaths?.length ? pd.allPaths : pd.samplePaths).join("\n");
    } else {
      dgBanner.classList.add("hidden");
    }

    // Status hero
    const dot = $("statusDot");
    dot.className = `status-dot ${state.status}`;
    $("statusTitle").textContent = STATUS_TITLES[state.status] || state.status;
    $("statusMessage").textContent = state.statusMessage || "";

    const btnSync = $("btnSyncNow");
    const busy = state.status === "syncing" || state.status === "scanning";
    btnSync.disabled = busy;
    btnSync.textContent = busy ? "同步中..." : "立即同步";

    // Progress bar & speed
    const p = state.progress;
    const pct = state.status === "idle" && state.stats.lastSyncAt ? 100 : p.percent || 0;
    $("progressPct").textContent = `${pct}%`;
    $("progressFill").style.width = `${pct}%`;
    $("progressFile").textContent =
      p.currentFile || (state.status === "idle" ? state.stats.lastSummary : state.statusMessage);
    $("cntAdded").textContent = String(p.addedCount || 0);
    $("cntUpdated").textContent = String(p.updatedCount || 0);
    $("cntDeleted").textContent = String(p.deletedCount || 0);

    if (p.totalOps > 0 || p.totalBytes > 0) {
      const speedPart = p.speedBytesPerSec > 0 ? ` · ${formatBytes(p.speedBytesPerSec)}/s` : "";
      const bytesPart =
        p.totalBytes > 0 ? `${formatBytes(p.bytesTransferred)} / ${formatBytes(p.totalBytes)}` : `${p.completedOps}/${p.totalOps} 项`;
      $("cntTransfer").textContent = `${bytesPart}${speedPart}`;
    } else {
      $("cntTransfer").textContent = "空闲";
    }

    // Error banner
    const errEl = $("errorBanner");
    if (state.lastError) {
      errEl.textContent = `错误详情：${state.lastError}`;
      errEl.classList.remove("hidden");
    } else {
      errEl.classList.add("hidden");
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

    // Activity feed
    const list = $("activityList");
    if (!state.activities || state.activities.length === 0) {
      list.innerHTML =
        '<div class="empty-state">暂无同步变更记录。文件新增、修改或删除后会实时显示在这里，点击可快速定位。</div>';
    } else {
      list.innerHTML = "";
      for (const act of state.activities) {
        const row = document.createElement("div");
        row.className = `activity-item${act.localFullPath ? " clickable" : ""}`;
        if (act.localFullPath) {
          row.title = `点击在系统文件夹中定位：${act.localFullPath}`;
          row.addEventListener("click", () => {
            void invoke("reveal_in_folder", { path: act.localFullPath });
          });
        }

        const pill = document.createElement("span");
        pill.className = `act-pill act-${act.action}`;
        pill.textContent = ACTION_LABELS[act.action] || act.action;

        const pathEl = document.createElement("span");
        pathEl.className = "act-path";
        pathEl.textContent = act.relativePath || act.message || "";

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

  function renderPairsEditor() {
    const container = $("pairsEditor");
    container.innerHTML = "";

    draftPairs.forEach((pair, idx) => {
      const box = document.createElement("div");
      box.className = "pair-box";

      const header = document.createElement("div");
      header.className = "pair-box-header";

      const nameInput = document.createElement("input");
      nameInput.type = "text";
      nameInput.className = "pair-name-input";
      nameInput.value = pair.name;
      nameInput.placeholder = `同步任务 ${idx + 1}`;
      nameInput.addEventListener("input", (e) => {
        draftPairs[idx].name = e.target.value;
      });

      const rightControls = document.createElement("div");
      rightControls.className = "inline-actions";

      const switchLbl = document.createElement("label");
      switchLbl.className = "switch";
      const chk = document.createElement("input");
      chk.type = "checkbox";
      chk.checked = pair.enabled;
      chk.addEventListener("change", (e) => {
        draftPairs[idx].enabled = e.target.checked;
      });
      const slider = document.createElement("span");
      slider.className = "slider";
      switchLbl.append(chk, slider);
      rightControls.appendChild(switchLbl);

      if (draftPairs.length > 1) {
        const delBtn = document.createElement("button");
        delBtn.className = "btn btn-ghost btn-xs";
        delBtn.textContent = "移除";
        delBtn.addEventListener("click", () => {
          draftPairs.splice(idx, 1);
          renderPairsEditor();
        });
        rightControls.appendChild(delBtn);
      }
      header.append(nameInput, rightControls);

      const currentMode = pair.syncMode || "safe_mirror";

      // Sync mode selector for this pair
      const gMode = document.createElement("div");
      gMode.className = "form-group";
      const lMode = document.createElement("label");
      lMode.textContent = "同步模式";
      const selMode = document.createElement("select");
      selMode.innerHTML = `
        <option value="safe_mirror">安全镜像（多端防误删 · 只删本机亲手删过的文件）</option>
        <option value="bidirectional">双向智能同步（台式机 ↔ 笔记本自动拉回新版 · 冲突留副本）</option>
        <option value="date_archive">按日期归档（专为 WPS 云文档缓存 · 只增不删按 YYYY-MM-DD/ 存储）</option>
      `;
      if (currentMode === "wps_bridge") {
        selMode.add(new Option("合并镜像 · 单向", "wps_bridge"));
        selMode.disabled = true;
      }
      selMode.value = currentMode;
      const modeHint = document.createElement("div");
      modeHint.className = "field-hint";
      modeHint.textContent = PAIR_MODE_HINTS[currentMode] || "";
      selMode.addEventListener("change", (e) => {
        draftPairs[idx].syncMode = e.target.value;
        if (e.target.value === "date_archive" && draftPairs[idx].gdriveSubfolder === "WPS Docs") {
          draftPairs[idx].gdriveSubfolder = "WPS 云文档缓存";
        }
        renderPairsEditor();
      });
      gMode.append(lMode, selMode, modeHint);

      // Local WPS dir input
      const g1 = document.createElement("div");
      g1.className = "form-group";
      const l1 = document.createElement("label");
      l1.textContent = currentMode === "date_archive" ? "本机 WPS 云文档缓存目录" : "本机 WPS 同步 / 本地文档文件夹";
      const row1 = document.createElement("div");
      row1.className = "input-with-btn";
      const inp1 = document.createElement("input");
      inp1.type = "text";
      inp1.value = pair.localWpsDir;
      inp1.placeholder =
        currentMode === "date_archive"
          ? "macOS: ~/Library/Containers/.../WPS Cloud Files | Win: %APPDATA%\\kingsoft\\office6\\cloudfiles"
          : "例如：/Users/xxx/WPS云文档 或 C:\\Users\\xxx\\WPS云文档";
      inp1.addEventListener("input", (e) => {
        draftPairs[idx].localWpsDir = e.target.value;
      });
      const pickBtn = document.createElement("button");
      pickBtn.className = "btn btn-secondary btn-xs";
      pickBtn.textContent = "选择";
      pickBtn.addEventListener("click", async () => {
        const picked = await invoke("pick_directory", {
          title: currentMode === "date_archive" ? "选择本机 WPS 云文档缓存目录" : "选择本机 WPS 同步目录",
        });
        if (picked) {
          draftPairs[idx].localWpsDir = picked;
          inp1.value = picked;
        }
      });
      const autoBtn = document.createElement("button");
      autoBtn.className = "btn btn-ghost btn-xs";
      autoBtn.textContent = "自动检测";
      autoBtn.addEventListener("click", async () => {
        const res = await invoke("detect_paths");
        const candidates =
          currentMode === "date_archive"
            ? [...(res.wpsCacheCandidates || []), ...(res.wpsCandidates || [])]
            : [...(res.wpsCandidates || []), ...(res.wpsCacheCandidates || [])];
        if (candidates.length > 0) {
          draftPairs[idx].localWpsDir = candidates[0];
          inp1.value = candidates[0];
          showToast(`已检测到目录：${candidates[0]}`);
        } else {
          showToast("未检测到常见 WPS 目录，请手动选择", true);
        }
      });
      row1.append(inp1, pickBtn, autoBtn);
      g1.append(l1, row1);

      // Google Drive subfolder input
      const g2 = document.createElement("div");
      g2.className = "form-group";
      const l2 = document.createElement("label");
      l2.textContent =
        currentMode === "date_archive"
          ? "Google Drive 归档子文件夹（下方自动按 YYYY-MM-DD/ 分日存储）"
          : "Google Drive 目标子文件夹（默认 WPS Docs）";
      const inp2 = document.createElement("input");
      inp2.type = "text";
      inp2.value = pair.gdriveSubfolder;
      inp2.placeholder = currentMode === "date_archive" ? "WPS 云文档缓存" : "WPS Docs";
      inp2.addEventListener("input", (e) => {
        draftPairs[idx].gdriveSubfolder = e.target.value;
      });
      if (currentMode === "wps_bridge") inp1.disabled = inp2.disabled = pickBtn.disabled = autoBtn.disabled = true;
      g2.append(l2, inp2);

      // Flatten option for DateArchive mode
      if (currentMode === "date_archive") {
        const flatRow = document.createElement("label");
        flatRow.className = "pair-checkbox-row";
        const flatChk = document.createElement("input");
        flatChk.type = "checkbox";
        flatChk.checked = pair.flattenDateArchive !== false;
        flatChk.addEventListener("change", (e) => {
          draftPairs[idx].flattenDateArchive = e.target.checked;
        });
        const flatTxt = document.createElement("span");
        flatTxt.textContent = "自动拍平 WPS 杂乱缓存哈希子目录（直接存为 YYYY-MM-DD/文件名，同名自动防冲突）";
        flatRow.append(flatChk, flatTxt);
        g2.appendChild(flatRow);
      }

      box.append(header, gMode, g1, g2);
      container.appendChild(box);
    });
  }

  function updateModePanels(mode) {
    selectedMode = mode;
    document.querySelectorAll("#modeSegmented .seg-btn").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.mode === mode);
    });
    $("modeLocalPanel").classList.toggle("hidden", mode !== "local_folder");
    $("modeApiPanel").classList.toggle("hidden", mode !== "google_api");
  }

  function renderConfig(cfg) {
    config = cfg;
    applyTheme(cfg.theme);

    $("toggleSyncEnabled").checked = Boolean(cfg.syncEnabled);
    $("toggleLowDataSync").checked = Boolean(cfg.syncInLowDataMode);
    $("toggleLaunchAtLogin").checked = Boolean(cfg.launchAtLogin);
    $("toggleHideDock").checked = Boolean(cfg.hideDockIcon);
    $("selectTheme").value = cfg.theme || "system";
    $("selectNotifyMode").value = cfg.notifyMode || "errors_and_warnings";

    draftPairs = (cfg.pairs || []).map((p) => ({
      syncMode: "safe_mirror",
      flattenDateArchive: true,
      ...p,
    }));
    renderPairsEditor();
    renderMappingsOverview();

    $("inputGdriveLocalRoot").value = cfg.gdriveLocalRoot || "";
    $("inputClientId").value = cfg.googleApi?.clientId || "";
    $("inputClientSecret").value = cfg.googleApi?.clientSecret || "";
    $("inputProxyUrl").value = cfg.proxyUrl || "";

    const connected = Boolean(cfg.googleApi?.refreshToken);
    $("apiStatusText").textContent = connected
      ? `已连接 Google Drive：${cfg.googleApi.accountEmail || "已授权"}`
      : "未连接 Google Drive 账号";
    $("btnDisconnectGoogle").classList.toggle("hidden", !connected);
    updateModePanels(cfg.gdriveMode || "local_folder");

    const whitelistOn = cfg.officeWhitelistEnabled !== false;
    $("toggleOfficeWhitelist").checked = whitelistOn;
    $("officeWhitelistRow").classList.toggle("hidden", !whitelistOn);
    $("inputAllowedExtensions").value = (cfg.allowedExtensions || DEFAULT_ALLOWED_EXTENSIONS).join(", ");

    $("selectDeletePolicy").value = cfg.deletePolicy || "trash";
    $("inputMaxFileSizeMb").value = String(cfg.maxFileSizeMb ?? 0);
    $("toggleBulkGuard").checked = Boolean(cfg.bulkDeleteGuardEnabled);
    $("inputBulkThreshold").value = String(cfg.bulkDeleteThreshold ?? 15);
    $("inputBulkRatio").value = String(cfg.bulkDeleteRatioPercent ?? 30);
    $("bulkGuardThresholds").classList.toggle("hidden", !cfg.bulkDeleteGuardEnabled);

    $("toggleAiPullback").checked = Boolean(cfg.aiPullbackEnabled);
    $("inputAiPullbackDir").value = cfg.aiPullbackSubfolder || "_AI润色回传";
    $("aiPullbackRow").classList.toggle("hidden", !cfg.aiPullbackEnabled);

    $("textareaIgnorePatterns").value = (cfg.ignorePatterns || []).join("\n");
    $("inputDebounceMs").value = String(cfg.debounceMs ?? 2500);
    $("inputReconcileSec").value = String(cfg.reconcileIntervalSec ?? 120);
  }

  function collectConfigFromForm() {
    const ignoreLines = $("textareaIgnorePatterns")
      .value.split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean);

    const allowedExts = $("inputAllowedExtensions")
      .value.split(/[\s,;，；]+/)
      .map((s) => s.trim().replace(/^\./, "").toLowerCase())
      .filter(Boolean);

    return {
      ...config,
      syncEnabled: $("toggleSyncEnabled").checked,
      syncInLowDataMode: $("toggleLowDataSync").checked,
      launchAtLogin: $("toggleLaunchAtLogin").checked,
      hideDockIcon: $("toggleHideDock").checked,
      theme: $("selectTheme").value,
      notifyMode: $("selectNotifyMode").value,
      gdriveMode: selectedMode,
      gdriveLocalRoot: $("inputGdriveLocalRoot").value.trim(),
      pairs: draftPairs.map((p, idx) => ({
        id: p.id || `pair_${Date.now()}_${idx}`,
        name: p.name.trim() || `同步任务 ${idx + 1}`,
        localWpsDir: p.localWpsDir.trim(),
        gdriveSubfolder:
          p.gdriveSubfolder.trim() ||
          (p.syncMode === "date_archive" ? "WPS 云文档缓存" : "WPS Docs"),
        enabled: Boolean(p.enabled),
        syncMode: p.syncMode || "safe_mirror",
        flattenDateArchive: p.flattenDateArchive !== false,
      })),
      googleApi: {
        ...(config.googleApi || { clientId: "", clientSecret: "", refreshToken: "", accountEmail: "" }),
        clientId: $("inputClientId").value.trim(),
        clientSecret: $("inputClientSecret").value.trim(),
      },
      officeWhitelistEnabled: $("toggleOfficeWhitelist").checked,
      allowedExtensions: allowedExts.length > 0 ? allowedExts : DEFAULT_ALLOWED_EXTENSIONS,
      ignorePatterns: ignoreLines,
      maxFileSizeMb: Math.max(0, parseInt($("inputMaxFileSizeMb").value || "0", 10) || 0),
      deletePolicy: $("selectDeletePolicy").value,
      bulkDeleteGuardEnabled: $("toggleBulkGuard").checked,
      bulkDeleteThreshold: Math.max(2, parseInt($("inputBulkThreshold").value || "15", 10) || 15),
      bulkDeleteRatioPercent: Math.max(5, parseInt($("inputBulkRatio").value || "30", 10) || 30),
      aiPullbackEnabled: $("toggleAiPullback").checked,
      aiPullbackSubfolder: $("inputAiPullbackDir").value.trim() || "_AI润色回传",
      proxyUrl: $("inputProxyUrl").value.trim(),
      debounceMs: Math.max(500, parseInt($("inputDebounceMs").value || "2500", 10) || 2500),
      reconcileIntervalSec: Math.max(15, parseInt($("inputReconcileSec").value || "120", 10) || 120),
    };
  }

  async function saveCurrentForm(toastMsg = "全部设置已保存并立即生效") {
    try {
      const next = collectConfigFromForm();
      const saved = await invoke("save_config", { config: next });
      renderConfig(saved);
      showToast(toastMsg);
    } catch (err) {
      showToast(`保存失败：${err}`, true);
    }
  }

  // Logs viewer
  function renderLogs() {
    const level = $("logLevelFilter").value;
    const query = $("logSearchInput").value.trim().toLowerCase();
    const viewer = $("logViewer");
    viewer.innerHTML = "";

    const filtered = allLogs.filter((entry) => {
      if (level !== "ALL" && entry.level !== level) return false;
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
    allLogs = await invoke("get_logs", { limit: 600 });
    renderLogs();
  }

  // Wire UI Events
  $("btnToggleCompact").addEventListener("click", () => {
    isCompact = !isCompact;
    document.body.classList.toggle("compact", isCompact);
    $("btnToggleCompact").textContent = isCompact ? "标准视图" : "精简视图";
    if (isCompact) switchTab("overview");
    void invoke("set_compact_mode", { compact: isCompact });
  });

  $("btnSyncNow").addEventListener("click", () => void invoke("trigger_sync"));
  $("btnGoSettings").addEventListener("click", () => switchTab("settings"));
  $("btnOnboardingManual").addEventListener("click", () => switchTab("settings"));
  $("btnQuickViewLogs").addEventListener("click", () => switchTab("logs"));
  $("btnViewLogsFromSettings").addEventListener("click", () => switchTab("logs"));

  $("btnRevealLogFromSettings").addEventListener("click", () => {
    if (appInfo?.logFilePath) void invoke("reveal_in_folder", { path: appInfo.logFilePath });
  });
  $("btnRevealLog").addEventListener("click", () => {
    if (appInfo?.logFilePath) void invoke("reveal_in_folder", { path: appInfo.logFilePath });
  });

  const wizard = $("bridge");
  const field = name => $("bridge" + name);
  let plan = null, revision = 0;
  function resetPreview() {
    revision++;
    plan = null;
    field("Report").textContent = "";
    field("Consent").checked = false;
    field("Save").disabled = true;
  }
  function openWizard() {
    resetPreview();
    field("Name").value = field("Dest").value = field("Source").textContent = "";
    field("Root").textContent = config.gdriveLocalRoot || "";
    field("RootPick").disabled = Boolean(config.gdriveLocalRoot && config.pairs.some(p => p.localWpsDir));
    if (field("RootPick").disabled) field("RootPick").textContent = "沿用已保存的 Drive 根目录";
    else field("RootPick").textContent = "选择我的云端硬盘目录";
    wizard.showModal();
  }
  $("btnQuickAutoSetup").onclick = $("btnBridge").onclick = openWizard;
  field("Close").onclick = () => wizard.close();
  field("Name").oninput = () => {
    resetPreview();
    field("Source").textContent = "";
    field("Dest").value = "WPS Docs/" + field("Name").value.trim();
  };
  field("Dest").oninput = resetPreview;
  field("Consent").onchange = () => {field("Save").disabled = !(plan && field("Consent").checked);};
  for (const action of ["Create", "Pick", "RootPick"]) {
    field(action).onclick = async () => {
      resetPreview();
      try {
        const name = field("Name").value.trim();
        if (action === "Create" && !name) throw Error("请先填写同名文件夹名称");
        const title = {Create:"选择新目录的上级文件夹", Pick:"选择 WPS 已合并的完整目录", RootPick:"选择 Google Drive 桌面端目录"}[action];
        const dir = await invoke("pick_directory", {title});
        if (!dir) return;
        resetPreview();
        if (action === "RootPick") field("Root").textContent = dir;
        else {
          const source = action === "Create" ? await invoke("create_bridge_source", {parent:dir,name}) : dir;
          field("Name").value = source.split(/[\\/]/).pop();
          field("Dest").value = "WPS Docs/" + field("Name").value;
          field("Source").textContent = source;
        }
      } catch (e) { field("Report").textContent = String(e); }
    };
  }
  field("Preview").onclick = async () => {
    resetPreview();
    const token = revision;
    try {
      const localWpsDir = field("Source").textContent;
      const gdriveLocalRoot = field("Root").textContent;
      const gdriveSubfolder = field("Dest").value.trim().replace(/\\/g,"/");
      if (!localWpsDir || !gdriveLocalRoot || !gdriveSubfolder) throw Error("请先选好来源、Drive 根目录和专用子目录");
      if (config.gdriveMode === "google_api") throw Error("请先在设置里切换至桌面端并保存，避免改变已有 API 任务");
      const pairs = config.pairs.filter(p => p.localWpsDir || p.id !== "default");
      const id = "bridge_" + Date.now();
      const pair = {id,name:field("Name").value.trim(),localWpsDir,gdriveSubfolder,enabled:true,syncMode:"wps_bridge",flattenDateArchive:false};
      const next = {...config,syncEnabled:true,gdriveMode:"local_folder",gdriveLocalRoot,pairs:[...pairs,pair]};
      field("Report").textContent = "正在检查文件和目录…";
      const view = await invoke("preview_bridge", {config:next,id});
      if (revision !== token) return;
      field("Report").textContent = "符合条件 " + view.files + " 个文件 · " + formatBytes(view.bytes) + " · 过滤 " + view.skipped + " 个\n目标 " + view.target + "\n启用任务共 " + next.pairs.filter(p=>p.enabled && p.localWpsDir).length + " 个";
      plan = next;
      field("Consent").onchange();
    } catch(e) {if (revision === token) field("Report").textContent = String(e);}
  };
  field("Save").onclick = async () => {
    if (!plan || !field("Consent").checked) return;
    field("Save").disabled = true;
    try {
      const saved = await invoke("save_config", {config:plan});
      renderConfig(saved);
      wizard.close();
      switchTab("overview");
      showToast("镜像任务已启用，请在概览核对同步结果");
    } catch(e) {resetPreview();field("Report").textContent = String(e);}
  };

  $("btnSkipDelete").addEventListener("click", () => void invoke("skip_pending_delete"));
  $("btnPullDelete").addEventListener("click", async () => {
    if (state?.pendingDelete?.pairId) {
      try {
        const n = await invoke("pull_pending_delete", { pairId: state.pendingDelete.pairId });
        showToast(`已从 Google Drive 拉回 ${n} 个文件到本机`);
      } catch (err) {
        showToast(`拉回失败：${err}`, true);
      }
    }
  });
  $("btnApproveDelete").addEventListener("click", async () => {
    if (state?.pendingDelete?.pairId) {
      try {
        await invoke("approve_pending_delete", {pairId:state.pendingDelete.pairId,createdAt:state.pendingDelete.createdAt});
      } catch (e) {showToast(String(e),true);}
    }
  });

  $("toggleOfficeWhitelist").addEventListener("change", (e) => {
    $("officeWhitelistRow").classList.toggle("hidden", !e.target.checked);
  });
  $("btnResetExtensions").addEventListener("click", () => {
    $("inputAllowedExtensions").value = DEFAULT_ALLOWED_EXTENSIONS.join(", ");
    showToast("已恢复默认办公文档后缀列表（点击底部保存生效）");
  });

  $("toggleBulkGuard").addEventListener("change", (e) => {
    $("bulkGuardThresholds").classList.toggle("hidden", !e.target.checked);
  });
  $("toggleAiPullback").addEventListener("change", (e) => {
    $("aiPullbackRow").classList.toggle("hidden", !e.target.checked);
  });

  $("btnRefreshNet").addEventListener("click", () => void invoke("refresh_network"));

  $("btnAddCachePair").addEventListener("click", async () => {
    const res = await invoke("detect_paths");
    const detected = (res.wpsCacheCandidates || [])[0] || "";
    draftPairs.push({
      id: `cache_${Date.now()}`,
      name: "WPS 云文档缓存（按日期归档）",
      localWpsDir: detected,
      gdriveSubfolder: "WPS 云文档缓存",
      enabled: true,
      syncMode: "date_archive",
      flattenDateArchive: true,
    });
    renderPairsEditor();
    if (detected) {
      showToast(`已添加缓存归档任务并自动识别目录：${detected}`);
    } else {
      showToast("已添加缓存归档任务，请选择本机 WPS 云文档缓存目录");
    }
  });

  $("btnAddPair").addEventListener("click", () => {
    const idx = draftPairs.length + 1;
    draftPairs.push({
      id: `pair_${Date.now()}`,
      name: `同步任务 ${idx}`,
      localWpsDir: "",
      gdriveSubfolder: `WPS Docs/目录${idx}`,
      enabled: true,
      syncMode: "safe_mirror",
      flattenDateArchive: true,
    });
    renderPairsEditor();
  });

  document.querySelectorAll("#modeSegmented .seg-btn").forEach((btn) => {
    btn.addEventListener("click", () => updateModePanels(btn.dataset.mode));
  });

  $("btnPickGdriveRoot").addEventListener("click", async () => {
    const picked = await invoke("pick_directory", { title: "选择 Google Drive 桌面端根目录" });
    if (picked) $("inputGdriveLocalRoot").value = picked;
  });

  $("btnAutoDetectGdrive").addEventListener("click", async () => {
    const res = await invoke("detect_paths");
    if (res.gdriveCandidates.length > 0) {
      $("inputGdriveLocalRoot").value = res.gdriveCandidates[0];
      showToast(`已检测到 Google Drive 目录：${res.gdriveCandidates[0]}`);
    } else {
      showToast("未检测到 Google Drive 桌面端目录，请手动选择或使用 API 模式", true);
    }
  });

  $("btnImportCreds").addEventListener("click", async () => {
    try {
      const creds = await invoke("import_google_credentials");
      if (creds) {
        $("inputClientId").value = creds.clientId;
        $("inputClientSecret").value = creds.clientSecret;
        showToast("已导入 OAuth Client ID 与 Secret，请点击授权登录");
      }
    } catch (err) {
      showToast(String(err), true);
    }
  });

  $("btnAuthorizeGoogle").addEventListener("click", async () => {
    const clientId = $("inputClientId").value.trim();
    const clientSecret = $("inputClientSecret").value.trim();
    const proxyUrl = $("inputProxyUrl").value.trim();
    if (!clientId || !clientSecret) {
      showToast("请先填写或导入 OAuth Client ID 与 Secret", true);
      return;
    }
    const btn = $("btnAuthorizeGoogle");
    btn.disabled = true;
    btn.textContent = "等待浏览器授权...";
    try {
      const res = await invoke("authorize_google", { clientId, clientSecret, proxyUrl });
      if (res.ok) {
        showToast(`授权成功：${res.email || "Google Drive 已连接"}`);
        renderConfig(await invoke("get_config"));
      } else {
        showToast(res.error || "授权失败", true);
      }
    } finally {
      btn.disabled = false;
      btn.textContent = "浏览器授权登录 Google";
    }
  });

  $("btnDisconnectGoogle").addEventListener("click", async () => {
    const updated = await invoke("disconnect_google");
    renderConfig(updated);
    showToast("已断开 Google 账号授权");
  });

  $("btnTestProxy").addEventListener("click", async () => {
    const proxyUrl = $("inputProxyUrl").value.trim();
    $("proxyTestResult").textContent = "正在测试连接 Google Drive API...";
    try {
      const msg = await invoke("test_proxy", { proxyUrl });
      $("proxyTestResult").textContent = `✓ ${msg}`;
      $("proxyTestResult").style.color = "var(--success)";
    } catch (err) {
      $("proxyTestResult").textContent = `✗ ${err}`;
      $("proxyTestResult").style.color = "var(--danger)";
    }
  });

  $("btnExportConfig").addEventListener("click", async () => {
    try {
      const ok = await invoke("export_config_file");
      if (ok) showToast("配置已导出（已自动脱敏 OAuth 密钥）");
    } catch (err) {
      showToast(`导出失败：${err}`, true);
    }
  });

  $("btnImportConfig").addEventListener("click", async () => {
    try {
      const imported = await invoke("import_config_file");
      if (imported) {
        renderConfig(imported);
        showToast("配置导入成功并已应用");
      }
    } catch (err) {
      showToast(`导入失败：${err}`, true);
    }
  });

  async function runUpdateCheck(silent = false) {
    if (!silent) $("updateCheckMsg").textContent = "正在检查新版本...";
    try {
      const res = await invoke("check_for_updates");
      if (res.hasUpdate) {
        latestReleaseUrl = res.releaseUrl;
        $("updateBanner").classList.remove("hidden");
        $("updateBannerTitle").textContent = `发现新版本 v${res.latestVersion}（当前 v${res.currentVersion}）`;
        $("updateBannerDesc").textContent = "点击右侧前往 GitHub Releases 下载最新版本安装包。";
        $("updateCheckMsg").textContent = `发现新版本 v${res.latestVersion}`;
      } else if (!silent) {
        $("updateCheckMsg").textContent = `当前 v${res.currentVersion} 已是最新版本`;
      }
    } catch (err) {
      if (!silent) $("updateCheckMsg").textContent = `检查失败：${err}`;
    }
  }

  $("btnCheckUpdates").addEventListener("click", () => void runUpdateCheck(false));
  $("btnOpenReleaseUrl").addEventListener("click", () => {
    if (latestReleaseUrl) void invoke("open_external_url", { url: latestReleaseUrl });
  });

  $("btnSaveAll").addEventListener("click", () => void saveCurrentForm());

  $("logLevelFilter").addEventListener("change", renderLogs);
  $("logSearchInput").addEventListener("input", renderLogs);
  $("btnRefreshLogs").addEventListener("click", () => void loadLogs());
  $("btnClearLogs").addEventListener("click", async () => {
    await invoke("clear_logs");
    await loadLogs();
  });

  async function init() {
    appInfo = await invoke("get_app_info");
    $("appVersionSub").textContent = `v${appInfo.version} · Rust 轻量内核 (${appInfo.platform}/${appInfo.arch})`;
    $("logFilePathBar").textContent = `日志文件：${appInfo.logFilePath}`;
    if (appInfo.platform !== "macos") {
      $("rowHideDock").classList.add("hidden");
    }

    renderConfig(await invoke("get_config"));
    renderState(await invoke("get_sync_state"));

    await listen("sync:state", (evt) => renderState(evt.payload));
    await listen("logs:entry", (evt) => {
      allLogs.push(evt.payload);
      if (allLogs.length > 1000) allLogs.shift();
      if ($("panel-logs").classList.contains("active")) renderLogs();
    });
    await listen("ui:navigate", (evt) => switchTab(evt.payload));

    // Silent background update check
    setTimeout(() => void runUpdateCheck(true), 4000);
  }

  void init();
})();
