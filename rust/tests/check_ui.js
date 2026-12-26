// From rust/: ..\engine\qjs.exe --std tests/check_ui.js
// Run the real handlers with a minimal DOM and no OS, clipboard or network access.
const source = std.loadFile("apps/shizhen-desktop/ui/app.js");
if (!source) throw new Error("app.js not found");
const events = {}, nodes = {}, items = [{ checked: true }];
const noop = () => {};
const check = (ok, message) => { if (!ok) throw new Error(message); };
const document = {
  getElementById(id) {
    return nodes[id] ??= {
      classList: { add: noop, remove: noop, toggle: noop, contains: () => true },
      addEventListener: (name, fn) => { events[id + ":" + name] = fn; },
      querySelectorAll: () => [], querySelector: () => null,
      insertAdjacentHTML(_, html) { items.push({ checked: html.includes(" checked") }); },
    };
  },
  querySelectorAll(query) {
    if (query === "#pl-list input") return items;
    if (query === "#pl-list input:checked") return items.filter((i) => i.checked);
    return [];
  },
  querySelector: () => items.find((i) => !i.checked),
};
const window = {
  innerWidth: 1200, updateCalls: 0, installs: 0, storage: {},
  localStorage: { getItem(k) { return window.storage[k] ?? null; }, setItem(k,v) { window.storage[k]=v; } },
  addEventListener(name, fn) { events[name] = fn; },
  __TAURI__: {
    event: { listen(name, fn) { events[name] = fn; } },
    core: { async invoke(name, args) {
      if (name === "app_ready") return null;
      if (name === "open_project") { window.page = args.page; return; }
      if (name === "check_app_update") {
        window.updateCalls++;
        if (window.offline) throw "offline";
        return window.release;
      }
      if (name === "prepare_app_update") {
        window.installs++;
        window.args = args;
        events["app:update-progress"]({ payload: 35 });
        events["app:update-waiting"]();
        if (window.cancelUpgrade) throw "已取消升级";
        events["app:update-restarting"]();
        return;
      }
      if (name === "bootstrap") return { appVersion: "2.3.0", prefs: {}, portableSetup: true };
      if (name === "setup_engines") return "2026.12.12";
      if (name === "view_inspect_job") return {
        id: "new", phase: "Downloading", percent: 40, speed: { value: "0", unit: "KB/s" },
      };
      if (name === "cancel_inspect") { window.cancels++; return; }
      if (window.pending && ["inspect_url","inspect_magnet","sniffer_inspect_candidate"].includes(name))
        return new Promise((resolve,reject)=>window.pending.push({resolve,reject}));
      if (name === "inspect_url") return { Entries: [{ Index: 2 }] };
      if (name === "validate_clip_range") return { StartSeconds: 1.375, EndSeconds: null };
      if (name === "view_group_formats") return {
        videos: ["AV1", "H.264", "VP9"].map((codec, index) => ({ codec, index, label: "1080p" })),
        audios: [{ index: 3, label: "纯音频", codec: "MP3", sub: "MP3" }], others: [],
      };
      throw new Error("Unexpected invoke " + name);
    } },
  },
};

const load = new Function("window", "document", "events", "check", "noop", source + `
  const setTimeout = noop, requestAnimationFrame = noop, setInterval = () => 1, clearInterval = noop;
  showToast = noop;
  updateMaximizeIcon = syncSettingsUI = refreshCookieProfiles = applyNavLayout = applyAccentAndTheme = noop;
  const inspect = renderInspector;
  const drawQueue = renderQueue;
  refreshDashboardFromBackend = renderQueue = renderDone = renderInspector = noop;
  handlePasteFromClipboard = noop;
  return (async () => {
    await init();
    check($("status-version").textContent === "v2.3.0" && !window.updateCalls && !window.page, "offline by default");
    await events["star-project:click"]();
    check(window.page === "star" && !window.updateCalls, "Star navigates only on request");
    await events["status-version:click"]();
    check(state.activeSettingsTab === "about", "version shortcut");
    window.offline=true;
    await events["app-check:click"]();
    check(!$("app-check").disabled && $("app-update-status").textContent === "offline","manual retry");
    window.offline=false;
    window.release={version:"2.3.0",available:false};
    await events["app-check:click"]();
    check($("app-update-status").textContent.includes("最新正式版"),"up to date");
    window.release={version:"2.3.1",available:true,notes:"<b>text</b>",size:4096};
    await events["app-check:click"]();
    check($("app-download").hidden && $("app-notes").textContent === "<b>text</b>","no digest or unescaped html");
    window.release.digest="a".repeat(64);
    await Promise.all([events["app-check:click"](),events["app-check:click"]()]);
    check(window.updateCalls===4 && !$("app-download").hidden,"deduplicated");
    $("app-auto").checked = true;
    events["app-auto:change"]();
    await initUpdates("2.3.0");
    check(window.updateCalls===4 && $("status-version").textContent.includes("2.3.1"),"daily cache");
    startPostActionCountdown("shutdown", 15);
    window.cancelUpgrade = true;
    await events["app-download:click"]();
    check(state.postActionTimer === null && !$("app-download").hidden && !releases.busy, "cancel and retry");
    window.cancelUpgrade = false;
    await events["app-download:click"]();
    check(window.installs===2 && window.args.version==="2.3.1" && window.args.digest===window.release.digest &&
      !("directory" in window.args) && $("app-cancel").hidden && $("status-version").textContent==="正在重启", "in-place upgrade");
    releases.installing = releases.busy = false;
    switchPage("new");
    print("PASS Star, app check, cache, waiting, cancellation and restart");
    check($("btn-check-update").disabled && !state.engineReady, "first run");
    await events["setup-engines:click"]();
    check(state.engineReady && !$("btn-check-update").disabled, "engine installed");
    for (const type of ["checkbox", "radio", "range", "text", "url"]) {
      document.activeElement = { tagName: "INPUT", type };
      let intercepted = false;
      events.keydown({ key: "v", ctrlKey: true, preventDefault() { intercepted = true; } });
      check(intercepted === !["text", "url"].includes(type), "paste on " + type);
    }
    const tx = { Bytes: 1024, Total: 2048, TotalEstimated: true };
    const job = { Phase: "Downloading" };
    check(buildQueueMetaText(job,tx).includes("已传输 1 KB / 约 2 KB"), "queue estimate");
    const freshFields = ["insp-live-pct","insp-live-speed","insp-live-bytes","insp-live-eta"];
    const snapshot = freshFields.map(id=>[$(id).textContent,$(id).innerHTML]);
    patchInspectorLive(tx);
    check($("insp-live-bytes").textContent==="1 KB / 约 2 KB", "matching inspector");
    freshFields.forEach((id,i)=>{ [$(id).textContent,$(id).innerHTML] = snapshot[i]; });
    check(transferSizeText({ Bytes: 0, Total: 2048 })==="0 B / 2 KB", "measured total");
    check(transferSizeText({ Bytes: 4096, Total: 2048 })==="4 KB", "stale total");
    check(transferSizeText({ Bytes: 4096, Total: 0 })==="4 KB", "unknown total");
    check(fmtSize(10.5 * 1024 * 1024)==="10.5 MB","size precision");
    print("PASS queue and inspector measured, estimated and unknown sizes");
    const notices = [];
    showToast = (msg) => notices.push(msg);
    window.pending = [];
    window.cancels = 0;
    const first = inspectSingleUrl("https://example.org/a");
    const current = inspectSingleUrl("https://example.org/b");
    window.pending[0].reject("已取消解析。");
    await first;
    check(!notices.length && $("parse-status").innerHTML.includes("btn-parse-cancel"), "old cancellation hid new inspection or showed a toast");
    const duplicate = inspectSingleUrl("https://example.org/b");
    check(window.pending.length === 2, "duplicate inspection");
    window.pending[1].resolve({Title:"current",Formats:[]});
    await Promise.all([current,duplicate]);
    check($("probe-title").textContent==="current" && !$("parse-status").innerHTML, "current inspection completed");
    const late = inspectSingleUrl("https://example.org/c");
    const latest = inspectSingleUrl("https://example.org/d");
    window.pending[3].resolve({Title:"latest",Formats:[]});
    await latest;
    window.pending[2].resolve({Title:"late",Formats:[]});
    await late;
    check($("probe-title").textContent==="latest" && !notices.length,"late result overwrote new selection");
    const cancelled = inspectSingleUrl("https://example.org/e");
    events["btn-parse-cancel:click"]();
    check(window.cancels===1 && !$("parse-status").innerHTML, "cancel immediately");
    window.pending[4].reject("已取消解析。");
    await cancelled;
    check(notices.length===1 && notices[0]==="已取消解析","only explicit cancel shows notice");
    const cleared = inspectMagnet("magnet:?test");
    resetNewPage();
    window.pending[5].reject("已取消解析。");
    await cleared;
    check(window.cancels===2 && notices.length===1 && !$("parse-status").innerHTML,"clear invalidates inspection");
    window.pending=null;
    showToast=noop;
    print("PASS duplicate inspection, superseded cancel, late result, manual cancel and reset");
    await showProbeResult({ Formats: [] }, {}, null);
    for (const codec of ["AV1", "H.264", "VP9"]) check($("quality-groups").innerHTML.includes(codec), codec);
    check(($("quality-groups").innerHTML.match(/MP3/g) || []).length === 1, "duplicate audio label");
    let hidden;
    $("insp-clip-reset").classList.toggle = (name, on) => { if (name === "hidden") hidden = on; };
    $("insp-clip-start").value = "1.375";
    $("insp-clip-end").value = "";
    await validateAndStoreInlineClip();
    check(hidden === false && $("btn-clip-label").textContent.includes("00:01.375"), "immediate clip reset");
    $("insp-clip-start").value = "";
    await validateAndStoreInlineClip();
    check(hidden === true && !state.clipRange, "clear clip");
    check(fmtSecClock(59.999) === "00:59.999" && fmtSecClock(3601.2) === "01:00:01.2", "clip");
    state.clipInvalid = true;
    resetNewPage();
    check(!state.clipInvalid, "reset");
    openPlaylistModal({ Entries: [{ Index: 1 }], HasMore: true }, "local");
    events["pl-select-none:click"]();
    await handleLoadMorePlaylist();
    check($("pl-count").textContent === "已选 0 / 已加载 2 集", "selection on next page");
    events["pl-select-all:click"]();
    check($("pl-count").textContent === "已选 2 / 已加载 2 集", "select all");
    for (const percent of [0.1, 0]) {
      openMagnetModal({ files: [] }, { jobId: "test", percent });
      check($("mag-pick-dir").disabled === (percent > 0), "magnet directory");
    }
    startPostActionCountdown("shutdown", 15);
    check(state.postActionTimer !== null, "start timer");
    await events["jobs:changed"]({ payload: [{ Id: "new", Phase: "Queued", Mcp: true, Quality: { Pixels: 720 } }] });
    drawQueue();
    check($("queue-list").innerHTML.includes(">MCP</span>"), "MCP queue source badge");
    check(state.postActionTimer === null, "cancel timer");
    state.activePage = "queue";
    state.selectedJobId = "new";
    state.jobs[0].Phase = "Downloading";
    state.progress.set("new", { transfer: { Speed: 2048, Eta: 500 } });
    await inspect();
    check($("inspector-pane").innerHTML.includes('id="insp-live-speed">0<'), "zero snapshot");
    check(!$("insp-live-speed").innerHTML && !$("insp-live-eta").textContent, "stale event");
    print("PASS app.js syntax, inspector, paste, codecs, clip, playlist, magnet directory and countdown");
  })();
`);
load(window, document, events, check, noop).catch((err) => {
  std.err.puts(String(err) + "\n" + err.stack);
  std.exit(1);
});
