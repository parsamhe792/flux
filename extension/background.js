// Flux Browser Extension — Manifest V3 Service Worker
// Hands off browser downloads, right-click links, and direct HTML5 videos
// to Flux's localhost bridge (127.0.0.1:46890).

const BRIDGE_BASE = "http://127.0.0.1:46890";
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

const MIN_AUTO_SIZE_BYTES = 5 * 1024 * 1024; // 5 MB fallback for extension-less URLs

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
  // Never intercept downloads created by extensions (avoids loops).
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

async function checkFluxHealth() {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 1200);
  try {
    const res = await fetch(`${BRIDGE_BASE}/api/health`, {
      method: "GET",
      headers: CLIENT_HEADER,
      signal: controller.signal,
    });
    if (!res.ok) return { connected: false };
    const data = await res.json();
    return { connected: Boolean(data?.ok), version: data?.version || "0.1.0" };
  } catch {
    return { connected: false };
  } finally {
    clearTimeout(timer);
  }
}

async function sendToFlux({ url, filename, referer, showWindow = true }) {
  if (!isHttpUrl(url)) {
    return { ok: false, error: "Only direct HTTP/HTTPS links are supported." };
  }
  const cookies = await getCookieHeader(url);
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 3500);
  try {
    const res = await fetch(`${BRIDGE_BASE}/api/download`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        ...CLIENT_HEADER,
      },
      body: JSON.stringify({
        url,
        filename: filename || undefined,
        referer: referer || undefined,
        userAgent: navigator.userAgent,
        cookies: cookies || undefined,
        showWindow,
      }),
      signal: controller.signal,
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok || !data?.ok) {
      return {
        ok: false,
        error: data?.error || `Flux returned HTTP ${res.status}`,
      };
    }
    return { ok: true, gid: data.gid };
  } catch {
    return {
      ok: false,
      error: "Flux is not running. Open Flux first and try again.",
    };
  } finally {
    clearTimeout(timer);
  }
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
  });
}

chrome.runtime.onInstalled.addListener(() => {
  setupContextMenus();
});

chrome.runtime.onStartup.addListener(() => {
  setupContextMenus();
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== "flux-download") return;
  const targetUrl = info.linkUrl || info.srcUrl;
  if (!isHttpUrl(targetUrl)) {
    notify("Flux", "That link is not a direct HTTP/HTTPS download.");
    return;
  }
  const result = await sendToFlux({
    url: targetUrl,
    referer: info.pageUrl || tab?.url || "",
    showWindow: true,
  });
  if (!result.ok) {
    notify("Flux — Not Connected", result.error);
  }
});

// --- Automatic Chrome download interception (with seamless fallback) ---

chrome.downloads.onCreated.addListener(async (item) => {
  const settings = await getSettings();
  if (!settings.autoIntercept) return;
  if (!shouldInterceptDownload(item)) return;

  const url = item.finalUrl || item.url;
  const baseFilename = item.filename
    ? item.filename.split(/[\\/]/).pop()
    : undefined;

  // Pause Chrome's download while we hand it off to Flux. If Flux is closed,
  // we resume Chrome's download immediately so nothing is ever lost.
  try {
    await chrome.downloads.pause(item.id);
  } catch {
    return;
  }

  const result = await sendToFlux({
    url,
    filename: baseFilename,
    referer: item.referrer || "",
    showWindow: true,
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
    checkFluxHealth().then(sendResponse);
    return true;
  }
  if (msg?.type === "DOWNLOAD_URL") {
    sendToFlux({
      url: msg.url,
      filename: msg.filename,
      referer: msg.referer || sender?.tab?.url || "",
      showWindow: msg.showWindow !== false,
    }).then(sendResponse);
    return true;
  }
  return false;
});
