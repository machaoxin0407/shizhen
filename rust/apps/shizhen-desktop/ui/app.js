const invoke = window.__TAURI__.core.invoke;
const listen = window.__TAURI__.event.listen;
const dialog = window.__TAURI__.dialog;

const state = {
  prefs: null,
  chrome: null,
  dashboard: null,
  dataDir: "",
  engineReady: false,
  engineVersion: "",
  jsRuntime: "",
  jobs: [],
  progress: new Map(), // jobId -> { phase, transfer }
  selectedJobId: null,
  inspectorOpen: true,
  navExpanded: true,
  activePage: "new",
  activeSettingsTab: "general",
  doneFilter: "all",
  currentProbe: null,
  currentSource: null,
  currentSnifferUrl: null,
  tempSaveDir: "",
  selectedQualityIdx: 0,
  clipRange: null,
  clipInvalid: false,
  companions: {
    subtitleMode: "None",
    subtitleLanguages: "zh-Hans,zh-Hant,zh,en",
    includeAutoSubs: false,
    saveCover: false,
    saveDanmaku: false,
  },
  selectedSubCodes: [],
  subSearchQuery: "",
  subShowAllAuto: false,
  subCustomLangs: "",
  magnetCatalog: null,
  editingMagnetJobId: null,
  playlistProbe: null,
  playlistSourceUrl: null,
  playlistPage: 0,
  playlistLoadingMore: false,
  galleryProbe: null,
  gallerySourceUrl: null,
  modalTempDir: "",
  batchTempDir: "",
  batchAbort: false,
  sitesCache: null,
  cookieVm: { profiles: [], enabledCount: 0, conflicts: [] },
  editingCookieId: null,
  sniffer: { open: false, muted: true, pageUrl: "", pageTitle: "", candidates: [] },
  snifferRebindJobId: null,
  snifferRebindJobTitle: "",
  clipboardPending: null,
  postActionTimer: null,
  clearDoneArmed: false,
  clearDoneTimer: null,
  deleteFileArmedId: null,
  deleteFileArmedTimer: null,
  // Argus Smooth Waveform Renderer state
  waveDisplayed: new Array(60).fill(0),
  waveTarget: new Array(60).fill(0),
  waveScaleMax: 128 * 1024,
  waveRaf: 0,
};

const $ = (id) => document.getElementById(id);

function icon(id, cls = "ic") {
  return `<svg class="${cls}"><use href="#${id}"/></svg>`;
}

function showToast(msg) {
  const el = $("toast");
  el.textContent = msg;
  el.classList.remove("hidden");
  clearTimeout(showToast._t);
  showToast._t = setTimeout(() => {
    el.classList.add("hidden");
    el.textContent = "";
  }, 3000);
}

function esc(str) {
  return String(str ?? "").replace(/[&<>"']/g, (m) => ({
    "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
  }[m]));
}

function fmtSize(bytes) {
  if (!bytes || bytes <= 0) return "";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = bytes, i = 0;
  while (v >= 1024 && i < units.length - 1) { v /= 1024; i++; }
  return `${Number(v.toFixed(1))} ${units[i]}`;
}

function fmtSpeed(bps) {
  return bps > 1 ? `${fmtSize(bps)}/s` : "0 KB/s";
}

function fmtEta(sec) {
  if (!sec || sec <= 0) return "";
  const m = Math.floor(sec / 60), s = Math.floor(sec % 60);
  if (m >= 60) return `${Math.floor(m / 60)}h ${m % 60}m`;
  return m > 0 ? `${m}分 ${s}秒` : `${s}秒`;
}

function fmtSecClock(sec) {
  const ms = Math.max(0, Math.round((sec || 0) * 1000));
  const s = Math.floor(ms / 1000);
  const fraction = String(ms % 1000).padStart(3, "0").replace(/0+$/, "");
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  const pad = (n) => String(n).padStart(2, "0");
  const clock = h > 0 ? `${pad(h)}:${pad(m)}:${pad(r)}` : `${pad(m)}:${pad(r)}`;
  return fraction ? `${clock}.${fraction}` : clock;
}

function parseClockToSec(txt) {
  const normalized = String(txt || "").trim().replace(/：/g, ":");
  if (!normalized) return null;
  const raw = normalized.split(":");
  if (raw.length === 0 || raw.length > 3) return null;
  const nums = [];
  for (let i = 0; i < raw.length; i++) {
    const part = raw[i].trim();
    const isLast = i === raw.length - 1;
    const re = isLast ? /^\d+(?:\.\d+)?$/ : /^\d+$/;
    if (!re.test(part)) return null;
    const val = Number(part);
    if (!Number.isFinite(val)) return null;
    if (i > 0 && val >= 60) return null;
    nums.push(val);
  }
  if (nums.length === 1) return nums[0];
  if (nums.length === 2) return nums[0] * 60 + nums[1];
  return nums[0] * 3600 + nums[1] * 60 + nums[2];
}

async function copyTextToClipboard(text, okMsg = "已复制到剪贴板") {
  try {
    await navigator.clipboard.writeText(text);
    showToast(okMsg);
  } catch {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    document.execCommand("copy");
    ta.remove();
    showToast(okMsg);
  }
}

function shortFolderName(path) {
  if (!path) return "默认目录";
  const parts = path.replace(/[\\/]+$/, "").split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

function effectiveKind(q) {
  if (!q) return "Video";
  if (q.Kind && q.Kind !== "Video") return q.Kind;
  if (q.Selector === "magnet") return "Magnet";
  if (q.Selector === "direct") return "File";
  if (q.Selector === "gallery") return "Gallery";
  return q.Kind || "Video";
}

function kindIconId(kind) {
  return { Audio: "ic-music", Gallery: "ic-image", Magnet: "ic-magnet", File: "ic-file" }[kind] || "ic-film";
}

function phaseText(phase) {
  return {
    Queued: "等待中", Downloading: "下载中", Processing: "整理合并",
    Pausing: "暂停中", Paused: "已暂停", Failed: "下载失败", Completed: "已完成",
  }[phase] || phase;
}

function qualityBadgeText(q) {
  const k = effectiveKind(q);
  if (k === "Magnet") return "磁力 / 种子";
  if (k === "File") return "直链文件";
  if (k === "Gallery") return "图文相册";
  if (k === "Audio") {
    if (q.AudioFormat === "mp3") return "纯音频 · MP3";
    if (q.AudioFormat === "flac") return "纯音频 · FLAC";
    return "纯音频 · 原音";
  }
  if (q.Pixels > 0) {
    const base = q.Pixels >= 2160 ? "4K" : q.Pixels >= 1440 ? "2K" : `${q.Pixels}p`;
    const label = q.Fps >= 50 ? `${base} ${q.Fps}fps` : base;
    return [label, q.Codec].filter(Boolean).join(" · ");
  }
  return "原始画质";
}

/* ==================== Theme, Mica, Accent & Dual-Mode Nav ==================== */
function isEffectiveDark() {
  const t = state.prefs?.Theme || "system";
  if (t === "dark") return true;
  if (t === "light") return false;
  return state.chrome?.systemDark ?? window.matchMedia("(prefers-color-scheme: dark)").matches;
}

function hexToRgba(hex, alpha) {
  const h = (hex || "#0067c0").replace("#", "");
  if (h.length !== 6) return `rgba(0, 103, 192, ${alpha})`;
  const r = parseInt(h.slice(0, 2), 16);
  const g = parseInt(h.slice(2, 4), 16);
  const b = parseInt(h.slice(4, 6), 16);
  return `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

function applyAccentAndTheme(theme) {
  const dark = theme === "dark" || (theme === "system" && (state.chrome?.systemDark ?? window.matchMedia("(prefers-color-scheme: dark)").matches));
  document.documentElement.dataset.theme = dark ? "dark" : "light";

  // Apply dynamic Windows System Accent Color (Argus signature) or default Fluent Blue
  const useSys = state.prefs?.UseSystemAccent !== false;
  const root = document.documentElement.style;
  if (useSys && state.chrome) {
    const acc = dark ? state.chrome.accentDark : state.chrome.accentLight;
    const onAcc = dark ? state.chrome.accentOnDark : state.chrome.accentOnLight;
    root.setProperty("--a-accent", acc);
    root.setProperty("--a-accent-hover", acc);
    root.setProperty("--a-on-accent", onAcc);
    root.setProperty("--a-accent-soft", hexToRgba(acc, dark ? 0.14 : 0.11));
    root.setProperty("--a-accent-ring", hexToRgba(acc, dark ? 0.28 : 0.22));
  } else {
    root.removeProperty("--a-accent");
    root.removeProperty("--a-accent-hover");
    root.removeProperty("--a-on-accent");
    root.removeProperty("--a-accent-soft");
    root.removeProperty("--a-accent-ring");
  }

  const useEl = $("quick-theme-icon")?.querySelector("use");
  if (useEl) useEl.setAttribute("href", dark ? "#ic-sun" : "#ic-moon");
  $("btn-quick-theme").title = dark ? "切换到浅色外观" : "切换到深色外观";

  document.querySelectorAll("#theme-segmented .a-seg-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.themeVal === (theme || "system"));
  });

  invoke("sync_window_theme", { theme: theme || "system" }).catch(() => {});
  scheduleWaveDraw();
}

function applyNavLayout(layout) {
  const isLeft = layout === "left";
  const root = $("app-root");
  root.classList.toggle("is-nav-left", isLeft);
  root.classList.toggle("is-nav-expanded", isLeft && state.navExpanded);
  $("btn-nav-layout").classList.toggle("active", isLeft);
  document.querySelectorAll("#nav-segmented .a-seg-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.navVal === (isLeft ? "left" : "top"));
  });
  scheduleWaveDraw();
}

function setInspectorOpen(open) {
  state.inspectorOpen = Boolean(open);
  $("app-root").classList.toggle("is-insp-hidden", !state.inspectorOpen);
  $("btn-toggle-inspector").classList.toggle("active", state.inspectorOpen);
  scheduleWaveDraw();
}

function updateMaximizeIcon(isMax) {
  document.documentElement.classList.toggle("is-maximized", Boolean(isMax));
  const u = $("win-max-icon")?.querySelector("use");
  if (u) u.setAttribute("href", isMax ? "#ic-win-restore" : "#ic-win-max");
}

function updateQuickHubVisibility() {
  const busy = !$("probe-card").classList.contains("hidden")
    || !$("batch-list").classList.contains("hidden")
    || !$("parse-status").classList.contains("hidden");
  $("quick-hub").classList.toggle("hidden", busy);
}

function switchPage(page) {
  state.activePage = page;
  document.querySelectorAll(".a-nav-item").forEach((b) => b.classList.toggle("active", b.dataset.page === page));
  document.querySelectorAll(".a-page").forEach((s) => s.classList.toggle("active", s.id === `page-${page}`));
  if (page === "queue") {
    renderQueue();
    scheduleWaveDraw();
  }
  if (page === "done") renderDone();
  if (page === "sniffer") renderSniffer();
  if (page === "settings") refreshCookieProfiles();
  renderInspector();
}

function switchSettingsTab(tab) {
  state.activeSettingsTab = tab;
  document.querySelectorAll(".a-set-nav").forEach((b) => b.classList.toggle("active", b.dataset.setTab === tab));
  document.querySelectorAll(".a-set-group").forEach((g) => g.classList.toggle("active", g.dataset.setGroup === tab));
  if (tab === "engine") refreshCookieProfiles();
}

function openModal(id) {
  $("modal-backdrop").classList.remove("hidden");
  document.querySelectorAll(".a-modal").forEach((m) => m.classList.toggle("hidden", m.id !== id));
  setTimeout(() => {
    const first = $(id)?.querySelector("input:not([type=hidden]):not([readonly]):not([type=range]), select");
    if (first) first.focus();
  }, 40);
}

function closeModals() {
  $("modal-backdrop").classList.add("hidden");
  document.querySelectorAll(".a-modal").forEach((m) => m.classList.add("hidden"));
}

/* ==================== Bootstrap ==================== */
async function init() {
  bindEvents();
  bindSplitters();

  const boot = await invoke("bootstrap");
  await initUpdates(boot.appVersion);
  state.prefs = boot.prefs;
  state.chrome = boot.chrome || null;
  state.dashboard = boot.dashboard || null;
  state.dataDir = boot.dataDir || "";
  state.engineReady = Boolean(boot.engineReady);
  state.engineVersion = boot.engineVersion || "";
  state.jsRuntime = boot.jsRuntime || "";
  state.jobs = boot.jobs || [];

  if (boot.portableSetup) {
    const card = $("setup-card"), setup = $("setup-engines"), info = $("setup-info");
    card.classList.remove("hidden");
    $("btn-check-update").disabled = true;
    await listen("engine:setup", ev => { info.textContent = ev.payload; });
    setup.addEventListener("click", async () => {
      setup.disabled = true;
      setup.textContent = "配置中…";
      try {
        const version = await invoke("setup_engines");
        state.engineVersion = version;
        state.engineReady = true;
        state.jsRuntime = "QuickJS-NG";
        $("engine-dot").classList.remove("err");
        $("engine-dot").classList.add("ok");
        $("engine-status-text").textContent = "引擎就绪 · " + version;
        $("settings-engine-info").textContent = "解析核心 yt-dlp " + version + " · QuickJS-NG";
        card.classList.add("hidden");
        $("btn-check-update").disabled = false;
        showToast("媒体引擎已就绪");
      } catch (err) {
        info.textContent = String(err);
        setup.disabled = false;
        setup.textContent = "重试";
      }
    });
  }

  if (state.chrome?.micaSupported) {
    document.documentElement.classList.add("has-mica");
  }
  updateMaximizeIcon(state.chrome?.maximized);
  $("btn-pin").classList.toggle("active", Boolean(state.chrome?.alwaysOnTop));

  const dot = $("engine-dot");
  dot.classList.add(boot.engineReady ? "ok" : "err");
  $("engine-status-text").textContent = boot.engineReady ? `引擎就绪 · ${boot.engineVersion}` : "引擎缺失";
  $("settings-engine-info").textContent = `解析核心 yt-dlp ${boot.engineVersion || "未找到"} · 内置脚本引擎：${boot.jsRuntime}`;
  if (window.innerWidth < 900) setInspectorOpen(false);

  syncSettingsUI();
  refreshCookieProfiles();
  applyNavLayout(state.prefs.NavLayout || "top");
  applyAccentAndTheme(state.prefs.Theme || "system");

  if (state.dashboard) {
    ingestDashboardVm(state.dashboard, true);
  }
  updateBadgesAndStatus();
  renderQueue();
  await renderDone();
  renderInspector();
  requestAnimationFrame(() => document.body.classList.add("is-ready"));

  if (boot.pendingExternal && boot.pendingExternal.length > 0) {
    handleExternalItems(boot.pendingExternal);
  }

  await listen("window:maximized", (ev) => updateMaximizeIcon(Boolean(ev.payload)));
  await listen("app:external-open", (ev) => handleExternalItems(ev.payload || []));

  await listen("clipboard:link", (ev) => {
    const item = ev.payload;
    if (!item?.url) return;
    state.clipboardPending = item;
    $("clipboard-banner-text").textContent = `剪贴板检测到新链接（${item.site}${item.count > 1 ? ` 等 ${item.count} 条` : ""}）：${item.url.slice(0, 68)}`;
    $("clipboard-banner").classList.remove("hidden");
  });

  await listen("app:post-action-countdown", (ev) => {
    if (!releases.installing) startPostActionCountdown(ev.payload.action, ev.payload.seconds || 15);
  });

  await listen("prefs:changed", (ev) => {
    if (ev.payload) {
      state.prefs = ev.payload;
      syncSettingsUI();
    }
  });

  await listen("dashboard:metrics", (ev) => {
    if (ev.payload) ingestDashboardVm(ev.payload, false);
  });

  await listen("jobs:changed", async (ev) => {
    state.jobs = ev.payload || [];
    if (state.postActionTimer !== null && hasPendingJobs()) cancelPostActionCountdown();
    const liveIds = new Set(state.jobs.filter((j) => ["Downloading", "Processing"].includes(j.Phase)).map((j) => j.Id));
    for (const id of state.progress.keys()) {
      if (!liveIds.has(id)) state.progress.delete(id);
    }
    updateBadgesAndStatus();
    renderQueue();
    await renderDone();
    renderInspector();
    refreshDashboardFromBackend();
  });

  await listen("jobs:progress", (ev) => {
    const { id, phase, transfer } = ev.payload;
    const job = state.jobs.find((j) => j.Id === id);
    if (!job || !["Downloading", "Processing"].includes(job.Phase)) return;
    state.progress.set(id, { phase, transfer });
    job.Percent = transfer.Percent;
    job.Phase = phase;
    if (state.activePage === "queue") patchQueueRowProgress(id, phase, transfer);
    if (state.selectedJobId === id && state.inspectorOpen) patchInspectorLive(transfer);
  });

  await listen("sniffer:update", (ev) => {
    state.sniffer = ev.payload;
    renderSniffer();
  });

  // Tauri native drag & drop + HTML5 URL drop
  await listen("tauri://drag-enter", () => $("drop-overlay").classList.remove("hidden"));
  await listen("tauri://drag-leave", () => $("drop-overlay").classList.add("hidden"));
  await listen("tauri://drag-drop", async (ev) => {
    $("drop-overlay").classList.add("hidden");
    const paths = ev.payload?.paths || [];
    const textPaths = [];
    for (const p of paths) {
      const low = p.toLowerCase();
      if (low.endsWith(".torrent")) {
        switchPage("new");
        await handleImportTorrentPath(p);
        return;
      }
      if (low.endsWith(".txt") || low.endsWith(".lst") || low.endsWith(".url")) {
        textPaths.push(p);
      }
    }
    if (textPaths.length > 0) {
      const parts = [];
      for (const p of textPaths) {
        try {
          const text = await invoke("read_text_file", { path: p });
          if (text && text.trim()) parts.push(text.trim());
        } catch (err) {
          showToast(String(err));
        }
      }
      if (parts.length > 0) {
        switchPage("new");
        $("url-input").value = parts.join("\n");
        await updateDetectedChips();
        await handleParseInput();
      }
      return;
    }
    if (paths.length > 0) showToast("仅支持拖入 .torrent 种子或 .txt / .url 链接清单。");
  });

  let dragDepth = 0;
  window.addEventListener("dragenter", (e) => {
    e.preventDefault();
    dragDepth += 1;
    $("drop-overlay").classList.remove("hidden");
  });
  window.addEventListener("dragover", (e) => e.preventDefault());
  window.addEventListener("dragleave", () => {
    dragDepth = Math.max(0, dragDepth - 1);
    if (dragDepth === 0) $("drop-overlay").classList.add("hidden");
  });
  window.addEventListener("drop", async (e) => {
    e.preventDefault();
    dragDepth = 0;
    $("drop-overlay").classList.add("hidden");
    const dropped = e.dataTransfer?.getData("text/uri-list") || e.dataTransfer?.getData("text/plain") || "";
    if (dropped.trim()) {
      switchPage("new");
      $("url-input").value = dropped.trim();
      await handleParseInput();
    }
  });
  const result = await invoke("app_ready");
  if (result === "updated") showToast("升级成功，当前版本 v" + releases.current);
  if (result === "rollback") showToast("升级未完成，已恢复原版本。请关闭占用文件的程序后重试。");
}

/* ==================== Resizable Argus Splitters ==================== */
function bindSplitters() {
  // Right Inspector drag-resize
  const inspSplit = $("insp-splitter");
  inspSplit.addEventListener("mousedown", (e) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = $("inspector-pane").getBoundingClientRect().width;
    const onMove = (ev) => {
      const w = Math.max(260, Math.min(440, Math.round(startW - (ev.clientX - startX))));
      document.documentElement.style.setProperty("--a-inspector-w", `${w}px`);
      scheduleWaveDraw();
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  });

  // Left Sidebar drag-resize
  const navSplit = $("nav-splitter");
  navSplit.addEventListener("mousedown", (e) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = $("nav-pane").getBoundingClientRect().width;
    const onMove = (ev) => {
      const w = Math.max(150, Math.min(260, Math.round(startW + (ev.clientX - startX))));
      document.documentElement.style.setProperty("--a-rail-expanded", `${w}px`);
      scheduleWaveDraw();
    };
    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  });

  window.addEventListener("resize", () => {
    if (window.innerWidth < 880 && state.inspectorOpen) setInspectorOpen(false);
    scheduleWaveDraw();
  });
}

/* ==================== Event Bindings ==================== */
function bindEvents() {
  bindProjectActions();
  // Frameless Titlebar Drag & Double-Click Maximize
  $("titlebar").addEventListener("mousedown", (e) => {
    if (e.button !== 0) return;
    if (e.target.closest("button, input, a, select")) return;
    invoke("window_start_dragging").catch(() => {});
  });
  $("titlebar").addEventListener("dblclick", (e) => {
    if (e.target.closest("button, input, a, select")) return;
    invoke("window_toggle_maximize").then(updateMaximizeIcon).catch(() => {});
  });

  $("btn-win-min").addEventListener("click", () => invoke("window_minimize").catch(() => {}));
  $("btn-win-max").addEventListener("click", () => invoke("window_toggle_maximize").then(updateMaximizeIcon).catch(() => {}));
  $("btn-win-close").addEventListener("click", () => invoke("window_close").catch(() => {}));

  $("btn-pin").addEventListener("click", async () => {
    const next = !$("btn-pin").classList.contains("active");
    try {
      const pinned = await invoke("window_set_always_on_top", { pinned: next });
      $("btn-pin").classList.toggle("active", pinned);
      showToast(pinned ? "窗口已置顶显示" : "已取消窗口置顶");
    } catch {
      $("btn-pin").classList.toggle("active", next);
    }
  });

  $("btn-nav-layout").addEventListener("click", () => {
    const next = (state.prefs?.NavLayout || "top") === "top" ? "left" : "top";
    state.prefs.NavLayout = next;
    applyNavLayout(next);
    savePrefs(true);
  });

  $("btn-nav-expand").addEventListener("click", () => {
    state.navExpanded = !state.navExpanded;
    applyNavLayout("left");
  });

  $("btn-quick-theme").addEventListener("click", () => {
    const next = isEffectiveDark() ? "light" : "dark";
    state.prefs.Theme = next;
    applyAccentAndTheme(next);
    savePrefs(true);
  });

  $("btn-toggle-inspector").addEventListener("click", () => setInspectorOpen(!state.inspectorOpen));

  // Argus Centered Omni-Bar
  $("omni-input").addEventListener("keydown", async (e) => {
    if (e.key !== "Enter") return;
    const v = $("omni-input").value.trim();
    if (!v) return;
    if (/https?:\/\/|magnet:\?/i.test(v)) {
      switchPage("new");
      $("url-input").value = v;
      $("omni-input").value = "";
      await updateDetectedChips();
      await handleParseInput();
    } else if (state.activePage === "queue") {
      $("queue-search").value = v;
      renderQueue();
    } else {
      switchPage("done");
      $("done-search").value = v;
      await renderDone();
    }
  });
  $("btn-omni-paste").addEventListener("click", handlePasteFromClipboard);

  // Navigation & Settings Tabs
  document.querySelectorAll(".a-nav-item").forEach((b) => b.addEventListener("click", () => switchPage(b.dataset.page)));
  document.querySelectorAll(".a-set-nav").forEach((b) => b.addEventListener("click", () => switchSettingsTab(b.dataset.setTab)));
  document.querySelectorAll("[data-close-modal]").forEach((b) => b.addEventListener("click", closeModals));
  $("modal-backdrop").addEventListener("click", (e) => { if (e.target.id === "modal-backdrop") closeModals(); });

  // Bottom Status Bar Shortcuts
  $("status-engine-btn").addEventListener("click", () => { switchPage("settings"); switchSettingsTab("engine"); });
  $("status-limit").addEventListener("click", () => { switchPage("settings"); switchSettingsTab("network"); });
  $("status-privacy-btn").addEventListener("click", () => switchPage("sniffer"));

  // New Page Controls
  $("btn-clear-input").addEventListener("click", resetNewPage);
  $("btn-paste-clipboard").addEventListener("click", handlePasteFromClipboard);
  let chipTimer = null;
  $("url-input").addEventListener("input", () => {
    clearTimeout(chipTimer);
    chipTimer = setTimeout(updateDetectedChips, 120);
  });
  $("url-input").addEventListener("keydown", (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
      e.preventDefault();
      handleParseInput();
    }
  });
  $("btn-parse").addEventListener("click", handleParseInput);
  $("btn-import-torrent").addEventListener("click", handlePickTorrent);
  $("btn-sites").addEventListener("click", handleOpenSites);

  // Quick Hub
  $("btn-home-pick-dir").addEventListener("click", pickDefaultDirectory);
  $("tile-paste").addEventListener("click", handlePasteFromClipboard);
  $("tile-sniffer").addEventListener("click", () => switchPage("sniffer"));
  $("tile-torrent").addEventListener("click", handlePickTorrent);
  $("tile-sites").addEventListener("click", handleOpenSites);

  // Probe Actions (Jump straight to Right Inspector!)
  $("btn-focus-clip").addEventListener("click", () => {
    setInspectorOpen(true);
    renderInspector();
    $("insp-clip-start")?.focus();
  });
  $("btn-focus-companions").addEventListener("click", () => {
    setInspectorOpen(true);
    renderInspector();
    $("insp-sub-mode")?.focus();
  });
  $("btn-temp-dir").addEventListener("click", pickTempSaveDir);
  $("btn-enqueue").addEventListener("click", handleEnqueueCurrent);

  // Sniffer Page
  $("btn-sniffer-go").addEventListener("click", handleSnifferGo);
  $("sniffer-url-input").addEventListener("keydown", (e) => { if (e.key === "Enter") handleSnifferGo(); });
  $("btn-sniffer-back").addEventListener("click", () => invoke("sniffer_back"));
  $("btn-sniffer-reload").addEventListener("click", () => invoke("sniffer_reload"));
  $("btn-sniffer-focus").addEventListener("click", () => invoke("sniffer_focus"));
  $("btn-sniffer-mute").addEventListener("click", () => invoke("sniffer_toggle_mute"));
  $("chk-sniffer-secondary").addEventListener("change", async () => {
    state.sniffer = await invoke("sniffer_status", { includeSecondary: $("chk-sniffer-secondary").checked });
    renderSniffer();
  });
  $("btn-sniffer-close").addEventListener("click", async () => {
    await invoke("sniffer_close");
    state.sniffer = { open: false, muted: true, pageUrl: "", pageTitle: "", candidates: [] };
    renderSniffer();
  });

  // Queue & Completed
  $("queue-search").addEventListener("input", () => renderQueue());
  $("btn-retry-failed").addEventListener("click", async () => {
    const n = await invoke("retry_failed");
    if (n > 0) showToast(`已重新排队 ${n} 个失败任务`);
  });
  $("btn-pause-all").addEventListener("click", () => invoke("pause_all"));
  $("btn-resume-all").addEventListener("click", () => invoke("resume_all"));
  $("btn-clear-done").addEventListener("click", handleClearDoneSafe);
  $("done-search").addEventListener("input", () => renderDone());

  // Settings
  document.querySelectorAll("#theme-segmented .a-seg-btn").forEach((b) => {
    b.addEventListener("click", () => {
      state.prefs.Theme = b.dataset.themeVal;
      applyAccentAndTheme(state.prefs.Theme);
      savePrefs();
    });
  });
  document.querySelectorAll("#nav-segmented .a-seg-btn").forEach((b) => {
    b.addEventListener("click", () => {
      state.prefs.NavLayout = b.dataset.navVal;
      applyNavLayout(state.prefs.NavLayout);
      savePrefs();
    });
  });
  $("set-sys-accent").addEventListener("change", () => {
    state.prefs.UseSystemAccent = $("set-sys-accent").checked;
    applyAccentAndTheme(state.prefs.Theme || "system");
    savePrefs();
  });

  $("btn-pick-dir").addEventListener("click", pickDefaultDirectory);
  $("btn-open-dir").addEventListener("click", () => invoke("open_path", { path: state.prefs.Directory }).catch(showToast));
  $("btn-open-data-dir").addEventListener("click", () => invoke("open_path", { path: state.dataDir }).catch(showToast));

  $("set-concurrency").addEventListener("change", () => { state.prefs.Concurrency = Number($("set-concurrency").value); savePrefs(); });
  $("set-preferred").addEventListener("change", () => { state.prefs.PreferredPixels = Number($("set-preferred").value); savePrefs(); });
  $("set-threads").addEventListener("change", () => { state.prefs.DirectThreads = Number($("set-threads").value); savePrefs(); });
  $("set-speed-limit").addEventListener("change", async () => {
    state.prefs.SpeedLimitKbps = Number($("set-speed-limit").value);
    await savePrefs();
    refreshDashboardFromBackend();
  });
  $("btn-save-proxy").addEventListener("click", () => { state.prefs.ProxyUrl = $("set-proxy").value.trim(); savePrefs(); });
  $("set-proxy").addEventListener("keydown", (e) => { if (e.key === "Enter") { state.prefs.ProxyUrl = $("set-proxy").value.trim(); savePrefs(); } });
  $("btn-clear-proxy").addEventListener("click", () => { state.prefs.ProxyUrl = ""; $("set-proxy").value = ""; savePrefs(); });

  $("set-tpl-preset").addEventListener("change", () => {
    const v = $("set-tpl-preset").value;
    if (v === "__custom__") return;
    $("set-template").value = v;
    state.prefs.FilenameTemplate = v;
    refreshTemplatePreview();
    savePrefs();
  });
  $("set-template").addEventListener("input", () => {
    syncTemplatePresetDropdown($("set-template").value.trim());
    refreshTemplatePreview();
  });
  $("btn-save-template").addEventListener("click", () => {
    state.prefs.FilenameTemplate = $("set-template").value.trim();
    syncTemplatePresetDropdown(state.prefs.FilenameTemplate);
    savePrefs();
  });

  $("set-webp-jpg").addEventListener("change", () => { state.prefs.ConvertWebpToJpg = $("set-webp-jpg").checked; savePrefs(); });
  $("set-close-tray").addEventListener("change", () => { state.prefs.CloseToTray = $("set-close-tray").checked; savePrefs(); });
  $("set-notify-done").addEventListener("change", () => { state.prefs.NotifyOnComplete = $("set-notify-done").checked; savePrefs(); });
  $("set-post-action").addEventListener("change", () => { state.prefs.PostAction = $("set-post-action").value; savePrefs(); });
  $("set-clipboard-watch").addEventListener("change", () => { state.prefs.ClipboardWatch = $("set-clipboard-watch").checked; savePrefs(); });

  $("btn-add-cookie").addEventListener("click", handleAddCookieFiles);
  $("btn-refresh-cookies").addEventListener("click", async () => {
    await refreshCookieProfiles();
    showToast("已刷新登录凭证状态");
  });

  // Banners & Diagnostics
  $("btn-clipboard-parse").addEventListener("click", async () => {
    const item = state.clipboardPending;
    $("clipboard-banner").classList.add("hidden");
    if (!item) return;
    switchPage("new");
    const fullText = (Array.isArray(item.urls) && item.urls.length > 0)
      ? item.urls.join("\n")
      : item.url;
    $("url-input").value = fullText;
    await updateDetectedChips();
    handleParseInput();
  });
  $("btn-clipboard-dismiss").addEventListener("click", () => $("clipboard-banner").classList.add("hidden"));
  $("btn-cancel-post-action").addEventListener("click", cancelPostActionCountdown);

  $("btn-check-update").addEventListener("click", handleCheckAndUpdateEngine);
  $("btn-export-diag").addEventListener("click", handleExportDiagnostics);
  $("btn-copy-diag").addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText($("diag-text").value);
      showToast("诊断报告已复制到剪贴板");
    } catch {
      $("diag-text").select();
      document.execCommand("copy");
      showToast("诊断报告已复制");
    }
  });

  // Modals
  const selectPlaylist = (checked) => {
    document.querySelectorAll("#pl-list input").forEach((i) => i.checked = checked);
    updatePlaylistMetaUI();
  };
  $("pl-select-all").addEventListener("click", () => selectPlaylist(true));
  $("pl-select-none").addEventListener("click", () => selectPlaylist(false));
  $("pl-list").addEventListener("change", updatePlaylistMetaUI);
  $("pl-load-more").addEventListener("click", handleLoadMorePlaylist);
  $("pl-pick-dir").addEventListener("click", () => pickModalTempDir("pl-dir-label"));
  $("pl-confirm").addEventListener("click", confirmPlaylist);
  $("btn-sniffer-cancel-rebind").addEventListener("click", clearSnifferRebind);

  $("mag-search").addEventListener("input", filterMagnetList);
  $("mag-select-all").addEventListener("click", () => { document.querySelectorAll("#mag-list input").forEach((i) => i.checked = true); updateMagnetSummary(); });
  $("mag-select-none").addEventListener("click", () => { document.querySelectorAll("#mag-list input").forEach((i) => i.checked = false); updateMagnetSummary(); });
  $("mag-select-videos").addEventListener("click", () => {
    document.querySelectorAll("#mag-list input").forEach((i) => i.checked = i.dataset.video === "1");
    updateMagnetSummary();
  });
  $("mag-select-video-sub").addEventListener("click", () => {
    document.querySelectorAll("#mag-list input").forEach((i) => i.checked = i.dataset.video === "1" || i.dataset.sub === "1");
    updateMagnetSummary();
  });
  $("mag-pick-dir").addEventListener("click", () => pickModalTempDir("mag-dir-label"));
  $("mag-confirm").addEventListener("click", confirmMagnet);

  $("gal-select-all").addEventListener("click", () => { document.querySelectorAll("#gal-grid .a-gal-card").forEach((c) => c.classList.add("selected")); updateGallerySummary(); });
  $("gal-select-none").addEventListener("click", () => { document.querySelectorAll("#gal-grid .a-gal-card").forEach((c) => c.classList.remove("selected")); updateGallerySummary(); });
  $("gal-pick-dir").addEventListener("click", () => pickModalTempDir("gal-dir-label"));
  $("gal-confirm").addEventListener("click", confirmGallery);

  $("sites-search").addEventListener("input", renderSites);

  // Global Keyboard Shortcuts
  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape") closeModals();
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      $("omni-input").focus();
      $("omni-input").select();
    }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "b") {
      e.preventDefault();
      setInspectorOpen(!state.inspectorOpen);
    }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "n") {
      e.preventDefault();
      switchPage("new");
      $("url-input").focus();
    }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") {
      if (state.activePage === "done") {
        e.preventDefault();
        $("done-search").focus();
      } else if (state.activePage === "queue") {
        e.preventDefault();
        $("queue-search").focus();
      }
    }
    if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "v") {
      const ae = document.activeElement;
      const inEditable = ae && ((ae.tagName === "INPUT" && !["checkbox", "radio", "range"].includes(ae.type))
        || ae.tagName === "TEXTAREA" || ae.isContentEditable);
      const modalOpen = !$("modal-backdrop").classList.contains("hidden");
      if (!inEditable && !modalOpen) {
        e.preventDefault();
        handlePasteFromClipboard();
      }
    }
  });
}

/* ==================== Argus High-Refresh Canvas Speed Waveform ==================== */
async function refreshDashboardFromBackend() {
  try {
    const vm = await invoke("view_queue_dashboard");
    ingestDashboardVm(vm, false);
  } catch { /* ignore */ }
}

function ingestDashboardVm(vm, instant = false) {
  state.dashboard = vm;
  $("vital-speed-val").textContent = vm.totalSpeed.value;
  $("vital-speed-unit").textContent = vm.totalSpeed.unit;
  $("vital-peak").textContent = `${vm.peakSpeed.value} ${vm.peakSpeed.unit}`;
  $("vital-limit").textContent = vm.speedLimitLabel;
  $("vital-running").textContent = String(vm.running);
  $("vital-waiting").textContent = `${vm.queued} / ${vm.paused}`;
  $("chart-ceil-lbl").textContent = vm.scaleLabel;
  $("status-speed").textContent = `${vm.totalSpeed.value} ${vm.totalSpeed.unit}`;
  $("status-limit").textContent = vm.speedLimitLabel;

  state.waveTarget = (vm.samples && vm.samples.length >= 2) ? vm.samples.slice() : new Array(60).fill(0);
  state.waveScaleMax = Math.max(vm.scaleMaxBps || 128 * 1024, 128 * 1024);
  if (instant || state.waveDisplayed.length !== state.waveTarget.length) {
    state.waveDisplayed = state.waveTarget.slice();
  }
  scheduleWaveDraw();

  // Keep idle Inspector overview speed synced if open
  const ovSpeed = $("insp-ov-speed");
  if (ovSpeed) ovSpeed.innerHTML = `${esc(vm.totalSpeed.value)}<span class="a-kv-unit">${esc(vm.totalSpeed.unit)}</span>`;
}

function scheduleWaveDraw() {
  if (state.waveRaf) return;
  const tick = () => {
    state.waveRaf = 0;
    let delta = 0;
    for (let i = 0; i < state.waveTarget.length; i++) {
      const diff = state.waveTarget[i] - state.waveDisplayed[i];
      if (Math.abs(diff) > 16) {
        state.waveDisplayed[i] += diff * 0.28;
        delta += Math.abs(diff);
      } else {
        state.waveDisplayed[i] = state.waveTarget[i];
      }
    }
    drawSpeedWaveform();
    if (delta > 64 && state.activePage === "queue") {
      state.waveRaf = requestAnimationFrame(tick);
    }
  };
  state.waveRaf = requestAnimationFrame(tick);
}

function drawSpeedWaveform() {
  const canvas = $("speed-canvas");
  if (!canvas) return;
  const rect = canvas.getBoundingClientRect();
  if (rect.width < 10 || rect.height < 10) return;

  const dpr = Math.min(window.devicePixelRatio || 1, 2);
  const w = Math.round(rect.width * dpr);
  const h = Math.round(rect.height * dpr);
  if (canvas.width !== w || canvas.height !== h) {
    canvas.width = w;
    canvas.height = h;
  }

  const ctx = canvas.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  const cw = rect.width;
  const ch = rect.height;
  ctx.clearRect(0, 0, cw, ch);

  const cs = getComputedStyle(document.documentElement);
  const accent = cs.getPropertyValue("--a-accent").trim() || "#0067c0";

  // 1. Argus 4x6 low-contrast 13% grid
  ctx.strokeStyle = hexToRgba(accent, 0.13);
  ctx.lineWidth = 1;
  ctx.beginPath();
  for (let r = 1; r < 4; r++) {
    const y = Math.round((ch / 4) * r) + 0.5;
    ctx.moveTo(0, y);
    ctx.lineTo(cw, y);
  }
  for (let c = 1; c < 6; c++) {
    const x = Math.round((cw / 6) * c) + 0.5;
    ctx.moveTo(x, 0);
    ctx.lineTo(x, ch);
  }
  ctx.stroke();

  const data = state.waveDisplayed;
  const n = data.length;
  if (n < 2) return;
  const maxVal = Math.max(state.waveScaleMax, 128 * 1024);
  const padTop = 10;
  const padBot = 2;
  const usableH = ch - padTop - padBot;

  const pts = data.map((v, i) => ({
    x: (i / (n - 1)) * cw,
    y: ch - padBot - Math.max(0, Math.min(1, v / maxVal)) * usableH,
  }));

  // 2. Smooth quadratic midpoint curve
  const buildPath = () => {
    ctx.beginPath();
    ctx.moveTo(pts[0].x, pts[0].y);
    for (let i = 1; i < pts.length - 1; i++) {
      const mx = (pts[i].x + pts[i + 1].x) * 0.5;
      const my = (pts[i].y + pts[i + 1].y) * 0.5;
      ctx.quadraticCurveTo(pts[i].x, pts[i].y, mx, my);
    }
    const last = pts[pts.length - 1];
    ctx.lineTo(last.x, last.y);
  };

  // Translucent area fill
  buildPath();
  ctx.lineTo(cw, ch);
  ctx.lineTo(0, ch);
  ctx.closePath();
  const grad = ctx.createLinearGradient(0, 0, 0, ch);
  grad.addColorStop(0, hexToRgba(accent, 0.28));
  grad.addColorStop(1, hexToRgba(accent, 0.02));
  ctx.fillStyle = grad;
  ctx.fill();

  // Crisp 1.6px anti-aliased stroke
  buildPath();
  ctx.strokeStyle = accent;
  ctx.lineWidth = 1.6;
  ctx.lineJoin = "round";
  ctx.stroke();
}

/* ==================== Input, Clipboard & Parsing ==================== */
async function pickDefaultDirectory() {
  const dir = await dialog.open({ directory: true, title: "选择默认保存目录" });
  if (dir) {
    state.prefs.Directory = dir;
    await savePrefs();
    renderInspector();
  }
}

async function pickTempSaveDir() {
  try {
    const dir = await dialog.open({ directory: true, title: "临时更改本次保存目录" });
    if (dir) {
      state.tempSaveDir = dir;
      $("probe-save-dir").textContent = shortFolderName(dir);
      $("btn-temp-dir").title = `本次保存到：${dir}`;
      renderInspector();
      showToast(`本次任务将保存到：${shortFolderName(dir)}`);
    }
  } catch (err) {
    showToast(String(err));
  }
}

function resetNewPage() {
  ++parseInputSequence;
  cancelActiveInspection(false);
  $("url-input").value = "";
  $("probe-card").classList.add("hidden");
  $("batch-list").classList.add("hidden");
  $("parse-status").classList.add("hidden");
  state.currentProbe = null;
  state.clipRange = null;
  state.clipInvalid = false;
  $("detected-chips").innerHTML = `<span class="a-hint">Ctrl+Enter 立即解析 · 支持批量链接与本地拖拽</span>`;
  updateQuickHubVisibility();
  renderInspector();
}

async function updateDetectedChips() {
  const txt = $("url-input").value.trim();
  if (!txt) {
    $("detected-chips").innerHTML = `<span class="a-hint">Ctrl+Enter 立即解析 · 支持批量链接与本地拖拽</span>`;
    return;
  }
  const res = await invoke("parse_links", { text: txt });
  if (res.links.length > 0) {
    $("detected-chips").innerHTML = res.links.slice(0, 5)
      .map((l) => `<span class="a-pill accent">${esc(l.site)}</span>`)
      .join("") + (res.links.length > 5 ? `<span class="a-pill">+${res.links.length - 5} 条</span>` : "");
  } else {
    $("detected-chips").innerHTML = `<span class="a-hint">暂未识别到有效链接</span>`;
  }
}

async function handlePasteFromClipboard() {
  let text = "";
  try { text = (await invoke("read_clipboard")) || ""; } catch { /* ignore */ }
  if (!text && navigator.clipboard?.readText) {
    try { text = await navigator.clipboard.readText(); } catch { /* ignore */ }
  }
  if (!text.trim()) {
    $("url-input").focus();
    return showToast("剪贴板里暂时没有可粘贴的文字。");
  }
  switchPage("new");
  $("url-input").value = text.trim();
  await updateDetectedChips();
  await handleParseInput();
}

function clearSnifferRebind() {
  state.snifferRebindJobId = null;
  state.snifferRebindJobTitle = "";
  renderSniffer();
}

function openSnifferWithUrl(url = "", rebindJob = null) {
  if (rebindJob && rebindJob.Id) {
    state.snifferRebindJobId = rebindJob.Id;
    state.snifferRebindJobTitle = rebindJob.Title || "未命名任务";
  } else {
    state.snifferRebindJobId = null;
    state.snifferRebindJobTitle = "";
  }
  switchPage("sniffer");
  if (url && /^https?:\/\//i.test(url)) {
    $("sniffer-url-input").value = url;
    handleSnifferGo();
  } else {
    $("sniffer-url-input").focus();
  }
}

let parseInputSequence = 0;
async function handleParseInput() {
  const sequence = ++parseInputSequence;
  const raw = $("url-input").value.trim();
  if (!raw) return showToast("请先粘贴至少一个链接或磁力地址。");
  const parsed = await invoke("parse_links", { text: raw });
  if (sequence !== parseInputSequence || $("url-input").value.trim() !== raw) return;
  if (parsed.links.length === 0) {
    return showToast(parsed.invalidMagnets > 0 ? "磁力链接不完整，请重新复制完整的 magnet:? 链接。" : "未识别到有效的网页链接或磁力地址。");
  }
  $("probe-card").classList.add("hidden");
  $("batch-list").classList.add("hidden");
  state.currentProbe = null;
  updateQuickHubVisibility();

  if (parsed.links.length === 1) {
    const item = parsed.links[0];
    if (item.isMagnet) return inspectMagnet(item.url);
    return inspectSingleUrl(item.url);
  }

  cancelActiveInspection(false);
  state.batchTempDir = "";
  const box = $("batch-list");
  box.classList.remove("hidden");
  box.innerHTML = `
    <div class="a-batch-head">
      <span>共识别到 <strong>${parsed.links.length}</strong> 条链接</span>
      <div class="a-inline">
        <button class="a-btn subtle sm" id="btn-batch-pick-dir" title="临时更改本次批量保存目录">保存到：<span id="batch-dir-label">${esc(shortFolderName(state.prefs?.Directory))}</span></button>
        <button class="a-btn primary sm" id="btn-batch-enqueue-all">全部按默认画质加入队列</button>
      </div>
    </div>
    ${parsed.links.map((l, idx) => `
      <div class="a-batch-row">
        <span class="a-pill accent">${esc(l.site)}</span>
        <div class="a-batch-url" title="${esc(l.url)}">${esc(l.url)}</div>
        <button class="a-btn sm" data-batch-idx="${idx}">解析</button>
      </div>
    `).join("")}
  `;
  box.querySelectorAll("[data-batch-idx]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const l = parsed.links[Number(btn.dataset.batchIdx)];
      if (l.isMagnet) inspectMagnet(l.url);
      else inspectSingleUrl(l.url);
    });
  });
  $("btn-batch-pick-dir").addEventListener("click", async () => {
    const dir = await dialog.open({ directory: true, defaultPath: state.batchTempDir || state.prefs?.Directory || undefined });
    if (dir) {
      state.batchTempDir = dir;
      $("batch-dir-label").textContent = shortFolderName(dir);
    }
  });
  $("btn-batch-enqueue-all").addEventListener("click", () => enqueueBatchLinks(parsed.links));
  updateQuickHubVisibility();
}

function buildDefaultCompanionsForProbe(probe) {
  const c = state.prefs?.Companions;
  if (!c) return null;
  const sub = c.Subtitles || "None";
  const saveCover = Boolean(c.SaveCover);
  const saveDanmaku = Boolean(c.SaveDanmaku) && Boolean(probe?.HasDanmaku);
  if (sub === "None" && !saveCover && !saveDanmaku) return null;
  return {
    Subtitles: sub,
    SubtitleLangs: c.SubtitleLangs || "zh-Hans,zh-Hant,zh,en",
    IncludeAutoSubs: Boolean(c.IncludeAutoSubs),
    SaveCover: saveCover,
    SaveDanmaku: saveDanmaku,
  };
}

async function pickQualityForOverride(formats, prefValue) {
  if (!formats || formats.length === 0) return null;
  if (!prefValue || prefValue === "default") {
    const groups = await invoke("view_group_formats", { formats });
    return formats[groups.recommendedIdx || 0] || formats[0];
  }
  const want = Number(prefValue);
  if (want === -1) return formats.find((f) => effectiveKind(f) === "Audio" && f.AudioFormat === "original") || formats[0];
  if (want === -2) return formats.find((f) => effectiveKind(f) === "Audio" && f.AudioFormat === "mp3") || formats[0];
  if (want === -3) return formats.find((f) => effectiveKind(f) === "Audio" && f.AudioFormat === "flac") || formats[0];
  const videos = formats.filter((f) => effectiveKind(f) === "Video");
  if (videos.length === 0) return formats[0];
  if (want === 0) return videos[0];
  const under = videos.filter((v) => v.Pixels > 0 && v.Pixels <= want);
  return under[0] || videos[videos.length - 1] || videos[0];
}

async function enqueueBatchLinks(links) {
  cancelActiveInspection(false);
  const httpLinks = links.filter((l) => !l.isMagnet);
  if (httpLinks.length === 0) return showToast("磁力链接需要先逐条勾选文件。");
  state.batchAbort = false;
  let ok = 0, fail = 0, skippedPlaylist = 0, done = 0;
  const total = httpLinks.length;
  const cancelBatch = () => {
    state.batchAbort = true;
    invoke("cancel_inspect").catch(() => {});
  };
  let nextIdx = 0;
  const worker = async () => {
    while (!state.batchAbort) {
      const i = nextIdx++;
      if (i >= total) break;
      setParseLoading(`正在批量解析并加入队列 (${done + 1} / ${total})…`, cancelBatch, "停止加入");
      try {
        const p = await invoke("inspect_url", { url: httpLinks[i].url, item: null, page: 0, concurrent: true });
        if (state.batchAbort) break;
        if (p.Entries && p.Entries.length > 0) {
          skippedPlaylist++;
          done++;
          continue;
        }
        if (p.GalleryItems && p.GalleryItems.length > 0) {
          await invoke("enqueue_job", {
            req: {
              source: { Url: httpLinks[i].url, Item: null, FromPage: false },
              title: p.Title || "图文相册",
              author: p.Author || "",
              quality: { Selector: "gallery", Kind: "Gallery" },
              directory: state.batchTempDir || null,
              thumbnail: p.Thumbnail || "",
              gallery: {
                Indices: p.GalleryItems.map((it) => it.Index),
                IncludeLivePhotos: true,
                IncludeMusic: Boolean(p.GalleryMusicUrl),
                ConvertWebpToJpg: Boolean(state.prefs?.ConvertWebpToJpg),
              },
            },
          });
          ok++;
          done++;
          continue;
        }
        if (!p.Formats?.length) { fail++; done++; continue; }
        const groups = await invoke("view_group_formats", { formats: p.Formats });
        const q = p.Formats[groups.recommendedIdx || 0] || p.Formats[0];
        await invoke("enqueue_job", {
          req: {
            source: { Url: httpLinks[i].url, Item: null, FromPage: false },
            title: p.Title || "未命名媒体",
            author: p.Author || "",
            quality: q,
            directory: state.batchTempDir || null,
            thumbnail: p.Thumbnail || "",
            duration: p.Duration || "",
            direct: p.Direct || null,
            companions: effectiveKind(q) === "Video" ? buildDefaultCompanionsForProbe(p) : null,
          },
        });
        ok++;
      } catch {
        if (!state.batchAbort) fail++;
      }
      done++;
    }
  };
  await Promise.all([worker(), worker()]);
  clearParseStatus();
  const extras = [];
  if (skippedPlaylist > 0) extras.push(`${skippedPlaylist} 条合集需单独选集`);
  if (fail > 0) extras.push(`跳过 ${fail} 条`);
  if (state.batchAbort) extras.push("已手动停止");
  showToast(`批量完成：成功加入 ${ok} 个任务${extras.length ? `（${extras.join("，")}）` : ""}`);
  if (ok > 0) switchPage("queue");
}

function setParseLoading(text, onCancel, cancelLabel = "取消") {
  const el = $("parse-status");
  el.className = "a-card a-status-card";
  el.innerHTML = `<span class="a-spinner"></span><span>${esc(text)}</span><button class="a-btn subtle xs a-status-cancel" id="btn-parse-cancel">${esc(cancelLabel)}</button>`;
  $("btn-parse-cancel")?.addEventListener("click", onCancel);
  updateQuickHubVisibility();
}

function setParseError(message, failedUrl = "") {
  const el = $("parse-status");
  el.className = "a-card a-status-card is-error";
  const isHttp = /^https?:\/\//i.test(failedUrl);
  const needsNet = /cookie|登录|403|401|代理|proxy|超时|网络|受限/i.test(message);
  el.innerHTML = `
    <div class="a-err-head">
      ${icon("ic-alert", "ic")}
      <div>
        <div class="a-err-title">未能直接解析该链接</div>
        <div class="a-err-detail">${esc(message)}</div>
      </div>
    </div>
    <div class="a-err-actions">
      ${isHttp ? `<button class="a-btn primary sm" id="btn-err-sniffer">${icon("ic-shield", "ic xs")}用网页识别打开</button>` : ""}
      <button class="a-btn sm" id="btn-err-retry">重试解析</button>
      ${needsNet ? `<button class="a-btn subtle sm" id="btn-err-settings">检查代理 / 登录配置</button>` : ""}
    </div>
  `;
  $("btn-err-sniffer")?.addEventListener("click", () => {
    clearParseStatus();
    openSnifferWithUrl(failedUrl);
  });
  $("btn-err-retry")?.addEventListener("click", () => {
    if (failedUrl.startsWith("magnet:")) inspectMagnet(failedUrl);
    else if (failedUrl) inspectSingleUrl(failedUrl);
    else handleParseInput();
  });
  const needsCookie = /cookie|登录|验证|401/i.test(message);
  $("btn-err-settings")?.addEventListener("click", () => {
    switchPage("settings");
    switchSettingsTab(needsCookie ? "engine" : "network");
  });
  updateQuickHubVisibility();
}

function clearParseStatus() {
  const el = $("parse-status");
  el.className = "a-card a-status-card hidden";
  el.innerHTML = "";
  updateQuickHubVisibility();
}

// A replacement cancels the old backend token. Only the current request
// owns the loading card, result and notifications, even if replies race.
let activeInspection = null;

function cancelActiveInspection(notify) {
  if (!activeInspection) return;
  activeInspection = null;
  clearParseStatus();
  invoke("cancel_inspect").catch(() => {});
  if (notify) showToast("已取消解析");
}

async function runInspection(command, args, source, label) {
  const key = JSON.stringify([command, args, source.Url]);
  if (activeInspection?.key === key) return;
  const request = { key };
  activeInspection = request;
  if ($("toast").textContent === "已取消解析") {
    $("toast").classList.add("hidden");
    $("toast").textContent = "";
  }
  $("probe-card").classList.add("hidden");
  state.currentProbe = null;
  setParseLoading(label, () => {
    if (activeInspection === request) cancelActiveInspection(true);
  });
  try {
    const res = await invoke(command, args);
    if (activeInspection !== request) return;
    if (command === "inspect_magnet") openMagnetModal(res);
    else if (res.Entries?.length) openPlaylistModal(res, source.Url);
    else if (res.GalleryItems?.length) openGalleryModal(res, source.Url);
    else await showProbeResult(res, source, args.candidateUrl ?? null, request);
    if (activeInspection === request) clearParseStatus();
  } catch (err) {
    if (activeInspection !== request) return;
    const msg = String(err);
    if (msg.includes("已取消")) clearParseStatus();
    else setParseError(msg, source.Url);
  } finally {
    if (activeInspection === request) activeInspection = null;
  }
}

function inspectSingleUrl(url, item = null) {
  return runInspection("inspect_url", { url, item, page: 0 },
    { Url: url, Item: item, FromPage: false }, "正在解析链接，请稍候…");
}

function inspectMagnet(url) {
  return runInspection("inspect_magnet", { url }, { Url: url },
    "正在查找磁力文件列表（最长等待 90 秒）…");
}

async function handlePickTorrent() {
  const path = await dialog.open({ filters: [{ name: "BitTorrent 种子", extensions: ["torrent"] }] });
  if (path) await handleImportTorrentPath(path);
}

async function handleImportTorrentPath(path) {
  try {
    const cat = await invoke("import_torrent_file", { path });
    openMagnetModal(cat);
  } catch (err) {
    showToast(String(err));
  }
}

const FALLBACK_SUB_PRESETS = [
  ["zh-Hans,zh-CN,zh", "简体中文"],
  ["zh-Hant,zh-TW,zh-HK", "繁体中文"],
  ["en", "英语"],
  ["ja", "日语"],
  ["ko", "韩语"],
  ["fr", "法语"],
  ["de", "德语"],
  ["es", "西班牙语"],
];

function splitLangTokens(str) {
  return String(str || "")
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

function matchPreferredTracks(tracks, prefLangStr, includeAuto) {
  const tokens = splitLangTokens(prefLangStr).map((t) => t.toLowerCase());
  const pool = includeAuto ? tracks : tracks.filter((t) => !t.Auto);
  const chosen = [];
  const matchesToken = (code, tok) => {
    const c = code.toLowerCase();
    const base = c.replace(/-orig$/, "");
    if (c === tok || base === tok) return true;
    if (tok === "zh-hans" && (base === "zh-cn" || base === "zh-sg" || base.startsWith("zh-hans-"))) return true;
    if (tok === "zh-hant" && (base === "zh-tw" || base === "zh-hk" || base.startsWith("zh-hant-"))) return true;
    if (tok === "en" && (base === "en-us" || base === "en-gb")) return true;
    return false;
  };
  for (const t of pool) {
    if (tokens.some((tok) => matchesToken(t.Code, tok)) && !chosen.includes(t.Code)) {
      chosen.push(t.Code);
    }
  }
  if (chosen.length === 0 && pool.length > 0) {
    chosen.push(pool[0].Code);
  }
  return chosen;
}

function selectedSubLabels(probe) {
  const tracks = probe?.SubtitleTracks || [];
  if (tracks.length > 0) {
    const map = new Map(tracks.map((t) => [t.Code, t.Label || t.Code]));
    return state.selectedSubCodes.map((c) => map.get(c) || c);
  }
  const tokens = splitLangTokens(state.companions.subtitleLanguages);
  const labels = [];
  for (const [codes, lbl] of FALLBACK_SUB_PRESETS) {
    if (codes.split(",").some((c) => tokens.includes(c))) labels.push(lbl);
  }
  const custom = splitLangTokens(state.subCustomLangs);
  return [...labels, ...custom];
}

async function showProbeResult(probe, source, snifferCandidateUrl, request = null) {
  const groups = await invoke("view_group_formats", { formats: probe.Formats || [] });
  if (request && activeInspection !== request) return;
  state.currentProbe = probe;
  state.currentSource = source;
  state.currentSnifferUrl = snifferCandidateUrl;
  state.tempSaveDir = "";
  state.clipRange = null;
  state.clipInvalid = false;
  state.subSearchQuery = "";
  state.subShowAllAuto = false;
  state.subCustomLangs = "";

  const savedComp = state.prefs?.Companions || {};
  const defaultLangs = savedComp.SubtitleLangs || "zh-Hans,zh-Hant,zh,en";
  const tracks = probe.SubtitleTracks || [];
  const manualTracks = tracks.filter((t) => !t.Auto);
  const autoTracks = tracks.filter((t) => t.Auto);
  let includeAuto = Boolean(savedComp.IncludeAutoSubs);
  if (manualTracks.length === 0 && autoTracks.length > 0) {
    includeAuto = true;
  }

  state.selectedSubCodes = tracks.length > 0
    ? matchPreferredTracks(tracks, defaultLangs, includeAuto)
    : [];

  state.companions = {
    subtitleMode: savedComp.Subtitles || "None",
    subtitleLanguages: tracks.length > 0
      ? (state.selectedSubCodes.join(",") || defaultLangs)
      : defaultLangs,
    includeAutoSubs: includeAuto,
    saveCover: Boolean(savedComp.SaveCover),
    saveDanmaku: Boolean(savedComp.SaveDanmaku) && Boolean(probe.HasDanmaku),
  };

  state.selectedQualityIdx = groups.recommendedIdx || 0;

  const thumb = $("probe-thumb");
  const fb = $("probe-thumb-fallback");
  const isRealThumb = probe.Thumbnail && !probe.Thumbnail.endsWith("/logo.png") && probe.Thumbnail !== "./logo.png";
  if (isRealThumb) {
    thumb.src = probe.Thumbnail;
    thumb.classList.remove("hidden");
    fb.classList.add("hidden");
    thumb.onerror = () => { thumb.classList.add("hidden"); fb.classList.remove("hidden"); };
  } else {
    thumb.classList.add("hidden");
    fb.classList.remove("hidden");
    fb.querySelector("use")?.setAttribute("href", `#${kindIconId(effectiveKind(probe.Formats?.[0]))}`);
  }

  const badges = [];
  if (snifferCandidateUrl) badges.push(`<span class="a-pill accent">网页隐私识别</span>`);
  if (manualTracks.length > 0 && autoTracks.length > 0) {
    badges.push(`<span class="a-pill green">人工字幕 ${manualTracks.length} 种 · 含自动字幕</span>`);
  } else if (manualTracks.length > 0) {
    badges.push(`<span class="a-pill green">人工字幕 ${manualTracks.length} 种</span>`);
  } else if (autoTracks.length > 0) {
    badges.push(`<span class="a-pill green">自动字幕 ${autoTracks.length} 种</span>`);
  } else if (probe.HasSubtitles) {
    badges.push(`<span class="a-pill green">含字幕</span>`);
  }
  if (probe.HasDanmaku) badges.push(`<span class="a-pill green">含 B 站弹幕</span>`);
  if (probe.Direct?.SupportsRange) badges.push(`<span class="a-pill accent">多线程加速</span>`);
  $("probe-badges").innerHTML = badges.join("");
  $("probe-title").textContent = probe.Title || "未命名媒体";
  $("probe-meta").textContent = [probe.Author, probe.Duration, probe.Direct ? fmtSize(probe.Direct.ContentLength) : ""].filter(Boolean).join("  ·  ");

  const showHeaders = groups.videos.length > 0 && groups.audios.length > 0;
  const renderChip = (c) => `
    <button type="button" class="a-q-chip ${c.index === state.selectedQualityIdx ? "active" : ""}" data-qidx="${c.index}">
      <span class="a-q-top">
        <span>${esc(c.label)}</span>
        ${c.fpsTag ? `<span class="a-q-tag">${esc(c.fpsTag)}</span>` : ""}
        ${c.recommended ? `<span class="a-q-tag">推荐</span>` : ""}
      </span>
      <span class="a-q-sub">${esc([c.codec, c.sub].filter((v, i, parts) => v && parts.indexOf(v) === i).join(" · "))}</span>
    </button>
  `;

  let html = "";
  if (groups.videos.length > 0) {
    html += `<div class="a-q-group"><div class="a-sec-label">${icon("ic-film", "ic xs")}${showHeaders ? "视频画质" : "选择画质"}</div><div class="a-q-grid">${groups.videos.map(renderChip).join("")}</div></div>`;
  }
  if (groups.audios.length > 0) {
    html += `<div class="a-q-group"><div class="a-sec-label">${icon("ic-music", "ic xs")}${showHeaders ? "仅提取音频" : "选择音频格式"}</div><div class="a-q-grid">${groups.audios.map(renderChip).join("")}</div></div>`;
  }
  if (groups.others.length > 0) {
    html += `<div class="a-q-group"><div class="a-sec-label">下载方式</div><div class="a-q-grid">${groups.others.map(renderChip).join("")}</div></div>`;
  }

  const container = $("quality-groups");
  container.innerHTML = html;
  container.querySelectorAll(".a-q-chip").forEach((b) => {
    b.addEventListener("click", () => {
      state.selectedQualityIdx = Number(b.dataset.qidx);
      container.querySelectorAll(".a-q-chip").forEach((x) => x.classList.toggle("active", x === b));
    });
  });

  const isFile = effectiveKind(probe.Formats?.[0]) === "File";
  $("btn-focus-clip").classList.toggle("hidden", isFile);
  $("btn-focus-companions").classList.toggle("hidden", isFile);
  $("probe-save-dir").textContent = shortFolderName(state.prefs?.Directory);
  $("btn-temp-dir").title = `保存到：${state.prefs?.Directory || "默认目录"}（点击可临时更改）`;
  updateProbeExtraButtons();

  $("probe-card").classList.remove("hidden");
  updateQuickHubVisibility();
  renderInspector();
}

function updateProbeExtraButtons() {
  const clipBtn = $("btn-focus-clip");
  const hasClip = Boolean(state.clipRange || state.clipInvalid);
  $("insp-clip-reset")?.classList.toggle("hidden", !hasClip);
  $("insp-clip-hint")?.classList.toggle("hidden", hasClip);
  if (state.clipRange) {
    clipBtn.classList.add("subtle", "active");
    const endTxt = state.clipRange.EndSeconds != null ? fmtSecClock(state.clipRange.EndSeconds) : "结尾";
    $("btn-clip-label").textContent = `截取 ${fmtSecClock(state.clipRange.StartSeconds)}–${endTxt}`;
  } else {
    clipBtn.classList.remove("subtle", "active");
    $("btn-clip-label").textContent = "片段截取";
  }

  const parts = [];
  if (state.companions.subtitleMode !== "None") {
    const modeLbl = state.companions.subtitleMode === "Embed" ? "内嵌字幕" : "外挂字幕";
    const lbls = selectedSubLabels(state.currentProbe);
    if (lbls.length > 0) {
      const brief = lbls.slice(0, 2).join("、") + (lbls.length > 2 ? ` +${lbls.length - 2}` : "");
      parts.push(`${modeLbl} (${brief})`);
    } else {
      parts.push(modeLbl);
    }
  }
  if (state.companions.saveCover) parts.push("封面");
  if (state.companions.saveDanmaku) parts.push("弹幕");
  const compBtn = $("btn-focus-companions");
  compBtn.classList.toggle("subtle", parts.length > 0);
  compBtn.classList.toggle("active", parts.length > 0);
  $("btn-comp-label").textContent = parts.length > 0 ? `已选：${parts.join(" + ")}` : "字幕 / 封面 / 弹幕";
}

async function handleEnqueueCurrent() {
  if (!state.currentProbe) return;
  if (state.clipInvalid) {
    setInspectorOpen(true);
    return showToast("片段截取时间格式无效，请修正后再开始下载。");
  }
  const q = state.currentProbe.Formats[state.selectedQualityIdx] || state.currentProbe.Formats[0];
  const tracks = state.currentProbe.SubtitleTracks || [];
  let effectiveLangs = state.companions.subtitleLanguages;
  let effectiveAuto = Boolean(state.companions.includeAutoSubs);
  if (state.companions.subtitleMode !== "None") {
    if (tracks.length > 0) {
      if (state.selectedSubCodes.length === 0) {
        setInspectorOpen(true);
        renderInspector();
        return showToast("请至少选择一种字幕语言，或将字幕改为「不下载字幕」。");
      }
      effectiveLangs = state.selectedSubCodes.join(",");
      if (state.selectedSubCodes.some((c) => tracks.find((t) => t.Code === c)?.Auto)) {
        effectiveAuto = true;
      }
    } else if (!splitLangTokens(effectiveLangs).length) {
      effectiveLangs = "zh-Hans,zh-Hant,zh,en";
    }
  }
  const hasComp = state.companions.subtitleMode !== "None" || state.companions.saveCover || state.companions.saveDanmaku;
  try {
    await invoke("enqueue_job", {
      req: {
        source: state.currentSource,
        title: state.currentProbe.Title,
        author: state.currentProbe.Author || "",
        quality: q,
        directory: state.tempSaveDir || null,
        thumbnail: state.currentProbe.Thumbnail || "",
        duration: state.currentProbe.Duration || "",
        direct: state.currentProbe.Direct || null,
        clip: state.clipRange,
        companions: hasComp ? {
          Subtitles: state.companions.subtitleMode,
          SubtitleLangs: effectiveLangs,
          IncludeAutoSubs: effectiveAuto,
          SaveCover: state.companions.saveCover,
          SaveDanmaku: state.companions.saveDanmaku,
        } : null,
        snifferCandidateUrl: state.currentSnifferUrl,
      },
    });
    showToast(state.currentSnifferUrl
      ? "已加入下载队列（下载期间请保持隐私识别窗口开启，可最小化）"
      : "已加入下载队列！");
    state.currentProbe = null;
    $("probe-card").classList.add("hidden");
    updateQuickHubVisibility();
    switchPage("queue");
  } catch (err) {
    showToast(String(err));
  }
}

/* ==================== Argus Context-Aware Right Inspector ==================== */
async function renderInspector() {
  const pane = $("inspector-pane");
  if (!pane || !state.inspectorOpen) return;

  // Mode 1: Active Probe on New page -> Inline Clip Timeline + Companions + Temp Folder!
  if (state.activePage === "new" && state.currentProbe) {
    const p = state.currentProbe;
    const isFile = effectiveKind(p.Formats?.[0]) === "File";
    const maxDur = p.DurationSeconds || 0;
    const curStart = state.clipRange ? state.clipRange.StartSeconds : 0;
    const curEnd = state.clipRange?.EndSeconds != null ? Math.min(maxDur, state.clipRange.EndSeconds) : maxDur;

    pane.innerHTML = `
      <div class="a-insp-head">
        <div class="a-insp-title">${icon("ic-sliders", "ic")}<span>下载参数配置</span></div>
        <button class="a-icon-btn" id="insp-close-btn" title="收起面板 (Ctrl+B)">${icon("ic-x", "ic xs")}</button>
      </div>

      <div class="a-insp-section">
        <div class="a-insp-sec-title"><span>保存目录</span><button class="a-btn subtle xs" id="insp-pick-temp">更改</button></div>
        <div class="a-insp-path">${esc(state.tempSaveDir || state.prefs?.Directory || "默认目录")}</div>
      </div>

      ${!isFile ? `
      <div class="a-insp-section">
        <div class="a-insp-sec-title">
          <span>片段截取</span>
          <button class="a-btn subtle xs ${state.clipRange || state.clipInvalid ? "" : "hidden"}" id="insp-clip-reset">重置完整</button>
          <span id="insp-clip-hint" class="muted ${state.clipRange || state.clipInvalid ? "hidden" : ""}">留空下完整</span>
        </div>
        ${maxDur > 2 ? `
          <div class="a-clip-times tabular">
            <span id="insp-tl-s">${fmtSecClock(curStart)}</span>
            <span class="muted">总长 ${fmtSecClock(maxDur)}</span>
            <span id="insp-tl-e">${fmtSecClock(curEnd)}</span>
          </div>
          <div class="a-clip-wrap">
            <div class="a-clip-rail"></div>
            <div class="a-clip-hl" id="insp-clip-hl"></div>
            <input type="range" id="insp-slider-s" min="0" max="${maxDur}" step="0.001" value="${curStart}" />
            <input type="range" id="insp-slider-e" min="0" max="${maxDur}" step="0.001" value="${curEnd}" />
          </div>
        ` : ""}
        <div class="a-clip-inputs">
          <div>
            <label class="a-field-lbl" for="insp-clip-start">开始时间</label>
            <input type="text" id="insp-clip-start" class="a-input full tabular" placeholder="00:00" value="${state.clipRange && state.clipRange.StartSeconds > 0 ? fmtSecClock(state.clipRange.StartSeconds) : ""}" />
          </div>
          <div>
            <label class="a-field-lbl" for="insp-clip-end">结束时间</label>
            <input type="text" id="insp-clip-end" class="a-input full tabular" placeholder="到结尾" value="${state.clipRange?.EndSeconds != null ? fmtSecClock(state.clipRange.EndSeconds) : ""}" />
          </div>
        </div>
        <div class="a-err-inline hidden" id="insp-clip-err"></div>
      </div>

      <div class="a-insp-section">
        <div class="a-insp-sec-title">
          <span>字幕 / 封面 / 弹幕</span>
          <button class="a-btn subtle xs" id="insp-save-comp-default" title="保存当前字幕模式、语言与附加选项为新视频默认值">设为默认</button>
        </div>
        <select id="insp-sub-mode" class="a-select full">
          <option value="None" ${state.companions.subtitleMode === "None" ? "selected" : ""}>不下载字幕</option>
          <option value="External" ${state.companions.subtitleMode === "External" ? "selected" : ""}>保存外挂字幕（SRT，推荐）</option>
          <option value="Embed" ${state.companions.subtitleMode === "Embed" ? "selected" : ""}>内嵌到视频轨道</option>
        </select>

        <div id="insp-lang-box" class="${state.companions.subtitleMode === "None" ? "hidden" : ""}">
          ${renderInspectorSubtitlePickerHtml(p)}
        </div>

        <label class="a-check-row">
          <input type="checkbox" id="insp-cover" ${state.companions.saveCover ? "checked" : ""} />
          <span>同时保存高清封面图</span>
        </label>
        <label class="a-check-row">
          <input type="checkbox" id="insp-danmaku" ${state.companions.saveDanmaku ? "checked" : ""} />
          <span>同时保存 B 站弹幕（外挂 ASS）</span>
        </label>
      </div>
      ` : ""}
    `;
    bindProbeInspectorEvents(maxDur);
    return;
  }

  // Mode 2: Selected Queue / Completed Job -> Argus Precision Detail Inspector!
  if ((state.activePage === "queue" || state.activePage === "done") && state.selectedJobId) {
    const id = state.selectedJobId;
    const before = state.progress.get(id);
    const vm = await invoke("view_inspect_job", { id }).catch(() => null);
    if (state.selectedJobId !== id || !["queue", "done"].includes(state.activePage)) return;
    if (vm) {
      const job = state.jobs.find((j) => j.Id === vm.id) || null;
      const pillCls = vm.phase === "Failed" ? "danger"
        : vm.phase === "Completed" ? "green"
        : (vm.phase === "Paused" || vm.phase === "Pausing") ? "amber" : "accent";
      pane.innerHTML = `
        <div class="a-insp-head">
          <div class="a-insp-title">${icon(kindIconId(vm.kind), "ic")}<span>任务检查器</span></div>
          <button class="a-icon-btn" id="insp-close-btn" title="收起面板 (Ctrl+B)">${icon("ic-x", "ic xs")}</button>
        </div>

        <div class="a-insp-section">
          <div style="display:flex;align-items:center;gap:6px;margin-bottom:6px">
            <span class="a-pill ${pillCls}">${esc(vm.phaseLabel)}</span>
            <span class="a-pill">${esc(vm.qualityBadge)}</span>
            ${vm.site ? `<span class="a-pill">${esc(vm.site)}</span>` : ""}
          </div>
          <div style="font-size:13.5px;font-weight:500;line-height:1.4;margin-bottom:4px">${esc(vm.title)}</div>
          ${vm.author ? `<div class="small muted">${esc(vm.author)}${vm.duration ? ` · ${esc(vm.duration)}` : ""}</div>` : ""}
        </div>

        ${vm.phase === "Completed" ? `
        <div class="a-insp-section">
          <div class="a-insp-sec-title"><span>文件信息</span><span class="tabular">100%</span></div>
          <div class="a-kv-grid tabular">
            <div class="a-kv">
              <div class="a-kv-k">文件大小</div>
              <div class="a-kv-v big">${esc(vm.fileSizeLabel || "—")}</div>
            </div>
            <div class="a-kv">
              <div class="a-kv-k">规格 / 时长</div>
              <div class="a-kv-v">${esc([vm.qualityBadge, vm.duration].filter(Boolean).join(" · ") || "—")}</div>
            </div>
            ${vm.completedLabel ? `<div class="a-kv"><div class="a-kv-k">保存时间</div><div class="a-kv-v">${esc(vm.completedLabel)}</div></div>` : ""}
          </div>
        </div>
        ` : `
        <div class="a-insp-section">
          <div class="a-insp-sec-title"><span>传输指标</span><span class="tabular" id="insp-live-pct">${vm.percent.toFixed(1)}%</span></div>
          <div class="a-kv-grid tabular">
            <div class="a-kv">
              <div class="a-kv-k">当前速度</div>
              <div class="a-kv-v big" id="insp-live-speed">${esc(vm.speed.value)}<span class="a-kv-unit">${esc(vm.speed.unit)}</span></div>
            </div>
            <div class="a-kv">
              <div class="a-kv-k">已下载 / 传输总量</div>
              <div class="a-kv-v" id="insp-live-bytes">${esc(vm.bytesLabel || vm.fileSizeLabel || "—")}</div>
            </div>
            <div class="a-kv">
              <div class="a-kv-k">预计剩余</div>
              <div class="a-kv-v" id="insp-live-eta">${esc(vm.etaLabel || "—")}</div>
            </div>
            ${vm.kind === "Magnet" ? `<div class="a-kv"><div class="a-kv-k">活跃节点</div><div class="a-kv-v" id="insp-live-peers">${vm.peers != null ? `${vm.peers} 个节点` : "—"}</div></div>` : ""}
            ${vm.clipLabel ? `<div class="a-kv"><div class="a-kv-k">片段范围</div><div class="a-kv-v">${esc(vm.clipLabel)}</div></div>` : ""}
            ${vm.companionsLabel ? `<div class="a-kv"><div class="a-kv-k">附加内容</div><div class="a-kv-v">${esc(vm.companionsLabel)}</div></div>` : ""}
          </div>
        </div>
        `}

        ${vm.sourceUrl ? `
          <div class="a-insp-section">
            <div class="a-insp-sec-title"><span>源链接</span><button class="a-btn subtle xs" id="insp-act-copy-src">复制</button></div>
            <div class="a-insp-src-row">
              <div class="a-insp-src-url" title="${esc(vm.sourceUrl)}">${esc(vm.sourceUrl)}</div>
            </div>
          </div>
        ` : ""}

        ${vm.error ? `
          <div class="a-insp-section" style="background:var(--a-danger-soft);border-color:var(--a-danger-stroke)">
            <div class="a-insp-sec-title" style="color:var(--a-danger)"><span>错误详情</span></div>
            <div class="small" style="color:var(--a-ink);line-height:1.5">${esc(vm.error)}</div>
            ${vm.canSniff ? `<div class="a-insp-actions"><button class="a-btn primary sm" id="insp-act-sniff">${icon("ic-shield", "ic xs")}${job?.Source?.FromPage ? "重连网页会话" : "用网页识别打开"}</button></div>` : ""}
          </div>
        ` : (vm.canSniff ? `
          <div class="a-insp-section">
            <div class="a-insp-sec-title"><span>网页会话续传</span></div>
            <div class="small muted" style="line-height:1.5">网页视频重启或关闭隐私窗后需重新打开原网页播放以恢复断点续传。</div>
            <div class="a-insp-actions"><button class="a-btn primary sm" id="insp-act-sniff">${icon("ic-shield", "ic xs")}重连网页会话</button></div>
          </div>
        ` : "")}

        <div class="a-insp-section">
          <div class="a-insp-sec-title"><span>${vm.filePath ? "保存路径" : "目标目录"}</span></div>
          <div class="a-insp-path">${esc(vm.filePath || vm.directory)}</div>
          ${vm.companionFiles && vm.companionFiles.length > 0 ? `
            <div class="a-insp-sec-title" style="margin-top:9px"><span>已保存附件 (${vm.companionFiles.length})</span></div>
            <div class="small muted mono" style="line-height:1.6;word-break:break-all">${vm.companionFiles.map((f) => esc(shortFolderName(f))).join("<br/>")}</div>
          ` : ""}
          <div class="a-insp-actions">
            ${vm.canPause ? `<button class="a-btn sm" id="insp-act-pause">暂停</button>` : ""}
            ${vm.canResume ? `<button class="a-btn primary sm" id="insp-act-resume">${vm.phase === "Failed" ? "重试" : "继续"}</button>` : ""}
            ${vm.kind === "Magnet" && (vm.phase === "Paused" || vm.phase === "Failed") ? `<button class="a-btn sm" id="insp-act-edit-mag">修改选集</button>` : ""}
            ${vm.canOpen ? `<button class="a-btn primary sm" id="insp-act-open">打开文件</button>` : ""}
            ${vm.canReveal ? `<button class="a-btn sm" id="insp-act-reveal">打开文件夹</button>` : ""}
            ${vm.sourceUrl && (vm.phase === "Completed" || vm.phase === "Failed") ? `<button class="a-btn sm" id="insp-act-redownload">重新解析</button>` : ""}
            ${vm.phase === "Completed" ? `<button class="a-btn danger sm" id="insp-act-del-file">${state.deleteFileArmedId === vm.id ? "确认删文件？" : "删除本地文件"}</button>` : ""}
            <button class="a-btn ${vm.phase === "Completed" ? "subtle" : "danger"} sm" id="insp-act-remove">${vm.phase === "Completed" ? "仅移记录" : "删除任务"}</button>
          </div>
        </div>
      `;
      $("insp-close-btn")?.addEventListener("click", () => setInspectorOpen(false));
      // Only an event received during this request can supersede the snapshot.
      const latest = state.progress.get(id);
      if (latest && latest !== before && ["Downloading", "Processing"].includes(vm.phase)) {
        patchInspectorLive(latest.transfer);
      }
      $("insp-act-copy-src")?.addEventListener("click", () => copyTextToClipboard(vm.sourceUrl, "源链接已复制"));
      $("insp-act-pause")?.addEventListener("click", () => invoke("pause_job", { id: vm.id }));
      $("insp-act-resume")?.addEventListener("click", () => invoke("resume_job", { id: vm.id }));
      $("insp-act-edit-mag")?.addEventListener("click", () => handleEditMagnetJob(vm.id));
      $("insp-act-open")?.addEventListener("click", () => invoke("open_path", { path: vm.filePath }).catch(showToast));
      $("insp-act-reveal")?.addEventListener("click", () => invoke("reveal_in_folder", { path: vm.filePath }).catch(showToast));
      $("insp-act-redownload")?.addEventListener("click", () => handleRedownloadJob(job, vm.sourceUrl));
      $("insp-act-sniff")?.addEventListener("click", () => openSnifferWithUrl(vm.sourceUrl, job));
      $("insp-act-del-file")?.addEventListener("click", async () => {
        if (state.deleteFileArmedId !== vm.id) {
          state.deleteFileArmedId = vm.id;
          clearTimeout(state.deleteFileArmedTimer);
          state.deleteFileArmedTimer = setTimeout(() => {
            state.deleteFileArmedId = null;
            renderInspector();
          }, 3500);
          renderInspector();
          return;
        }
        clearTimeout(state.deleteFileArmedTimer);
        state.deleteFileArmedId = null;
        state.selectedJobId = null;
        await invoke("remove_job", { id: vm.id, deleteTemp: false, deleteFiles: true });
        showToast("已删除本地文件与记录");
      });
      $("insp-act-remove")?.addEventListener("click", () => {
        state.selectedJobId = null;
        invoke("remove_job", { id: vm.id, deleteTemp: true, deleteFiles: false });
      });
      return;
    }
  }

  // Mode 3: Default Overview (mirrors Argus's "本机配置" idle inspector!)
  const d = state.dashboard;
  const spdVal = d?.totalSpeed?.value || "0";
  const spdUnit = d?.totalSpeed?.unit || "KB/s";
  const activeCnt = state.jobs.filter((j) => j.Phase !== "Completed").length;
  const doneCnt = state.jobs.filter((j) => j.Phase === "Completed").length;

  pane.innerHTML = `
    <div class="a-insp-head">
      <div class="a-insp-title">${icon("ic-activity", "ic")}<span>运行概况</span></div>
      <button class="a-icon-btn" id="insp-close-btn" title="收起面板 (Ctrl+B)">${icon("ic-x", "ic xs")}</button>
    </div>

    <div class="a-insp-section">
      <div class="a-insp-sec-title"><span>实时网络与队列</span></div>
      <div class="a-kv-grid tabular">
        <div class="a-kv">
          <div class="a-kv-k">当前总速</div>
          <div class="a-kv-v big" id="insp-ov-speed">${esc(spdVal)}<span class="a-kv-unit">${esc(spdUnit)}</span></div>
        </div>
        <div class="a-kv">
          <div class="a-kv-k">队列 / 已完成</div>
          <div class="a-kv-v big">${activeCnt}<span class="a-kv-unit">/ ${doneCnt}</span></div>
        </div>
        <div class="a-kv">
          <div class="a-kv-k">并发 / 直链线程</div>
          <div class="a-kv-v">${state.prefs?.Concurrency || 2} 任务 · ${state.prefs?.DirectThreads || 4} 线程</div>
        </div>
        <div class="a-kv">
          <div class="a-kv-k">全局限速</div>
          <div class="a-kv-v">${esc(d?.speedLimitLabel || "不限速")}</div>
        </div>
      </div>
    </div>

    <div class="a-insp-section">
      <div class="a-insp-sec-title"><span>默认保存位置</span><button class="a-btn subtle xs" id="insp-ov-dir">更改</button></div>
      <div class="a-insp-path">${esc(state.prefs?.Directory || "默认目录")}</div>
    </div>

    <div class="a-insp-section">
      <div class="a-insp-sec-title"><span>引擎与外观</span></div>
      <div class="a-kv-grid">
        <div class="a-kv">
          <div class="a-kv-k">解析核心</div>
          <div class="a-kv-v">${state.engineReady ? esc(state.engineVersion || "就绪") : "未就绪"}</div>
        </div>
        <div class="a-kv">
          <div class="a-kv-k">窗口材质</div>
          <div class="a-kv-v">${state.chrome?.micaSupported ? "Win11 Mica" : "Fluent 2"}</div>
        </div>
      </div>
    </div>

    <div class="a-insp-section">
      <div class="a-insp-sec-title"><span>快捷操作</span></div>
      <div class="small muted" style="line-height:1.85">
        <code>Ctrl+K</code> 顶部粘贴或搜索<br/>
        <code>Ctrl+Enter</code> 立即解析链接<br/>
        <code>Ctrl+B</code> 折叠 / 展开右侧面板
      </div>
    </div>
  `;
  $("insp-close-btn")?.addEventListener("click", () => setInspectorOpen(false));
  $("insp-ov-dir")?.addEventListener("click", pickDefaultDirectory);
}

function bindProbeInspectorEvents(maxDur) {
  $("insp-close-btn")?.addEventListener("click", () => setInspectorOpen(false));
  $("insp-pick-temp")?.addEventListener("click", pickTempSaveDir);

  const updateHl = (s, e) => {
    const hl = $("insp-clip-hl");
    if (!hl || maxDur <= 2) return;
    $("insp-tl-s").textContent = fmtSecClock(s);
    $("insp-tl-e").textContent = fmtSecClock(e);
    hl.style.left = `${(s / maxDur) * 100}%`;
    hl.style.width = `${Math.max(0, ((e - s) / maxDur) * 100)}%`;
  };

  if (maxDur > 2) {
    const sEl = $("insp-slider-s");
    const eEl = $("insp-slider-e");
    updateHl(Number(sEl.value), Number(eEl.value));

    const applyFromSliders = async () => {
      let s = Number(sEl.value), e = Number(eEl.value);
      if (s >= e) { s = Math.max(0, e - 1); sEl.value = String(s); }
      updateHl(s, e);
      $("insp-clip-start").value = s > 0 ? fmtSecClock(s) : "";
      $("insp-clip-end").value = e < maxDur ? fmtSecClock(e) : "";
      await validateAndStoreInlineClip();
    };
    sEl.addEventListener("input", applyFromSliders);
    eEl.addEventListener("input", applyFromSliders);
  }

  const syncFromInputs = async () => {
    const sRaw = $("insp-clip-start")?.value.trim() || "";
    const eRaw = $("insp-clip-end")?.value.trim() || "";
    if (maxDur > 2) {
      const ps = sRaw ? parseClockToSec(sRaw) : 0;
      const pe = eRaw ? parseClockToSec(eRaw) : maxDur;
      if ((ps !== null || !sRaw) && (pe !== null || !eRaw)) {
        let s = Math.max(0, Math.min(maxDur, ps ?? 0));
        let e = Math.max(0, Math.min(maxDur, pe ?? maxDur));
        if (s >= e) e = Math.min(maxDur, s + 1);
        $("insp-slider-s").value = String(s);
        $("insp-slider-e").value = String(e);
        updateHl(s, e);
      }
    }
    await validateAndStoreInlineClip();
  };

  $("insp-clip-start")?.addEventListener("input", syncFromInputs);
  $("insp-clip-end")?.addEventListener("input", syncFromInputs);
  $("insp-clip-start")?.addEventListener("keydown", (e) => {
    if (e.key === "Enter") { e.preventDefault(); $("insp-clip-end")?.focus(); }
  });
  $("insp-clip-reset")?.addEventListener("click", () => {
    state.clipRange = null;
    state.clipInvalid = false;
    updateProbeExtraButtons();
    renderInspector();
  });

  // Companions & real subtitle language picker
  bindSubtitlePickerEvents();
  $("insp-save-comp-default")?.addEventListener("click", async () => {
    if (!state.prefs) return;
    const tracks = state.currentProbe?.SubtitleTracks || [];
    const langs = tracks.length > 0 && state.selectedSubCodes.length > 0
      ? state.selectedSubCodes.join(",")
      : state.companions.subtitleLanguages;
    state.prefs.Companions = {
      Subtitles: state.companions.subtitleMode,
      SubtitleLangs: langs || "zh-Hans,zh-Hant,zh,en",
      IncludeAutoSubs: Boolean(state.companions.includeAutoSubs),
      SaveCover: Boolean(state.companions.saveCover),
      SaveDanmaku: Boolean(state.companions.saveDanmaku),
    };
    await savePrefs(true);
    showToast("已保存为默认字幕与附加选项");
  });
}

function renderTrackPillHtml(t, dupLabels) {
  const active = state.selectedSubCodes.includes(t.Code);
  const showCode = dupLabels.has(t.Label);
  return `<button type="button" class="a-lang-pill ${active ? "active" : ""}" data-sub-code="${esc(t.Code)}" data-sub-auto="${t.Auto ? "1" : "0"}" title="${esc(t.Label)} (${esc(t.Code)})${t.Auto ? " · 自动字幕" : " · 人工字幕"}">
    <span>${esc(t.Label)}</span>${showCode ? `<span class="a-lang-code">${esc(t.Code)}</span>` : ""}
  </button>`;
}

function buildDupLabelSet(tracks) {
  const counts = new Map();
  for (const t of tracks) counts.set(t.Label, (counts.get(t.Label) || 0) + 1);
  const dups = new Set();
  for (const [lbl, cnt] of counts) if (cnt > 1) dups.add(lbl);
  return dups;
}

function renderAutoSubListHtml(autoTracks, dupLabels) {
  const q = (state.subSearchQuery || "").trim().toLowerCase();
  const filtered = q
    ? autoTracks.filter((t) => t.Label.toLowerCase().includes(q) || t.Code.toLowerCase().includes(q))
    : autoTracks;
  if (filtered.length === 0) {
    return `<div class="small muted" style="margin-top:6px">未找到匹配的自动字幕语言</div>`;
  }
  const limit = q || state.subShowAllAuto ? filtered.length : 8;
  const shown = filtered.slice(0, limit);
  const pills = shown.map((t) => renderTrackPillHtml(t, dupLabels)).join("");
  const moreBtn = !q && filtered.length > 8
    ? `<button type="button" class="a-btn subtle xs a-sub-more" id="insp-sub-toggle-all">${state.subShowAllAuto ? "收起更多语言" : `展开全部 ${filtered.length} 种自动字幕`}</button>`
    : "";
  return `<div class="a-lang-pills">${pills}</div>${moreBtn}`;
}

function renderInspectorSubtitlePickerHtml(probe) {
  const tracks = probe?.SubtitleTracks || [];
  if (tracks.length > 0) {
    const manual = tracks.filter((t) => !t.Auto);
    const auto = tracks.filter((t) => t.Auto);
    const dups = buildDupLabelSet(tracks);
    return `
      <div class="a-sub-bar">
        <span id="insp-sub-count">已选 ${state.selectedSubCodes.length} 种语言</span>
        <div class="a-inline">
          <button type="button" class="a-btn subtle xs ${state.selectedSubCodes.length > 0 ? "" : "hidden"}" id="insp-sub-clear">清空</button>
          <button type="button" class="a-btn subtle xs" id="insp-sub-preset">常用</button>
        </div>
      </div>
      ${manual.length > 0 ? `
        <div class="a-sub-group-lbl">人工字幕 (${manual.length})</div>
        <div class="a-lang-pills" id="insp-manual-pills">
          ${manual.map((t) => renderTrackPillHtml(t, dups)).join("")}
        </div>
      ` : ""}
      ${auto.length > 0 ? `
        <label class="a-check-row" style="margin-top:9px">
          <input type="checkbox" id="insp-auto-subs" ${state.companions.includeAutoSubs ? "checked" : ""} />
          <span>包含自动生成 / 机翻字幕 (${auto.length})</span>
        </label>
        <div id="insp-auto-wrap" class="${state.companions.includeAutoSubs ? "" : "hidden"}">
          ${auto.length > 8 ? `<input type="search" id="insp-sub-search" class="a-input a-sub-search" placeholder="搜索语言（如 中文 / en / 日语 / fr）…" value="${esc(state.subSearchQuery)}" />` : ""}
          <div id="insp-auto-list">${renderAutoSubListHtml(auto, dups)}</div>
        </div>
      ` : ""}
    `;
  }

  // Fallback preset mode when platform doesn't return subtitle tracks before download
  const tokens = splitLangTokens(state.companions.subtitleLanguages);
  const hasPreset = (codes) => codes.split(",").some((c) => tokens.includes(c));
  return `
    <label class="a-check-row" style="margin-top:8px">
      <input type="checkbox" id="insp-auto-subs" ${state.companions.includeAutoSubs ? "checked" : ""} />
      <span>包含自动生成 / 机翻字幕</span>
    </label>
    <div class="a-lang-pills" id="insp-lang-pills">
      ${FALLBACK_SUB_PRESETS.map(([code, lbl]) => `<button type="button" class="a-lang-pill ${hasPreset(code) ? "active" : ""}" data-lang="${code}">${lbl}</button>`).join("")}
    </div>
    <input type="text" id="insp-sub-custom" class="a-input a-sub-search" placeholder="自定义语言码（逗号分隔，如 ru,pt,ar）" value="${esc(state.subCustomLangs)}" />
  `;
}

function bindSubtitlePickerEvents() {
  const probe = state.currentProbe;
  const tracks = probe?.SubtitleTracks || [];
  const autoTracks = tracks.filter((t) => t.Auto);
  const dups = buildDupLabelSet(tracks);

  const syncCompanionState = () => {
    const mode = $("insp-sub-mode")?.value || "None";
    $("insp-lang-box")?.classList.toggle("hidden", mode === "None");
    const includeAuto = Boolean($("insp-auto-subs")?.checked);
    let langs;
    if (tracks.length > 0) {
      langs = state.selectedSubCodes.join(",");
    } else {
      const active = [...document.querySelectorAll("#insp-lang-pills .a-lang-pill.active")].map((p) => p.dataset.lang);
      const custom = splitLangTokens($("insp-sub-custom")?.value || "");
      state.subCustomLangs = $("insp-sub-custom")?.value || "";
      langs = [...active, ...custom].join(",") || "zh-Hans,zh-Hant,zh,en";
    }
    state.companions = {
      subtitleMode: mode,
      subtitleLanguages: langs,
      includeAutoSubs: includeAuto,
      saveCover: Boolean($("insp-cover")?.checked),
      saveDanmaku: Boolean($("insp-danmaku")?.checked),
    };
    const cnt = $("insp-sub-count");
    if (cnt) cnt.textContent = `已选 ${state.selectedSubCodes.length} 种语言`;
    $("insp-sub-clear")?.classList.toggle("hidden", state.selectedSubCodes.length === 0);
    updateProbeExtraButtons();
  };

  const wireTrackPills = (root) => {
    if (!root) return;
    root.querySelectorAll("[data-sub-code]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const code = btn.dataset.subCode;
        const isAuto = btn.dataset.subAuto === "1";
        const idx = state.selectedSubCodes.indexOf(code);
        if (idx >= 0) {
          state.selectedSubCodes.splice(idx, 1);
          btn.classList.remove("active");
        } else {
          state.selectedSubCodes.push(code);
          btn.classList.add("active");
          if (isAuto && $("insp-auto-subs")) $("insp-auto-subs").checked = true;
        }
        syncCompanionState();
      });
    });
  };

  const refreshAutoListOnly = () => {
    const box = $("insp-auto-list");
    if (!box) return;
    box.innerHTML = renderAutoSubListHtml(autoTracks, dups);
    wireTrackPills(box);
    $("insp-sub-toggle-all")?.addEventListener("click", () => {
      state.subShowAllAuto = !state.subShowAllAuto;
      refreshAutoListOnly();
    });
  };

  $("insp-sub-mode")?.addEventListener("change", () => {
    const mode = $("insp-sub-mode").value;
    if (mode !== "None" && tracks.length > 0 && state.selectedSubCodes.length === 0) {
      const prefLangs = state.prefs?.Companions?.SubtitleLangs || "zh-Hans,zh-Hant,zh,en";
      state.selectedSubCodes = matchPreferredTracks(tracks, prefLangs, Boolean($("insp-auto-subs")?.checked));
      syncCompanionState();
      renderInspector();
      return;
    }
    syncCompanionState();
  });
  $("insp-cover")?.addEventListener("change", syncCompanionState);
  $("insp-danmaku")?.addEventListener("change", syncCompanionState);

  $("insp-auto-subs")?.addEventListener("change", () => {
    const checked = Boolean($("insp-auto-subs").checked);
    $("insp-auto-wrap")?.classList.toggle("hidden", !checked);
    if (!checked && tracks.length > 0) {
      state.selectedSubCodes = state.selectedSubCodes.filter((c) => !tracks.find((t) => t.Code === c)?.Auto);
      if (state.selectedSubCodes.length === 0) {
        const manual = tracks.filter((t) => !t.Auto);
        if (manual.length > 0) state.selectedSubCodes = [manual[0].Code];
      }
      syncCompanionState();
      renderInspector();
      return;
    }
    syncCompanionState();
  });

  if (tracks.length > 0) {
    wireTrackPills($("insp-manual-pills"));
    wireTrackPills($("insp-auto-list"));
    $("insp-sub-toggle-all")?.addEventListener("click", () => {
      state.subShowAllAuto = !state.subShowAllAuto;
      refreshAutoListOnly();
    });
    $("insp-sub-search")?.addEventListener("input", (e) => {
      state.subSearchQuery = e.target.value;
      refreshAutoListOnly();
    });
    $("insp-sub-clear")?.addEventListener("click", () => {
      state.selectedSubCodes = [];
      syncCompanionState();
      renderInspector();
    });
    $("insp-sub-preset")?.addEventListener("click", () => {
      const prefLangs = state.prefs?.Companions?.SubtitleLangs || "zh-Hans,zh-Hant,zh,en";
      state.selectedSubCodes = matchPreferredTracks(tracks, prefLangs, Boolean($("insp-auto-subs")?.checked));
      syncCompanionState();
      renderInspector();
    });
  } else {
    document.querySelectorAll("#insp-lang-pills .a-lang-pill").forEach((pill) => {
      pill.addEventListener("click", () => {
        pill.classList.toggle("active");
        syncCompanionState();
      });
    });
    $("insp-sub-custom")?.addEventListener("input", syncCompanionState);
  }
}

async function validateAndStoreInlineClip() {
  const sTxt = $("insp-clip-start")?.value.trim() || "";
  const eTxt = $("insp-clip-end")?.value.trim() || "";
  const errEl = $("insp-clip-err");
  const probe = state.currentProbe;
  const outdated = () => probe !== state.currentProbe || errEl !== $("insp-clip-err")
    || sTxt !== $("insp-clip-start")?.value.trim() || eTxt !== $("insp-clip-end")?.value.trim();
  if (!sTxt && !eTxt) {
    state.clipRange = null;
    state.clipInvalid = false;
    errEl?.classList.add("hidden");
    updateProbeExtraButtons();
    return;
  }
  try {
    const range = await invoke("validate_clip_range", {
      start: sTxt,
      end: eTxt,
      maxDuration: probe?.DurationSeconds || null,
    });
    if (outdated()) return;
    state.clipRange = range;
    state.clipInvalid = false;
    errEl?.classList.add("hidden");
    updateProbeExtraButtons();
  } catch (err) {
    if (outdated()) return;
    state.clipRange = null;
    state.clipInvalid = true;
    updateProbeExtraButtons();
    if (errEl) {
      errEl.textContent = String(err);
      errEl.classList.remove("hidden");
    }
  }
}

function transferSizeText(t) {
  if (!t) return "";
  const done = fmtSize(t.Bytes);
  if (!(t.Total > 0) || t.Total < t.Bytes) return done;
  return (done || "0 B") + " / " + (t.TotalEstimated ? "约 " : "") + fmtSize(t.Total);
}

function patchInspectorLive(transfer) {
  const pct = $("insp-live-pct");
  const spd = $("insp-live-speed");
  const bytes = $("insp-live-bytes");
  const eta = $("insp-live-eta");
  const peers = $("insp-live-peers");
  if (pct) pct.textContent = `${Math.max(0, Math.min(100, transfer.Percent || 0)).toFixed(1)}%`;
  if (spd) {
    const text = fmtSpeed(transfer.Speed || 0);
    const [v, u] = text.split(" ");
    spd.innerHTML = `${esc(v || "0")}<span class="a-kv-unit">${esc(u || "KB/s")}</span>`;
  }
  if (bytes) bytes.textContent = transferSizeText(transfer) || "—";
  if (eta) eta.textContent = transfer.Eta > 0 ? fmtEta(transfer.Eta) : "—";
  if (peers && transfer.Peers != null) peers.textContent = `${transfer.Peers} 个节点`;
}

/* ==================== Queue & Completed ==================== */
function updateBadgesAndStatus() {
  const qCount = state.jobs.filter((j) => j.Phase !== "Completed").length;
  const dCount = state.jobs.filter((j) => j.Phase === "Completed").length;
  const bq = $("badge-queue"), bd = $("badge-done");
  bq.textContent = String(qCount); bq.classList.toggle("hidden", qCount === 0);
  bd.textContent = String(dCount); bd.classList.toggle("hidden", dCount === 0);
  $("status-counts").textContent = `队列 ${qCount} · 已完成 ${dCount}`;
}

function buildQueueMetaText(j, p) {
  const parts = [];
  const step = p?.Step ? p.Step.replace("正在下载视频轨", "高速下载中") : phaseText(j.Phase);
  parts.push(step);
  const sizes = transferSizeText(p);
  if (sizes) parts.push("已传输 " + sizes);
  if (p?.Speed > 1 && j.Phase === "Downloading") parts.push(fmtSpeed(p.Speed));
  if (p?.Eta > 0 && j.Phase === "Downloading") parts.push(`剩余 ${fmtEta(p.Eta)}`);
  if (p?.Peers != null && j.Phase === "Downloading") parts.push(`${p.Peers} 节点`);
  return parts.join("  ·  ");
}

function patchQueueRowProgress(id, phase, transfer) {
  const card = document.querySelector(`.a-row-card[data-job-id="${CSS.escape(id)}"]`);
  if (!card) return renderQueue();
  const job = state.jobs.find((j) => j.Id === id);
  if (!job) return;
  const pct = Math.max(0, Math.min(100, transfer.Percent || 0));
  const fill = card.querySelector(".a-prog-fill");
  const pctEl = card.querySelector(".a-prog-pct");
  const metaEl = card.querySelector(".a-live-meta");
  if (fill) fill.style.width = `${pct}%`;
  if (pctEl) pctEl.textContent = `${pct.toFixed(1)}%`;
  if (metaEl) metaEl.textContent = buildQueueMetaText(job, transfer);
}

function handleRedownloadJob(job, fallbackUrl = "") {
  const url = job?.Source?.Url || fallbackUrl || "";
  if (!url) return showToast("缺少源链接，无法重新解析。");
  switchPage("new");
  if (/^magnet:\?/i.test(url)) {
    $("url-input").value = url;
    updateDetectedChips();
    inspectMagnet(url);
  } else {
    $("url-input").value = url;
    updateDetectedChips();
    inspectSingleUrl(url, job?.Source?.Item ?? null);
  }
}

async function handleEditMagnetJob(jobId) {
  try {
    const res = await invoke("get_job_magnet_catalog", { jobId });
    openMagnetModal(res.catalog, {
      jobId,
      selectedIndices: res.selectedIndices || [],
      percent: res.percent,
      directory: res.directory || "",
    });
  } catch (err) {
    showToast(String(err));
  }
}

function renderQueue() {
  const allActive = state.jobs.filter((j) => j.Phase !== "Completed");
  const failedCount = allActive.filter((j) => j.Phase === "Failed").length;
  const retryBtn = $("btn-retry-failed");
  if (retryBtn) {
    retryBtn.classList.toggle("hidden", failedCount === 0);
    retryBtn.textContent = `重试失败 (${failedCount})`;
  }
  const q = ($("queue-search")?.value || "").trim().toLowerCase();
  const active = q
    ? allActive.filter((j) =>
        (j.Title || "").toLowerCase().includes(q)
        || (j.Author || "").toLowerCase().includes(q)
        || (j.Site || "").toLowerCase().includes(q)
        || (j.Source?.Url || "").toLowerCase().includes(q))
    : allActive;

  const box = $("queue-list");
  if (allActive.length === 0) {
    box.innerHTML = `
      <div class="a-empty">
        <div class="a-empty-ic">${icon("ic-download", "ic")}</div>
        <h3>当前没有进行中的任务</h3>
        <p>去「新建下载」粘贴视频、音频、图文、直链或磁力链接吧。</p>
        <button class="a-btn primary sm" id="btn-empty-go-new">新建下载</button>
      </div>`;
    $("btn-empty-go-new")?.addEventListener("click", () => switchPage("new"));
    return;
  }
  if (active.length === 0) {
    box.innerHTML = `
      <div class="a-empty">
        <h3>未找到匹配的队列任务</h3>
        <p>试试更换关键词或清空筛选框。</p>
        <button class="a-btn sm" id="btn-reset-queue-search">清空筛选</button>
      </div>`;
    $("btn-reset-queue-search")?.addEventListener("click", () => {
      $("queue-search").value = "";
      renderQueue();
    });
    return;
  }

  box.innerHTML = active.map((j) => {
    const p = state.progress.get(j.Id)?.transfer;
    const pct = Math.max(0, Math.min(100, j.Percent || 0));
    const kind = effectiveKind(j.Quality);
    const canPause = ["Queued", "Downloading", "Processing"].includes(j.Phase);
    const canResume = ["Paused", "Failed"].includes(j.Phase);
    const fillCls = j.Phase === "Failed" ? "err" : (j.Phase === "Paused" || j.Phase === "Pausing") ? "paused" : "";
    const pillCls = j.Phase === "Failed" ? "danger" : (j.Phase === "Paused" || j.Phase === "Pausing") ? "amber" : "accent";
    const canSniff = (j.Phase === "Failed" || (j.Phase === "Paused" && j.Source?.FromPage))
      && /^https?:\/\//i.test(j.Source?.Url || "");
    const sniffLabel = j.Source?.FromPage ? "重连网页会话" : "用网页识别打开";
    const sel = state.selectedJobId === j.Id ? "selected" : "";
    const thumbHtml = j.Thumbnail && !j.Thumbnail.endsWith("/logo.png")
      ? `<img src="${esc(j.Thumbnail)}" referrerpolicy="no-referrer" loading="lazy" alt="" />`
      : icon(kindIconId(kind), "ic");

    return `
      <div class="a-row-card ${sel}" data-job-id="${esc(j.Id)}">
        <div class="a-row-top">
          <div class="a-row-thumb">${thumbHtml}</div>
          <div class="a-row-main">
            <div class="a-row-title" title="${esc(j.Title)}">${esc(j.Title)}</div>
            <div class="a-row-meta">
              ${j.Mcp ? '<span class="a-pill accent">MCP</span>' : ""}
              <span class="a-pill ${pillCls}">${esc(qualityBadgeText(j.Quality))}</span>
              <span class="a-live-meta">${esc(buildQueueMetaText(j, p))}</span>
            </div>
          </div>
          <div class="a-row-right">
            ${canPause ? `<button class="a-btn sm" data-act="pause" data-id="${esc(j.Id)}">暂停</button>` : ""}
            ${canResume && !(j.Phase === "Paused" && j.Source?.FromPage) ? `<button class="a-btn primary sm" data-act="resume" data-id="${esc(j.Id)}">${j.Phase === "Failed" ? "重试" : "继续"}</button>` : ""}
            ${j.Phase === "Paused" && j.Source?.FromPage && canSniff ? `<button class="a-btn primary sm" data-act="sniff-url" data-url="${esc(j.Source.Url)}" data-id="${esc(j.Id)}">重连续传</button>` : ""}
            <button class="a-btn danger sm" data-act="remove" data-id="${esc(j.Id)}">删除</button>
          </div>
        </div>
        <div class="a-prog-wrap">
          <div class="a-prog-track"><div class="a-prog-fill ${fillCls}" style="width:${pct}%"></div></div>
          <span class="a-prog-pct">${pct.toFixed(1)}%</span>
        </div>
        ${j.Error ? `
          <div class="a-row-err">
            <span>${esc(j.Error)}</span>
            ${canSniff ? `<button class="a-btn xs" data-act="sniff-url" data-url="${esc(j.Source.Url)}" data-id="${esc(j.Id)}">${sniffLabel}</button>` : ""}
          </div>
        ` : ""}
      </div>
    `;
  }).join("");
  bindRowEvents(box);
}

async function renderDone() {
  const query = $("done-search")?.value || "";
  const vm = await invoke("view_completed", { kindFilter: state.doneFilter, query }).catch(() => null);
  const filterBar = $("done-filters");
  const box = $("done-list");
  if (!vm) return;

  if (vm.counts.all > 0) {
    const defs = [
      ["all", "全部", vm.counts.all],
      ["Video", "视频", vm.counts.video],
      ["Audio", "纯音频", vm.counts.audio],
      ["Gallery", "图文", vm.counts.gallery],
      ["Magnet", "BT / 磁力", vm.counts.magnet],
      ...(vm.counts.file > 0 ? [["File", "直链", vm.counts.file]] : []),
    ];
    filterBar.classList.remove("hidden");
    filterBar.innerHTML = defs.map(([k, lbl, cnt]) => `
      <button class="a-filter-pill ${state.doneFilter === k ? "active" : ""} ${cnt === 0 ? "is-empty" : ""}" data-df="${k}">
        ${lbl} (${cnt})
      </button>
    `).join("");
    filterBar.querySelectorAll("[data-df]").forEach((b) => {
      b.addEventListener("click", () => { state.doneFilter = b.dataset.df; renderDone(); });
    });
  } else {
    filterBar.classList.add("hidden");
  }

  if (vm.counts.all === 0) {
    box.innerHTML = `
      <div class="a-empty">
        <div class="a-empty-ic">${icon("ic-check", "ic")}</div>
        <h3>暂无已完成记录</h3>
        <p>下载保存完成后会自动出现在这里，方便随时打开或定位。</p>
      </div>`;
    return;
  }
  if (vm.items.length === 0) {
    box.innerHTML = `
      <div class="a-empty">
        <h3>未找到匹配的记录</h3>
        <p>可以更换搜索词或切回全部分类。</p>
        <button class="a-btn sm" id="btn-reset-done">重置筛选</button>
      </div>`;
    $("btn-reset-done")?.addEventListener("click", () => {
      state.doneFilter = "all";
      $("done-search").value = "";
      renderDone();
    });
    return;
  }

  box.innerHTML = vm.items.map((it) => {
    const info = [it.mcp ? "MCP" : "", it.qualityBadge, it.duration, it.fileSizeLabel, it.completedLabel].filter(Boolean).join("  ·  ");
    const sel = state.selectedJobId === it.id ? "selected" : "";
    const thumbHtml = it.thumbnail && !it.thumbnail.endsWith("/logo.png")
      ? `<img src="${esc(it.thumbnail)}" referrerpolicy="no-referrer" loading="lazy" alt="" />`
      : icon(kindIconId(it.kind), "ic");
    return `
      <div class="a-row-card ${sel}" data-job-id="${esc(it.id)}">
        <div class="a-row-top">
          <div class="a-row-thumb">${thumbHtml}</div>
          <div class="a-row-main">
            <div class="a-row-title" title="${esc(it.filePath)}">${esc(it.title)}</div>
            <div class="a-row-meta">
              <span class="a-pill green">已完成</span>
              <span>${esc(info)}</span>
              ${it.attachmentSummary ? `<span class="a-pill accent">${esc(it.attachmentSummary)}</span>` : ""}
            </div>
          </div>
          <div class="a-row-right">
            <button class="a-btn sm" data-act="open" data-path="${esc(it.filePath)}">打开</button>
            <button class="a-btn sm" data-act="reveal" data-path="${esc(it.filePath)}">定位</button>
            <button class="a-btn subtle sm" data-act="redownload" data-id="${esc(it.id)}">重下</button>
            <button class="a-btn subtle sm" data-act="remove" data-id="${esc(it.id)}">移除</button>
          </div>
        </div>
      </div>
    `;
  }).join("");
  bindRowEvents(box);
}

function bindRowEvents(root) {
  root.querySelectorAll(".a-row-card").forEach((row) => {
    row.addEventListener("click", (e) => {
      if (e.target.closest("button")) return;
      const id = row.dataset.jobId;
      state.selectedJobId = state.selectedJobId === id ? null : id;
      root.querySelectorAll(".a-row-card").forEach((r) => r.classList.toggle("selected", r.dataset.jobId === state.selectedJobId));
      if (state.selectedJobId) setInspectorOpen(true);
      renderInspector();
    });
  });

  root.querySelectorAll("[data-act]").forEach((btn) => {
    btn.addEventListener("click", async (e) => {
      e.stopPropagation();
      const act = btn.dataset.act;
      try {
        if (act === "pause") await invoke("pause_job", { id: btn.dataset.id });
        else if (act === "resume") await invoke("resume_job", { id: btn.dataset.id });
        else if (act === "remove") {
          if (state.selectedJobId === btn.dataset.id) state.selectedJobId = null;
          await invoke("remove_job", { id: btn.dataset.id, deleteTemp: true, deleteFiles: false });
        } else if (act === "redownload") {
          const job = state.jobs.find((j) => j.Id === btn.dataset.id);
          if (job) handleRedownloadJob(job);
        } else if (act === "open") await invoke("open_path", { path: btn.dataset.path });
        else if (act === "reveal") await invoke("reveal_in_folder", { path: btn.dataset.path });
        else if (act === "sniff-url") {
          const job = btn.dataset.id ? state.jobs.find((j) => j.Id === btn.dataset.id) : null;
          openSnifferWithUrl(btn.dataset.url, job || null);
        }
      } catch (err) {
        showToast(String(err));
      }
    });
  });
}

function handleClearDoneSafe() {
  const btn = $("btn-clear-done");
  if (!state.clearDoneArmed) {
    state.clearDoneArmed = true;
    btn.className = "a-btn danger-solid sm";
    btn.textContent = "确认清空？";
    clearTimeout(state.clearDoneTimer);
    state.clearDoneTimer = setTimeout(() => {
      state.clearDoneArmed = false;
      btn.className = "a-btn sm";
      btn.textContent = "清空记录";
    }, 3000);
    return;
  }
  clearTimeout(state.clearDoneTimer);
  state.clearDoneArmed = false;
  btn.className = "a-btn sm";
  btn.textContent = "清空记录";
  state.selectedJobId = null;
  invoke("clear_completed");
  showToast("已清空已完成记录（本地文件不受影响）");
}

/* ==================== Privacy Web Sniffer ==================== */
async function handleSnifferGo() {
  const url = $("sniffer-url-input").value.trim();
  if (!url) return showToast("请输入网页地址或分享文案。");
  const btn = $("btn-sniffer-go");
  btn.disabled = true;
  btn.textContent = "正在打开…";
  try {
    state.sniffer = await invoke("sniffer_open", { url });
    renderSniffer();
  } catch (err) {
    showToast(String(err));
  } finally {
    btn.disabled = false;
    btn.textContent = state.sniffer.open ? "跳转网页" : "打开隐私窗口";
  }
}

function friendlySnifferLabel(c) {
  if (c.encrypted) return "高清流媒体（支持解密下载）";
  if (c.kind === "hls") return "高清分段视频流";
  if (c.kind === "dash") return "自适应高清视频";
  return c.label || "网页视频文件";
}

function renderSniffer() {
  const s = state.sniffer;
  $("sniffer-page-title").textContent = s.open ? (s.pageTitle || "隐私窗口已打开，播放视频后自动捕获") : "打开网页后点击播放视频，捕获到的高清视频源与加密流将自动列出在下方";
  $("sniffer-page-url").textContent = s.pageUrl || "独立无痕窗口边播边抓，会话凭证仅驻留内存并在关闭后立即销毁";
  $("btn-sniffer-back").disabled = !s.open;
  $("btn-sniffer-reload").disabled = !s.open;
  $("btn-sniffer-focus").disabled = !s.open;
  $("btn-sniffer-mute").textContent = s.muted ? "已静音" : "有声音";
  $("btn-sniffer-mute").disabled = !s.open;
  $("btn-sniffer-close").disabled = !s.open;
  const goBtn = $("btn-sniffer-go");
  if (!goBtn.disabled) goBtn.textContent = s.open ? "跳转网页" : "打开隐私窗口";
  const urlInput = $("sniffer-url-input");
  if (s.open && s.pageUrl && document.activeElement !== urlInput) {
    urlInput.value = s.pageUrl;
  }

  const rebindJob = state.snifferRebindJobId
    ? state.jobs.find((j) => j.Id === state.snifferRebindJobId && ["Paused", "Failed"].includes(j.Phase))
    : null;
  if (state.snifferRebindJobId && !rebindJob) {
    state.snifferRebindJobId = null;
    state.snifferRebindJobTitle = "";
  }
  const rebindBanner = $("sniffer-rebind-banner");
  if (rebindBanner) {
    if (rebindJob) {
      rebindBanner.classList.remove("hidden");
      $("sniffer-rebind-text").textContent = `正在为任务「${rebindJob.Title}」重连网页会话（保留已下进度）· 请在隐私窗播放视频后点「重连并继续下载」`;
    } else {
      rebindBanner.classList.add("hidden");
    }
  }

  const list = $("sniffer-list");
  if (!s.open || !s.candidates || s.candidates.length === 0) {
    list.innerHTML = `
      <div class="a-empty">
        <div class="a-empty-ic">${icon("ic-shield", "ic")}</div>
        <h3>${s.open ? "正在等待页面播放视频…" : "尚未打开隐私识别窗口"}</h3>
        <p>${s.open ? "请在弹出的独立隐私窗口中点击播放按钮，可下载源将自动显示在此列表。" : "在上方输入网址并点击「打开隐私窗口」，全程独立无痕运行。"}</p>
      </div>`;
    return;
  }

  list.innerHTML = s.candidates.map((c, idx) => `
    <div class="a-snif-item">
      <div style="min-width:0;flex:1">
        <div style="display:flex;align-items:center;gap:6px;font-weight:500">
          <span>${esc(friendlySnifferLabel(c))}</span>
          ${c.encrypted ? `<span class="a-pill green">自动解密</span>` : ""}
        </div>
        <div class="small muted" style="margin-top:2px">${esc([c.detail, c.host].filter(Boolean).join("  ·  "))}</div>
      </div>
      <div class="a-snif-actions">
        ${rebindJob ? `<button class="a-btn primary sm" data-snif-rebind="${idx}">重连并继续下载</button>` : ""}
        <button class="a-btn ${rebindJob ? "subtle" : "primary"} sm" data-snif-idx="${idx}">${rebindJob ? "作为新任务" : "解析此视频"}</button>
      </div>
    </div>
  `).join("");
  list.querySelectorAll("[data-snif-rebind]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const c = s.candidates[Number(btn.dataset.snifRebind)];
      if (!rebindJob || !c) return;
      btn.disabled = true;
      btn.textContent = "重连中…";
      try {
        await invoke("sniffer_rebind_job", { jobId: rebindJob.Id, candidateUrl: c.url });
        state.snifferRebindJobId = null;
        state.snifferRebindJobTitle = "";
        showToast("已重新绑定网页会话，继续断点续传！");
        switchPage("queue");
      } catch (err) {
        btn.disabled = false;
        btn.textContent = "重连并继续下载";
        showToast(String(err));
      }
    });
  });
  list.querySelectorAll("[data-snif-idx]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const c = s.candidates[Number(btn.dataset.snifIdx)];
      state.snifferRebindJobId = null;
      state.snifferRebindJobTitle = "";
      switchPage("new");
      await runInspection("sniffer_inspect_candidate", { candidateUrl: c.url },
        { Url: s.pageUrl, Item: null, FromPage: true }, "正在读取网页视频清晰度…");
    });
  });
}

/* ==================== Modals (Sites / Playlist / Magnet / Gallery) ==================== */
async function handleOpenSites() {
  openModal("modal-sites");
  if (!state.sitesCache) {
    try { state.sitesCache = await invoke("get_supported_sites"); }
    catch { state.sitesCache = []; }
  }
  renderSites();
}

function renderSites() {
  const q = $("sites-search").value.trim().toLowerCase();
  const list = (state.sitesCache || []).filter((s) => !q || s.toLowerCase().includes(q));
  $("sites-grid").innerHTML = list.slice(0, 300).map((s) => `<div title="${esc(s)}">${esc(s)}</div>`).join("")
    || `<div class="muted">未找到匹配的站点</div>`;
}

function renderPlaylistItemHtml(e, checked) {
  return `
    <label class="a-check-item">
      <input type="checkbox" value="${e.Index}" ${checked ? "checked" : ""} />
      <span class="a-check-item-title">${e.Index}. ${esc(e.Title)}</span>
      <span class="muted small tabular">${esc(e.Duration)}</span>
    </label>
  `;
}

function updatePlaylistMetaUI() {
  const probe = state.playlistProbe;
  if (!probe) return;
  const count = probe.Entries.length;
  const selected = document.querySelectorAll("#pl-list input:checked").length;
  $("pl-count").textContent = `已选 ${selected} / 已加载 ${count} 集${probe.HasMore ? "（还有更多分集）" : ""}`;
  const wrap = $("pl-more-wrap");
  const btn = $("pl-load-more");
  if (wrap && btn) {
    wrap.classList.toggle("hidden", !probe.HasMore);
    btn.disabled = state.playlistLoadingMore;
    btn.textContent = state.playlistLoadingMore
      ? "正在加载更多分集…"
      : `加载更多分集（第 ${count + 1} 集起）`;
  }
}

async function pickModalTempDir(labelId) {
  const dir = await dialog.open({
    directory: true,
    defaultPath: state.modalTempDir || state.prefs?.Directory || undefined,
  });
  if (dir) {
    state.modalTempDir = dir;
    const lbl = $(labelId);
    if (lbl) lbl.textContent = shortFolderName(dir);
  }
}

function openPlaylistModal(probe, url) {
  state.playlistProbe = { ...probe, Entries: [...(probe.Entries || [])] };
  state.playlistSourceUrl = url;
  state.playlistPage = 0;
  state.playlistLoadingMore = false;
  state.modalTempDir = "";
  $("pl-quality").value = "default";
  $("pl-dir-label").textContent = shortFolderName(state.prefs?.Directory);
  $("pl-title").textContent = `合集选集：${probe.Title}`;
  $("pl-list").innerHTML = state.playlistProbe.Entries.map((e) => renderPlaylistItemHtml(e, true)).join("");
  updatePlaylistMetaUI();
  openModal("modal-playlist");
}

async function handleLoadMorePlaylist() {
  if (!state.playlistProbe || !state.playlistProbe.HasMore || state.playlistLoadingMore) return;
  const probe = state.playlistProbe;
  const nextPage = state.playlistPage + 1;
  state.playlistLoadingMore = true;
  updatePlaylistMetaUI();
  try {
    const more = await invoke("inspect_url", {
      url: state.playlistSourceUrl,
      item: null,
      page: nextPage,
    });
    if (state.playlistProbe !== probe) return;
    const existing = new Set(probe.Entries.map((e) => e.Index));
    const added = (more.Entries || []).filter((e) => !existing.has(e.Index));
    if (added.length > 0) {
      const checkNew = !document.querySelector("#pl-list input:not(:checked)");
      probe.Entries.push(...added);
      $("pl-list").insertAdjacentHTML("beforeend", added.map((e) => renderPlaylistItemHtml(e, checkNew)).join(""));
    }
    state.playlistPage = nextPage;
    state.playlistProbe.HasMore = Boolean(more.HasMore) && added.length > 0;
  } catch (err) {
    showToast(`加载更多分集失败：${err}`);
  } finally {
    if (state.playlistProbe === probe) {
      state.playlistLoadingMore = false;
      updatePlaylistMetaUI();
    }
  }
}

async function confirmPlaylist() {
  const checked = [...document.querySelectorAll("#pl-list input:checked")].map((i) => Number(i.value));
  if (checked.length === 0) return showToast("请至少选择一集。");
  const qualPref = $("pl-quality")?.value || "default";
  const targetDir = state.modalTempDir || null;
  const entries = checked
    .map((idx) => state.playlistProbe.Entries.find((e) => e.Index === idx))
    .filter(Boolean);
  closeModals();
  state.batchAbort = false;
  let ok = 0, fail = 0, done = 0;
  const total = entries.length;
  const cancelPl = () => {
    state.batchAbort = true;
    invoke("cancel_inspect").catch(() => {});
  };
  // Inspect 2 episodes concurrently per wave, then enqueue in strict ascending episode order (FIFO!)
  for (let i = 0; i < total && !state.batchAbort; i += 2) {
    const wave = entries.slice(i, i + 2);
    setParseLoading(`正在加入合集 (${Math.min(i + 1, total)} / ${total})：${wave[0].Title}…`, cancelPl, "停止加入");
    const probed = await Promise.all(
      wave.map((entry) =>
        invoke("inspect_url", { url: entry.Source.Url, item: entry.Source.Item, page: 0, concurrent: true })
          .then((p) => ({ entry, p }))
          .catch(() => ({ entry, p: null }))
      )
    );
    if (state.batchAbort) break;
    for (const { entry, p } of probed) {
      if (state.batchAbort) break;
      if (!p) { fail++; done++; continue; }
      try {
        const q = await pickQualityForOverride(p.Formats || [], qualPref);
        if (!q) { fail++; done++; continue; }
        await invoke("enqueue_job", {
          req: {
            source: entry.Source,
            title: p.Title || entry.Title,
            author: p.Author || state.playlistProbe.Author || "",
            quality: q,
            directory: targetDir,
            thumbnail: p.Thumbnail || "",
            duration: p.Duration || entry.Duration || "",
            companions: effectiveKind(q) === "Video" ? buildDefaultCompanionsForProbe(p) : null,
          },
        });
        ok++;
      } catch {
        if (!state.batchAbort) fail++;
      }
      done++;
    }
  }
  clearParseStatus();
  showToast(`合集加入完成：成功 ${ok} 集${fail > 0 ? `，跳过 ${fail} 集` : ""}${state.batchAbort ? "（已手动停止）" : ""}`);
  if (ok > 0) switchPage("queue");
}

function isSubtitlePath(path) {
  return /\.(srt|ass|ssa|vtt|sub|idx|sup)$/i.test(String(path || ""));
}

function filterMagnetList() {
  const q = ($("mag-search")?.value || "").trim().toLowerCase();
  document.querySelectorAll("#mag-list .a-check-item").forEach((row) => {
    const p = (row.dataset.path || "").toLowerCase();
    row.classList.toggle("hidden", Boolean(q) && !p.includes(q));
  });
}

function openMagnetModal(cat, editOpts = null) {
  state.magnetCatalog = cat;
  state.editingMagnetJobId = editOpts?.jobId || null;
  state.modalTempDir = editOpts?.directory || "";
  const selectedSet = editOpts?.selectedIndices ? new Set(editOpts.selectedIndices) : null;
  $("mag-search").value = "";
  $("mag-title").textContent = editOpts ? `修改磁力选集：${cat.name}` : cat.name;
  $("mag-meta").textContent = `${cat.version} · 共 ${cat.files.length} 个文件 · ${cat.totalSize}`;
  $("mag-dir-label").textContent = shortFolderName(state.modalTempDir || state.prefs?.Directory);
  $("mag-pick-dir").disabled = editOpts?.percent > 0;
  $("mag-pick-dir").title = editOpts?.percent > 0 ? "已有下载进度，无法更改保存目录" : "";
  $("mag-confirm").textContent = editOpts ? "保存选集并继续下载" : "开始下载所选文件";
  $("mag-list").innerHTML = cat.files.map((f) => {
    const sub = isSubtitlePath(f.path);
    const checked = selectedSet ? selectedSet.has(f.index) : true;
    return `
      <label class="a-check-item" data-path="${esc(f.path)}">
        <input type="checkbox" value="${f.index}" data-bytes="${f.bytes}" data-video="${f.isVideo ? 1 : 0}" data-sub="${sub ? 1 : 0}" ${checked ? "checked" : ""} />
        <span class="a-check-item-title">${icon(f.isVideo ? "ic-film" : "ic-file", "ic xs")}<span>${esc(f.path)}</span></span>
        <span class="muted small tabular">${esc(f.size)}</span>
      </label>
    `;
  }).join("");
  $("mag-list").querySelectorAll("input").forEach((i) => i.addEventListener("change", updateMagnetSummary));
  updateMagnetSummary();
  openModal("modal-magnet");
}

function updateMagnetSummary() {
  const checked = [...document.querySelectorAll("#mag-list input:checked")];
  const bytes = checked.reduce((a, i) => a + Number(i.dataset.bytes || 0), 0);
  $("mag-summary").textContent = `已选 ${checked.length} 个文件（${fmtSize(bytes)}）`;
}

async function confirmMagnet() {
  const indices = [...document.querySelectorAll("#mag-list input:checked")].map((i) => Number(i.value));
  if (indices.length === 0) return showToast("请至少选择一个文件。");
  const cat = state.magnetCatalog;
  try {
    if (state.editingMagnetJobId) {
      await invoke("update_magnet_job_files", {
        jobId: state.editingMagnetJobId,
        indices,
        directory: state.modalTempDir || null,
      });
      state.editingMagnetJobId = null;
      closeModals();
      showToast("已更新磁力文件勾选并继续下载！");
      switchPage("queue");
      return;
    }
    await invoke("enqueue_job", {
      req: {
        source: { Url: cat.url, Item: null, FromPage: false },
        title: cat.name,
        quality: { Selector: "magnet", Kind: "Magnet" },
        directory: state.modalTempDir || null,
        magnet: { Indices: indices },
      },
    });
    closeModals();
    showToast("磁力任务已加入队列！");
    switchPage("queue");
  } catch (err) {
    showToast(String(err));
  }
}

function openGalleryModal(probe, url) {
  state.galleryProbe = probe;
  state.gallerySourceUrl = url;
  state.modalTempDir = "";
  $("gal-title").textContent = probe.Title;
  $("gal-meta").textContent = `${probe.Author || ""} · 共 ${probe.GalleryItems.length} 张 · ${state.prefs?.ConvertWebpToJpg ? "WebP 自动转 JPG" : "保留原图画质"}`;
  $("gal-dir-label").textContent = shortFolderName(state.prefs?.Directory);
  const hasLive = probe.GalleryItems.some((it) => Boolean(it.LiveVideoUrl));
  $("gal-live-wrap").classList.toggle("hidden", !hasLive);
  $("gal-live").checked = hasLive;
  const hasBgm = Boolean(probe.GalleryMusicUrl);
  $("gal-bgm-wrap").classList.toggle("hidden", !hasBgm);
  $("gal-bgm").checked = hasBgm;

  $("gal-grid").innerHTML = probe.GalleryItems.map((it) => `
    <div class="a-gal-card selected" data-gidx="${it.Index}">
      <img src="${esc(it.Url)}" referrerpolicy="no-referrer" loading="lazy" alt="图 ${it.Index}" />
      <div class="a-gal-foot">
        <span>#${it.Index}</span>
        <span>${it.LiveVideoUrl ? "实况" : (it.Width ? `${it.Width}×${it.Height}` : "原图")}</span>
      </div>
    </div>
  `).join("");
  $("gal-grid").querySelectorAll(".a-gal-card").forEach((c) => {
    c.addEventListener("click", () => { c.classList.toggle("selected"); updateGallerySummary(); });
  });
  updateGallerySummary();
  openModal("modal-gallery");
}

function updateGallerySummary() {
  const n = document.querySelectorAll("#gal-grid .a-gal-card.selected").length;
  $("gal-summary").textContent = `已选 ${n} 张`;
}

async function confirmGallery() {
  const indices = [...document.querySelectorAll("#gal-grid .a-gal-card.selected")].map((c) => Number(c.dataset.gidx));
  if (indices.length === 0) return showToast("请至少选择一张图片。");
  const probe = state.galleryProbe;
  try {
    await invoke("enqueue_job", {
      req: {
        source: { Url: state.gallerySourceUrl, Item: null, FromPage: false },
        title: probe.Title,
        author: probe.Author || "",
        quality: { Selector: "gallery", Kind: "Gallery" },
        directory: state.modalTempDir || null,
        thumbnail: probe.Thumbnail || "",
        gallery: {
          Indices: indices,
          IncludeLivePhotos: Boolean($("gal-live")?.checked),
          IncludeMusic: $("gal-bgm").checked,
          ConvertWebpToJpg: Boolean(state.prefs?.ConvertWebpToJpg),
        },
      },
    });
    closeModals();
    showToast(`已将 ${indices.length} 张图文加入下载队列！`);
    switchPage("queue");
  } catch (err) {
    showToast(String(err));
  }
}

/* ==================== Settings, Engine Update & Helpers ==================== */
function syncTemplatePresetDropdown(tpl) {
  const el = $("set-tpl-preset");
  const match = [...el.options].some((o) => o.value !== "__custom__" && o.value === tpl);
  el.value = match ? tpl : "__custom__";
}

function syncSettingsUI() {
  if (!state.prefs) return;
  $("set-dir").value = state.prefs.Directory || "";
  $("set-dir").title = state.prefs.Directory || "";
  $("home-save-path").textContent = state.prefs.Directory || "默认目录";
  $("home-save-path").title = state.prefs.Directory || "";
  $("set-sys-accent").checked = state.prefs.UseSystemAccent !== false;
  $("set-concurrency").value = String(state.prefs.Concurrency || 2);
  $("set-preferred").value = String(state.prefs.PreferredPixels ?? 0);
  $("set-threads").value = String(state.prefs.DirectThreads || 4);
  $("set-speed-limit").value = String(state.prefs.SpeedLimitKbps || 0);
  $("set-proxy").value = state.prefs.ProxyUrl || "";
  const tpl = state.prefs.FilenameTemplate || "";
  $("set-template").value = tpl;
  syncTemplatePresetDropdown(tpl);
  $("set-close-tray").checked = state.prefs.CloseToTray !== false;
  $("set-notify-done").checked = state.prefs.NotifyOnComplete !== false;
  $("set-post-action").value = state.prefs.PostAction || "none";
  $("set-clipboard-watch").checked = Boolean(state.prefs.ClipboardWatch);
  $("set-webp-jpg").checked = Boolean(state.prefs.ConvertWebpToJpg);
  refreshTemplatePreview();
}

/* ==================== Multi-Cookies Manager ==================== */
async function refreshCookieProfiles() {
  try {
    state.cookieVm = await invoke("view_cookie_profiles");
    renderCookieProfiles();
  } catch { /* ignore */ }
}

async function handleAddCookieFiles() {
  try {
    const picked = await dialog.open({
      multiple: true,
      title: "选择 Netscape 格式 cookies.txt（可多选）",
      filters: [{ name: "Netscape Cookies", extensions: ["txt", "cookies"] }],
    });
    if (!picked) return;
    const files = Array.isArray(picked) ? picked : [picked];
    let added = 0;
    let lastErr = "";
    for (const f of files) {
      try {
        state.cookieVm = await invoke("add_cookie_profile", { path: f, name: null });
        added++;
      } catch (err) {
        lastErr = String(err);
      }
    }
    renderCookieProfiles();
    if (added > 0 && lastErr) {
      showToast(`已导入 ${added} 个凭证，部分失败：${lastErr}`);
    } else if (added > 0) {
      showToast(added === 1 ? "已添加并启用登录凭证" : `已添加并启用 ${added} 个登录凭证`);
    } else if (lastErr) {
      showToast(lastErr);
    }
  } catch (err) {
    showToast(String(err));
  }
}

function renderCookieProfiles() {
  const vm = state.cookieVm || { profiles: [], enabledCount: 0, conflicts: [] };
  const pill = $("cookie-count-pill");
  if (pill) {
    if (vm.profiles.length === 0) {
      pill.className = "a-pill";
      pill.textContent = "未配置";
    } else if (vm.enabledCount > 0) {
      pill.className = "a-pill green";
      pill.textContent = `已启用 ${vm.enabledCount} / ${vm.profiles.length}`;
    } else {
      pill.className = "a-pill";
      pill.textContent = `已停用（共 ${vm.profiles.length} 份）`;
    }
  }

  const warn = $("cookie-conflict-banner");
  if (warn) {
    if (vm.conflicts && vm.conflicts.length > 0) {
      warn.classList.remove("hidden");
      warn.textContent = `检测到多个已启用凭证包含相同站点（${vm.conflicts.join("、")}），将优先使用靠前的条目；如需切换账号可关闭其余项。`;
    } else {
      warn.classList.add("hidden");
      warn.textContent = "";
    }
  }

  const list = $("cookie-profiles-list");
  if (!list) return;
  if (!vm.profiles || vm.profiles.length === 0) {
    list.innerHTML = `<div class="a-ck-empty">尚未添加登录凭证。点击右上角「添加 Cookies」导入各站点导出的 cookies.txt（支持分别添加并独立开关）。</div>`;
    return;
  }

  list.innerHTML = vm.profiles.map((p) => {
    const editing = state.editingCookieId === p.id;
    const itemCls = !p.valid ? "is-invalid" : p.enabled ? "is-enabled" : "is-disabled";
    let statusBadge = "";
    if (!p.exists) {
      statusBadge = `<span class="a-pill danger">文件不存在</span>`;
    } else if (!p.valid) {
      statusBadge = `<span class="a-pill danger">${esc(p.error || "格式无效")}</span>`;
    } else if (p.validCookieCount === 0 && p.cookieCount > 0) {
      statusBadge = `<span class="a-pill danger">全部过期 (${p.expiredCount})</span>`;
    } else {
      statusBadge = `<span class="a-pill green">${p.validCookieCount} 条有效</span>`
        + (p.expiredCount > 0 ? `<span class="a-pill amber">${p.expiredCount} 条过期</span>` : "");
    }

    const domainBadges = (p.domains || []).slice(0, 6).map((d) => `<span class="a-pill accent">${esc(d)}</span>`).join("")
      + ((p.domains || []).length > 6 ? `<span class="a-pill">+${p.domains.length - 6}</span>` : "");

    return `
      <div class="a-ck-item ${itemCls}" data-ck-id="${esc(p.id)}">
        <label class="a-switch" title="${p.enabled ? "点击停用此凭证" : "点击启用此凭证"}" aria-label="启用 ${esc(p.name)}">
          <input type="checkbox" data-ck-toggle="${esc(p.id)}" ${p.enabled ? "checked" : ""} />
          <span class="a-switch-track"><span class="a-switch-thumb"></span></span>
        </label>
        <div class="a-ck-main">
          ${editing ? `
            <div class="a-ck-edit-row">
              <input type="text" class="a-input" id="ck-rename-input" value="${esc(p.name)}" maxlength="60" placeholder="输入备注名称…" />
              <button class="a-btn primary xs" data-ck-save="${esc(p.id)}">保存</button>
              <button class="a-btn subtle xs" data-ck-cancel="1">取消</button>
            </div>
          ` : `
            <div class="a-ck-top">
              <span class="a-ck-name" title="${esc(p.name)}">${esc(p.name)}</span>
              ${statusBadge}
            </div>
          `}
          ${domainBadges ? `<div class="a-ck-domains">${domainBadges}</div>` : ""}
          <div class="a-ck-path" title="${esc(p.path)}">${esc(p.fileName)} · ${esc(p.path)}</div>
        </div>
        <div class="a-ck-actions">
          ${editing ? "" : `<button class="a-btn subtle xs" data-ck-edit="${esc(p.id)}">备注</button>`}
          <button class="a-btn danger xs" data-ck-del="${esc(p.id)}">移除</button>
        </div>
      </div>
    `;
  }).join("");

  list.querySelectorAll("[data-ck-toggle]").forEach((cb) => {
    cb.addEventListener("change", async () => {
      const id = cb.dataset.ckToggle;
      const enabled = cb.checked;
      try {
        state.cookieVm = await invoke("toggle_cookie_profile", { id, enabled });
        renderCookieProfiles();
        showToast(enabled ? "已启用该登录凭证" : "已停用该登录凭证");
      } catch (err) {
        cb.checked = !enabled;
        showToast(String(err));
      }
    });
  });

  list.querySelectorAll("[data-ck-edit]").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.editingCookieId = btn.dataset.ckEdit;
      renderCookieProfiles();
      const inp = $("ck-rename-input");
      if (inp) { inp.focus(); inp.select(); }
    });
  });

  list.querySelectorAll("[data-ck-cancel]").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.editingCookieId = null;
      renderCookieProfiles();
    });
  });

  const commitRename = async (id) => {
    const val = $("ck-rename-input")?.value ?? "";
    try {
      state.cookieVm = await invoke("rename_cookie_profile", { id, name: val });
      state.editingCookieId = null;
      renderCookieProfiles();
      showToast("备注已更新");
    } catch (err) {
      showToast(String(err));
    }
  };

  list.querySelectorAll("[data-ck-save]").forEach((btn) => {
    btn.addEventListener("click", () => commitRename(btn.dataset.ckSave));
  });

  const renameInput = $("ck-rename-input");
  if (renameInput && state.editingCookieId) {
    const targetId = state.editingCookieId;
    renameInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter") { e.preventDefault(); commitRename(targetId); }
      else if (e.key === "Escape") { e.preventDefault(); state.editingCookieId = null; renderCookieProfiles(); }
    });
  }

  list.querySelectorAll("[data-ck-del]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      try {
        if (state.editingCookieId === btn.dataset.ckDel) state.editingCookieId = null;
        state.cookieVm = await invoke("remove_cookie_profile", { id: btn.dataset.ckDel });
        renderCookieProfiles();
        showToast("已移除该凭证条目（原文件不受影响）");
      } catch (err) {
        showToast(String(err));
      }
    });
  });
}

async function savePrefs(silent = false) {
  try {
    state.prefs = await invoke("update_prefs", { prefs: state.prefs });
    syncSettingsUI();
    if (!silent) showToast("设置已保存");
  } catch (err) {
    showToast(String(err));
  }
}

async function refreshTemplatePreview() {
  try {
    const out = await invoke("preview_template", { template: $("set-template").value });
    $("tpl-preview").textContent = `预览：${out}`;
  } catch { /* ignore */ }
}

async function handleExternalItems(items) {
  for (const item of items) {
    if (item.toLowerCase().endsWith(".torrent")) {
      switchPage("new");
      await handleImportTorrentPath(item);
      return;
    }
    if (/^(https?:\/\/|magnet:\?)/i.test(item)) {
      switchPage("new");
      $("url-input").value = item;
      await handleParseInput();
      return;
    }
  }
}

function hasPendingJobs() {
  return state.jobs.some((j) => ["Queued", "Downloading", "Processing", "Pausing", "Failed"].includes(j.Phase));
}

function startPostActionCountdown(action, seconds) {
  cancelPostActionCountdown();
  if (hasPendingJobs()) return;
  let left = seconds;
  const label = action === "shutdown" ? "自动关机" : "休眠电脑";
  const banner = $("post-action-banner");
  banner.classList.remove("hidden");
  $("post-action-text").textContent = `所有任务已完成，将在 ${left} 秒后${label}…`;
  state.postActionTimer = setInterval(() => {
    left -= 1;
    if (left <= 0) {
      cancelPostActionCountdown();
      invoke("trigger_post_action", { action });
    } else {
      $("post-action-text").textContent = `所有任务已完成，将在 ${left} 秒后${label}…`;
    }
  }, 1000);
}

function cancelPostActionCountdown() {
  if (state.postActionTimer !== null) {
    clearInterval(state.postActionTimer);
    state.postActionTimer = null;
  }
  $("post-action-banner").classList.add("hidden");
}

// App releases are independent of the optional yt-dlp runtime.
const releases = { current: "", latest: null, installing: false, busy: false };
const updateKey = "shizhen.appCheck.";
function readUpdateSetting(key) {
  try { return window.localStorage.getItem(updateKey + key); } catch { return null; }
}
function saveUpdateSetting(key, value) {
  try { window.localStorage.setItem(updateKey + key, value); return true; } catch { return false; }
}

function showRelease(info) {
  releases.latest = info;
  const newer = info.available;
  const status = $("status-version");
  status.textContent = newer ? "新版 v" + info.version : "v" + releases.current;
  status.classList.toggle("has-update", newer);
  $("app-release-panel").classList.toggle("hidden", !newer);
  $("app-update-status").textContent = newer ? "发现新版本 v" + info.version
    : (info.version === releases.current ? "当前已是最新正式版。" : "当前版本高于 GitHub 最新正式版 v" + info.version + "。");
  if (!newer) return;
  $("app-release-title").textContent = "v" + info.version + (info.size ? " · " + fmtSize(info.size) : "");
  $("app-notes").textContent = info.notes || "完整更新说明见 GitHub 发布页。";
  $("app-download").hidden = !info.digest;
  $("app-update-hint").textContent = info.digest
    ? "校验发布签名和 SHA-256 后，等下载与处理队列空闲再原地升级并重启。保留引擎、设置和记录。"
    : "暂无可校验的 Windows x64 便携包，请查看发布页。";
}

async function checkAppUpdate() {
  if (releases.busy || !releases.current) return;
  releases.busy = true;
  $("app-check").disabled = $("app-download").disabled = true;
  $("app-update-status").textContent = "正在连接 GitHub，检查拾帧正式版…";
  const checked = Date.now();
  saveUpdateSetting("last", String(checked));
  try {
    const info = await invoke("check_app_update");
    showRelease(info);
    saveUpdateSetting("cache", JSON.stringify({ current: releases.current, checked, info }));
  } catch (err) {
    $("app-update-status").textContent = String(err);
  } finally {
    $("app-check").disabled = $("app-download").disabled = false;
    releases.busy = false;
  }
}

async function prepareAppUpdate() {
  const info = releases.latest;
  if (releases.busy || !info?.available || !info.digest) return;
  releases.busy = releases.installing = true;
  cancelPostActionCountdown();
  $("app-check").disabled = $("app-download").hidden = true;
  $("app-cancel").hidden = false;
  $("app-cancel").disabled = false;
  $("status-version").textContent = "正在升级";
  $("app-update-status").textContent = "正在核对版本与发布签名…";
  try {
    await invoke("prepare_app_update", { version: info.version, digest: info.digest });
    restarting();
  } catch (err) {
    releases.busy = releases.installing = false;
    $("app-cancel").hidden = true;
    $("app-download").hidden = $("app-check").disabled = false;
    $("status-version").textContent = "新版 v" + info.version;
    $("app-update-status").textContent = String(err);
    showToast(String(err));
  }
}

function restarting() {
  $("app-cancel").hidden = true;
  $("status-version").textContent = "正在重启";
  $("app-update-status").textContent = "下载记录已保存，正在替换程序并重启…";
}

async function initUpdates(version) {
  releases.current = version;
  $("brand-version").textContent = $("status-version").textContent = $("about-version").textContent = "v" + version;
  const auto = $("app-auto");
  auto.checked = readUpdateSetting("auto") === "1";
  auto.addEventListener("change", () => {
    if (!saveUpdateSetting("auto", auto.checked ? "1" : "0")) {
      auto.checked = !auto.checked;
      showToast("无法保存更新偏好，请改用手动检查。");
    }
  });
  await listen("app:update-progress", ({ payload }) => {
    if ($("app-cancel").hidden) return;
    $("app-update-status").textContent = payload < 100 ? "正在下载便携包 · " + payload + "%" : "正在校验并解压…";
  });
  await listen("app:update-waiting", () => {
    if (!releases.installing) return;
    $("status-version").textContent = "等待升级";
    $("app-update-status").textContent = "新版已校验，等待队列和引擎空闲后自动重启。可继续下载或取消升级。";
    showToast("新版已就绪，任务结束后将自动升级并重启。");
  });
  await listen("app:update-restarting", restarting);
  if (!auto.checked) return;
  const age = Date.now() - Number(readUpdateSetting("last"));
  if (age < 0 || age >= 86400000) {
    void checkAppUpdate();
  } else {
    try {
      const cached = JSON.parse(readUpdateSetting("cache"));
      if (cached?.current === version && Date.now() - cached.checked < 86400000 && cached.info?.available) showRelease(cached.info);
    } catch { /* A missing local cache does not block manual updates. */ }
  }
}

function bindProjectActions() {
  const openAbout = () => { switchPage("settings"); switchSettingsTab("about"); };
  $("status-version").addEventListener("click", openAbout);
  $("help-about").addEventListener("click", openAbout);
  for (const [id, page] of [["star-project","star"], ["star-about","star"], ["app-releases","releases"], ["app-feedback","issues"]]) {
    $(id).addEventListener("click", async () => {
      try {
        await invoke("open_project", { page });
        if (page === "star") showToast("在 GitHub 仓库右上角点击 Star 即可支持拾帧，感谢你！");
      } catch (err) { showToast(String(err)); }
    });
  }
  $("app-check").addEventListener("click", checkAppUpdate);
  $("app-download").addEventListener("click", prepareAppUpdate);
  $("app-cancel").addEventListener("click", () => invoke("cancel_app_update").catch(showToast));
}

async function handleCheckAndUpdateEngine() {
  const btn = $("btn-check-update");
  btn.disabled = true;
  btn.textContent = "检查中…";
  try {
    const info = await invoke("check_engine_update");
    if (!info.updateAvailable) {
      showToast(`解析引擎已是最新版本（${info.currentVersion}）`);
      return;
    }
    btn.textContent = `更新至 ${info.latestVersion}…`;
    showToast(`发现新版 ${info.latestVersion}，正在校验安全哈希并更新…`);
    const res = await invoke("apply_engine_update");
    showToast(`更新成功！已升级至 ${res.newVersion}`);
    state.engineVersion = res.newVersion;
    $("engine-status-text").textContent = `引擎就绪 · ${res.newVersion}`;
  } catch (err) {
    showToast(String(err));
  } finally {
    btn.disabled = false;
    btn.textContent = "更新解析引擎";
  }
}

async function handleExportDiagnostics() {
  try {
    $("diag-text").value = await invoke("export_diagnostics");
    openModal("modal-diag");
  } catch (err) {
    showToast(String(err));
  }
}

window.addEventListener("DOMContentLoaded", init);
