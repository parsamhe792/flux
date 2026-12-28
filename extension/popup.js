const statusDot = document.getElementById("statusDot");
const speedText = document.getElementById("speedText");
const openAppBtn = document.getElementById("openAppBtn");
const downloadsList = document.getElementById("downloadsList");
const autoIntercept = document.getElementById("autoIntercept");
const videoButton = document.getElementById("videoButton");
const quickForm = document.getElementById("quickForm");
const laterBtn = document.getElementById("laterBtn");
const urlInput = document.getElementById("urlInput");
const feedback = document.getElementById("feedback");

const ICON_PAUSE = `<svg viewBox="0 0 24 24" width="13" height="13"><rect x="6.5" y="5" width="3.8" height="14" rx="1.2" fill="currentColor"/><rect x="13.7" y="5" width="3.8" height="14" rx="1.2" fill="currentColor"/></svg>`;
const ICON_PLAY = `<svg viewBox="0 0 24 24" width="13" height="13"><path d="M8 5.5v13c0 .8.9 1.3 1.6.9l10-6.5c.6-.4.6-1.4 0-1.8l-10-6.5c-.7-.4-1.6.1-1.6.9Z" fill="currentColor"/></svg>`;
const ICON_FOLDER = `<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6.5A2.5 2.5 0 0 1 5.5 4H9l2 2h7.5A2.5 2.5 0 0 1 21 8.5v9a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 17.5v-11Z"/></svg>`;
const ICON_OPEN = `<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M14 4h6v6M10 14 20 4M20 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h4"/></svg>`;
const ICON_TRASH = `<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16M9 7V5a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2M6 7l1 13a1 1 0 0 0 1 1h8a1 1 0 0 0 1-1l1-13"/></svg>`;

function formatBytes(n) {
  if (!n) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const i = Math.min(units.length - 1, Math.floor(Math.log(n) / Math.log(1024)));
  return `${(n / 1024 ** i).toFixed(i === 0 ? 0 : 1)} ${units[i]}`;
}

function escapeHtml(s) {
  return String(s)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function setFeedback(text, isErr = false) {
  feedback.className = isErr ? "feedback err" : "feedback";
  feedback.textContent = text;
}

chrome.storage.local.get(
  { autoIntercept: true, videoButton: true },
  (stored) => {
    autoIntercept.checked = stored.autoIntercept !== false;
    videoButton.checked = stored.videoButton !== false;
  },
);

autoIntercept.addEventListener("change", () => {
  chrome.storage.local.set({ autoIntercept: autoIntercept.checked });
});

videoButton.addEventListener("change", () => {
  chrome.storage.local.set({ videoButton: videoButton.checked });
});

function runAction(command, extra = {}) {
  chrome.runtime.sendMessage(
    { type: "ITEM_ACTION", command, ...extra },
    (res) => {
      if (chrome.runtime.lastError || !res?.ok) {
        setFeedback(res?.error || "Could not reach Flux.", true);
      } else {
        setFeedback("");
        refreshList();
      }
    },
  );
}

openAppBtn.addEventListener("click", () => {
  runAction("showApp", { autoWake: true });
});

function renderDownloads(data) {
  if (!data?.ok) {
    statusDot.className = "dot off";
    speedText.textContent = "Sleeping (auto-wakes on download)";
    downloadsList.innerHTML = `
      <div class="empty-msg">
        <div>Flux is currently closed. Downloads from Chrome will wake it silently in the tray.</div>
        <button id="wakeBtn" type="button" class="wake-btn">Start Flux in Tray</button>
      </div>
    `;
    const wakeBtn = document.getElementById("wakeBtn");
    wakeBtn?.addEventListener("click", () => {
      wakeBtn.textContent = "Starting…";
      chrome.runtime.sendMessage({ type: "CHECK_HEALTH", autoWake: true }, () => {
        refreshList();
      });
    });
    return;
  }

  statusDot.className = "dot ok";
  const active = data.activeCount || 0;
  speedText.textContent =
    active > 0
      ? `${formatBytes(data.totalSpeed || 0)}/s · ${active} active`
      : "Connected · Idle";

  const items = Array.isArray(data.items) ? data.items : [];
  if (items.length === 0) {
    downloadsList.innerHTML = `
      <div class="empty-msg">No downloads yet. Click any file link or video button in Chrome.</div>
    `;
    return;
  }

  downloadsList.innerHTML = items
    .slice(0, 12)
    .map((item) => {
      const pct =
        item.status === "complete"
          ? 100
          : item.totalLength > 0
            ? Math.min(100, (item.completedLength / item.totalLength) * 100)
            : 0;
      const metaParts = [
        `${formatBytes(item.completedLength)} / ${item.totalLength ? formatBytes(item.totalLength) : "?"}`,
        `${pct.toFixed(0)}%`,
      ];
      if (item.status === "active") {
        metaParts.push(`${formatBytes(item.downloadSpeed)}/s`);
      } else {
        metaParts.push(item.status);
      }

      let buttons = "";
      if (item.status === "active" || item.status === "waiting") {
        buttons += `<button class="act-btn" data-cmd="pause" data-gid="${escapeHtml(item.gid)}" title="Pause">${ICON_PAUSE}</button>`;
        buttons += `<button class="act-btn danger" data-cmd="remove" data-gid="${escapeHtml(item.gid)}" title="Cancel">${ICON_TRASH}</button>`;
      } else if (item.status === "paused") {
        buttons += `<button class="act-btn" data-cmd="resume" data-gid="${escapeHtml(item.gid)}" title="Resume">${ICON_PLAY}</button>`;
        buttons += `<button class="act-btn danger" data-cmd="remove" data-gid="${escapeHtml(item.gid)}" title="Cancel">${ICON_TRASH}</button>`;
      } else if (item.status === "complete") {
        if (item.filePath) {
          buttons += `<button class="act-btn" data-cmd="openFile" data-path="${escapeHtml(item.filePath)}" title="Open file">${ICON_OPEN}</button>`;
          buttons += `<button class="act-btn" data-cmd="openFolder" data-path="${escapeHtml(item.filePath)}" title="Show in folder">${ICON_FOLDER}</button>`;
        }
        buttons += `<button class="act-btn danger" data-cmd="removeResult" data-gid="${escapeHtml(item.gid)}" title="Remove">${ICON_TRASH}</button>`;
      } else {
        buttons += `<button class="act-btn danger" data-cmd="removeResult" data-gid="${escapeHtml(item.gid)}" title="Remove">${ICON_TRASH}</button>`;
      }

      return `
        <div class="dl-row">
          <div class="dl-top">
            <div class="dl-info">
              <div class="dl-name" title="${escapeHtml(item.fileName)}">${escapeHtml(item.fileName)}</div>
              <div class="dl-meta">${escapeHtml(metaParts.join(" · "))}</div>
            </div>
            <div class="dl-actions">${buttons}</div>
          </div>
          <div class="dl-track">
            <div class="dl-bar ${escapeHtml(item.status)}" style="width:${pct.toFixed(1)}%"></div>
          </div>
        </div>
      `;
    })
    .join("");
}

downloadsList.addEventListener("click", (e) => {
  const btn = e.target.closest("button[data-cmd]");
  if (!btn) return;
  const cmd = btn.getAttribute("data-cmd");
  const gid = btn.getAttribute("data-gid") || undefined;
  const path = btn.getAttribute("data-path") || undefined;
  runAction(cmd, { gid, path });
});

function refreshList() {
  chrome.runtime.sendMessage({ type: "GET_LIST" }, (res) => {
    if (chrome.runtime.lastError) return;
    renderDownloads(res);
  });
}

function submitQuickUrl(paused) {
  const url = urlInput.value.trim();
  if (!/^https?:\/\//i.test(url)) {
    setFeedback("Enter a valid HTTP or HTTPS link.", true);
    return;
  }
  setFeedback(paused ? "Saving for later…" : "Starting in Flux…");
  chrome.runtime.sendMessage(
    { type: "DOWNLOAD_URL", url, showWindow: false, paused },
    (res) => {
      if (chrome.runtime.lastError || !res?.ok) {
        setFeedback(res?.error || "Could not add download.", true);
      } else {
        setFeedback(paused ? "Saved to Paused list ✓" : "Download started ✓");
        urlInput.value = "";
        refreshList();
      }
    },
  );
}

quickForm.addEventListener("submit", (e) => {
  e.preventDefault();
  submitQuickUrl(false);
});

laterBtn.addEventListener("click", () => {
  submitQuickUrl(true);
});

refreshList();
setInterval(refreshList, 1000);
