// Flux Browser Extension — Manifest V3 Service Worker
// Silently hands off downloads to Flux (never steals focus from Chrome!),
// auto-wakes Flux in the system tray via Native Messaging when closed, and
// serves live download state + controls to the extension popup.

const BRIDGE_BASE = "http://127.0.0.1:46890";
const NATIVE_HOST = "ir.parsamhe.flux";
const CLIENT_HEADER = { "X-Flux-Client": "flux-ext" };

const DEFAULT_SETTINGS = {
  autoIntercept: true,
  videoButton: true,
};

const INTERCEPT_EXTENSIONS = new Set([
  "zip", "rar", "7z", "tar", "gz", "xz", "bz2", "zst",
  "iso", "img", "dmg", "exe", "msi", "apk", "deb", "rpm",
  "mp4", "mkv", "avi", "mov", "webm", "m4v", "wmv",
  "mp3", "flac", "wav", "m4a", "ogg", "aac",
  "pdf", "epub", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
  "bin", "pkg", "torrent",
]);

const MIN_AUTO_SIZE_BYTES = 5 * 1024 * 1024; // 5 MB fallback

async function getSettings() {
  const stored = await chrome.storage.local.get(DEFAULT_SETTINGS);
  return {
    autoIntercept: stored.autoIntercept !== false,
    videoButton: stored.videoButton !== false,
  };
}

function isHttpUrl(url) {
  return typeof url === "string" && /^https?:\/\//i.test(url.trim());
}

function getExtensionFromPath(str) {
  if (!str) return "";
  try {
    const clean = str.split("?")[0].split("#")[0];
    const last = clean.split(/[\\/]/).pop() || "";
    const dot = last.lastIndexOf(".");
    if (dot <= 0) return "";
    return last.slice(dot + 1).toLowerCase();
  } catch {
    return "";
  }
}

function shouldInterceptDownload(item) {
  const url = item.finalUrl || item.url;
  if (!isHttpUrl(url)) return false;
  if (item.byExtensionId) return false;

  const extFromFile = getExtensionFromPath(item.filename);
  const extFromUrl = getExtensionFromPath(url);
  if (INTERCEPT_EXTENSIONS.has(extFromFile) || INTERCEPT_EXTENSIONS.has(extFromUrl)) {
    return true;
  }
  if (typeof item.fileSize === "number" && item.fileSize >= MIN_AUTO_SIZE_BYTES) {
    return true;
  }
  return false;
}

async function getCookieHeader(url) {
  try {
    const cookies = await chrome.cookies.getAll({ url });
    if (!cookies || cookies.length === 0) return "";
    return cookies.map((c) => `${c.name}=${c.value}`).join("; ");
  } catch {
    return "";
  }
}

function sendNative(payload) {
  return new Promise((resolve) => {
    try {
      chrome.runtime.sendNativeMessage(NATIVE_HOST, payload, (response) => {
        if (chrome.runtime.lastError || !response) {
          resolve(null);
        } else {
          resolve(response);
        }
      });
    } catch {
      resolve(null);
    }
  });
}

async function fetchBridge(path, options = {}, timeoutMs = 2000) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(`${BRIDGE_BASE}${path}`, {
      ...options,
      headers: {
        ...CLIENT_HEADER,
        ...(options.headers || {}),
      },
      signal: controller.signal,
    });
    const data = await res.json().catch(() => ({}));
    return { ok: res.ok, status: res.status, data };
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

function updateBadge(activeCount) {
  try {
    if (activeCount > 0) {
      chrome.action.setBadgeBackgroundColor({ color: "#0a84ff" });
      chrome.action.setBadgeText({ text: String(activeCount) });
    } else {
      chrome.action.setBadgeText({ text: "" });
    }
  } catch {
    /* ignore */
  }
}

async function checkFluxHealth(autoWake = false) {
  const res = await fetchBridge("/api/health", { method: "GET" }, 1000);
  if (res?.ok && res.data?.ok) {
    return { connected: true, version: res.data.version || "0.1.0" };
  }
  const native = await sendNative({ action: "health", autoWake });
  if (native?.ok) {
    return { connected: true, version: native.version || "0.1.0" };
  }
  return { connected: false };
}

async function getFluxList() {
  const res = await fetchBridge("/api/list", { method: "GET" }, 1500);
  if (res?.ok && res.data?.ok) {
    updateBadge(res.data.activeCount || 0);
    return res.data;
  }
  // Fallback over Native Messaging (never blocked by VPN system proxies).
  const native = await sendNative({ action: "list", autoWake: false });
  if (native?.ok) {
    updateBadge(native.activeCount || 0);
    return native;
  }
  updateBadge(0);
  return { ok: false, connected: false, items: [], totalSpeed: 0, activeCount: 0 };
}

async function runFluxAction({ command, gid, path, autoWake = false }) {
  const body = { command, gid, path };
  const res = await fetchBridge(
    "/api/action",
    {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    },
    2000,
  );
  if (res?.ok && res.data?.ok) {
    return { ok: true };
  }
  const native = await sendNative({
    action: "itemAction",
    autoWake,
    command,
    gid,
    path,
  });
  if (native?.ok) {
    return { ok: true };
  }
  return { ok: false, error: native?.error || res?.data?.error || "Flux is offline" };
}

async function sendToFlux({ url, filename, referer, showWindow = false, paused = false }) {
  if (!isHttpUrl(url)) {
    return { ok: false, error: "Only direct HTTP/HTTPS links are supported." };
  }
  const cookies = await getCookieHeader(url);
  const payload = {
    url,
    filename: filename || undefined,
    referer: referer || undefined,
    userAgent: navigator.userAgent,
    cookies: cookies || undefined,
    showWindow,
    paused,
  };

  // Fast path: Flux is already open and reachable on 127.0.0.1:46890.
  const res = await fetchBridge(
    "/api/download",
    {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    },
    2500,
  );
  if (res?.ok && res.data?.ok) {
    void getFluxList();
    return { ok: true, gid: res.data.gid };
  }

  // Auto-wake path: launch Flux silently in the tray via Native Messaging
  // (also bypasses any VPN proxy that intercepts 127.0.0.1 in Chrome).
  const native = await sendNative({
    action: "download",
    autoWake: true,
    ...payload,
  });
  if (native?.ok) {
    void getFluxList();
    return { ok: true, gid: native.gid };
  }

  return {
    ok: false,
    error:
      native?.error ||
      res?.data?.error ||
      "Run Flux once so Chrome can auto-start it in the background.",
  };
}

function notify(title, message) {
  try {
    chrome.notifications.create({
      type: "basic",
      iconUrl: "icons/128.png",
      title,
      message,
    });
  } catch {
    /* ignore */
  }
}

// --- Context menu ("Download with Flux") ---

function setupContextMenus() {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: "flux-download",
      title: "Download with Flux",
      contexts: ["link", "video", "audio", "image"],
    });
    chrome.contextMenus.create({
      id: "flux-download-later",
      title: "Add to Flux (Download Later)",
      contexts: ["link", "video", "audio", "image"],
    });
  });
}

chrome.runtime.onInstalled.addListener(() => {
  setupContextMenus();
  // Immediately ping Flux so the in-app setup modal lights up "Connected ✓".
  void checkFluxHealth(false);
});

chrome.runtime.onStartup.addListener(() => {
  setupContextMenus();
  void checkFluxHealth(false);
});

// Gently notify Flux that the extension is installed whenever the user switches
// tabs (throttled to once every 30s) so Flux's green status dot lights up even
// when Flux is opened after Chrome was already running.
let lastAutoPing = 0;
chrome.tabs?.onActivated?.addListener(() => {
  const now = Date.now();
  if (now - lastAutoPing < 30000) return;
  lastAutoPing = now;
  void checkFluxHealth(false);
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== "flux-download" && info.menuItemId !== "flux-download-later") {
    return;
  }
  const targetUrl = info.linkUrl || info.srcUrl;
  if (!isHttpUrl(targetUrl)) {
    notify("Flux", "That link is not a direct HTTP/HTTPS download.");
    return;
  }
  const paused = info.menuItemId === "flux-download-later";
  const result = await sendToFlux({
    url: targetUrl,
    referer: info.pageUrl || tab?.url || "",
    showWindow: false,
    paused,
  });
  if (!result.ok) {
    notify("Flux — Could not start", result.error);
  }
});

// --- Automatic Chrome download interception (silent handoff + auto-wake) ---

chrome.downloads.onCreated.addListener(async (item) => {
  const settings = await getSettings();
  if (!settings.autoIntercept) return;
  if (!shouldInterceptDownload(item)) return;

  const url = item.finalUrl || item.url;
  const baseFilename = item.filename
    ? item.filename.split(/[\\/]/).pop()
    : undefined;

  try {
    await chrome.downloads.pause(item.id);
  } catch {
    return;
  }

  const result = await sendToFlux({
    url,
    filename: baseFilename,
    referer: item.referrer || "",
    showWindow: false,
  });

  if (result.ok) {
    try {
      await chrome.downloads.cancel(item.id);
      await chrome.downloads.erase({ id: item.id });
    } catch {
      /* already finished/cancelled */
    }
  } else {
    try {
      await chrome.downloads.resume(item.id);
    } catch {
      /* ignore */
    }
  }
});

// --- Messages from content script (video button) & popup ---

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (msg?.type === "CHECK_HEALTH") {
    checkFluxHealth(Boolean(msg.autoWake)).then(sendResponse);
    return true;
  }
  if (msg?.type === "GET_LIST") {
    getFluxList().then(sendResponse);
    return true;
  }
  if (msg?.type === "ITEM_ACTION") {
    runFluxAction({
      command: msg.command,
      gid: msg.gid,
      path: msg.path,
      autoWake: Boolean(msg.autoWake),
    }).then(sendResponse);
    return true;
  }
  if (msg?.type === "DOWNLOAD_URL") {
    sendToFlux({
      url: msg.url,
      filename: msg.filename,
      referer: msg.referer || sender?.tab?.url || "",
      showWindow: Boolean(msg.showWindow),
      paused: Boolean(msg.paused),
    }).then(sendResponse);
    return true;
  }
  return false;
});
