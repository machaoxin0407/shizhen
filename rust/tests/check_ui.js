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
  innerWidth: 1200,
  addEventListener(name, fn) { events[name] = fn; },
  __TAURI__: {
    event: { listen(name, fn) { events[name] = fn; } },
    core: { async invoke(name) {
      if (name === "bootstrap") return { prefs: {}, portableSetup: true };
      if (name === "setup_engines") return "2026.12.12";
      if (name === "view_inspect_job") return {
        id: "new", phase: "Downloading", percent: 40, speed: { value: "0", unit: "KB/s" },
      };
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
  refreshDashboardFromBackend = renderQueue = renderDone = renderInspector = noop;
  handlePasteFromClipboard = noop;
  return (async () => {
    await init();
    check($("btn-check-update").disabled && !state.engineReady, "first run");
    await events["setup-engines:click"]();
    check(state.engineReady && !$("btn-check-update").disabled, "engine installed");
    for (const type of ["checkbox", "radio", "range", "text", "url"]) {
      document.activeElement = { tagName: "INPUT", type };
      let intercepted = false;
      events.keydown({ key: "v", ctrlKey: true, preventDefault() { intercepted = true; } });
      check(intercepted === !["text", "url"].includes(type), "paste on " + type);
    }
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
    await events["jobs:changed"]({ payload: [{ Id: "new", Phase: "Queued" }] });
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
