// Flux Browser Extension — Minimal Liquid-Glass Video Download Button
// Detects direct HTML5 <video> streams (HTTP/HTTPS .mp4/.webm/etc.) and floats
// a crisp, Shadow-DOM isolated "Download with Flux" pill on hover.
// Intentionally skips blob:/mediasource:/m3u8/mpd adaptive streams so it never
// shows a broken button on YouTube/Twitch/Netflix.

(() => {
  const STREAM_MANIFEST_RE = /\.(m3u8|mpd|ism)(\?|#|$)/i;
  const MIN_WIDTH = 220;
  const MIN_HEIGHT = 140;

  let enabled = true;
  const tracked = new WeakMap(); // video -> { host, btn, dismissed, url }
  const activeOverlays = new Set();

  function getDirectVideoUrl(video) {
    const candidates = [];
    if (video.currentSrc) candidates.push(video.currentSrc);
    if (video.src) candidates.push(video.src);
    for (const source of video.querySelectorAll("source[src]")) {
      if (source.src) candidates.push(source.src);
    }
    for (const raw of candidates) {
      const url = (raw || "").trim();
      if (!/^https?:\/\//i.test(url)) continue;
      if (STREAM_MANIFEST_RE.test(url)) continue;
      return url;
    }
    return null;
  }

  function isEligibleVideo(video) {
    if (!enabled) return false;
    const url = getDirectVideoUrl(video);
    if (!url) return false;
    const rect = video.getBoundingClientRect();
    if (rect.width < MIN_WIDTH || rect.height < MIN_HEIGHT) return false;
    // Skip silent looping background videos unless they expose controls.
    if (video.loop && video.muted && !video.controls) return false;
    return true;
  }

  function positionOverlay(video, entry) {
    if (!enabled || entry.dismissed || !document.contains(video)) {
      entry.host.style.display = "none";
      return;
    }
    const url = getDirectVideoUrl(video);
    const rect = video.getBoundingClientRect();
    const inViewport =
      rect.width >= MIN_WIDTH &&
      rect.height >= MIN_HEIGHT &&
      rect.bottom > 20 &&
      rect.top < window.innerHeight - 20 &&
      rect.right > 20 &&
      rect.left < window.innerWidth - 20;

    if (!url || !inViewport) {
      entry.host.style.display = "none";
      return;
    }

    entry.url = url;
    entry.host.style.display = "block";
    const top = Math.max(8, Math.min(window.innerHeight - 44, rect.top + 10));
    const right = Math.max(8, window.innerWidth - rect.right + 10);
    entry.host.style.top = `${Math.round(top)}px`;
    entry.host.style.right = `${Math.round(right)}px`;
  }

  function createOverlay(video) {
    const host = document.createElement("div");
    host.style.cssText =
      "position:fixed;z-index:2147483646;display:none;pointer-events:auto;";
    const shadow = host.attachShadow({ mode: "closed" });

    const style = document.createElement("style");
    style.textContent = `
      .flux-pill {
        display: inline-flex;
        align-items: center;
        gap: 7px;
        height: 32px;
        padding: 0 6px 0 9px;
        border-radius: 999px;
        font: 500 12px/1 -apple-system, "SF Pro Text", "Segoe UI", system-ui, sans-serif;
        color: #ffffff;
        background: rgba(16, 19, 28, 0.72);
        backdrop-filter: blur(18px) saturate(1.4);
        -webkit-backdrop-filter: blur(18px) saturate(1.4);
        border: 1px solid rgba(255, 255, 255, 0.22);
        box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.2), 0 8px 24px rgba(0, 0, 0, 0.38);
        opacity: 0.78;
        transition: opacity 0.16s ease, transform 0.14s ease, background 0.16s ease;
        user-select: none;
      }
      .flux-pill:hover {
        opacity: 1;
        background: rgba(18, 22, 34, 0.88);
        transform: translateY(-1px);
      }
      .flux-main {
        display: inline-flex;
        align-items: center;
        gap: 7px;
        background: none;
        border: none;
        padding: 0;
        color: inherit;
        font: inherit;
        cursor: pointer;
      }
      .flux-mark {
        width: 18px;
        height: 18px;
        border-radius: 6px;
        display: grid;
        place-items: center;
        background: linear-gradient(145deg, #0a84ff, #3a62f5);
        box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.35);
        flex-shrink: 0;
      }
      .flux-close {
        width: 20px;
        height: 20px;
        border-radius: 50%;
        border: none;
        background: rgba(255, 255, 255, 0.08);
        color: rgba(255, 255, 255, 0.7);
        display: grid;
        place-items: center;
        cursor: pointer;
        padding: 0;
        transition: background 0.14s ease, color 0.14s ease;
      }
      .flux-close:hover {
        background: rgba(255, 255, 255, 0.2);
        color: #fff;
      }
    `;

    const pill = document.createElement("div");
    pill.className = "flux-pill";

    const mainBtn = document.createElement("button");
    mainBtn.type = "button";
    mainBtn.className = "flux-main";
    mainBtn.innerHTML = `
      <span class="flux-mark" aria-hidden="true">
        <svg viewBox="0 0 24 24" width="11" height="11" fill="none">
          <path d="M7 5.5h10.5M7 12h7.5M7 5.5v13" stroke="#fff" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"/>
        </svg>
      </span>
      <span class="flux-label">Download with Flux</span>
    `;

    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "flux-close";
    closeBtn.title = "Hide for this video";
    closeBtn.innerHTML = `
      <svg viewBox="0 0 10 10" width="8" height="8" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round">
        <path d="M2.2 2.2 7.8 7.8M7.8 2.2 2.2 7.8"/>
      </svg>
    `;

    pill.appendChild(mainBtn);
    pill.appendChild(closeBtn);
    shadow.appendChild(style);
    shadow.appendChild(pill);
    document.documentElement.appendChild(host);

    const labelEl = mainBtn.querySelector(".flux-label");
    const entry = {
      video,
      host,
      dismissed: false,
      url: getDirectVideoUrl(video),
    };

    closeBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      e.preventDefault();
      entry.dismissed = true;
      host.style.display = "none";
    });

    mainBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      e.preventDefault();
      if (!entry.url) return;
      labelEl.textContent = "Sending…";
      chrome.runtime.sendMessage(
        {
          type: "DOWNLOAD_URL",
          url: entry.url,
          referer: window.location.href,
          showWindow: false,
        },
        (res) => {
          if (chrome.runtime.lastError || !res?.ok) {
            labelEl.textContent = "Run Flux once first";
          } else {
            labelEl.textContent = "Downloading in Flux ✓";
          }
          setTimeout(() => {
            labelEl.textContent = "Download with Flux";
          }, 2200);
        },
      );
    });

    tracked.set(video, entry);
    activeOverlays.add(entry);
    positionOverlay(video, entry);
  }

  function scanVideo(video) {
    const existing = tracked.get(video);
    if (existing) {
      positionOverlay(video, existing);
      return;
    }
    if (isEligibleVideo(video)) {
      createOverlay(video);
    }
  }

  function scanAll() {
    for (const entry of [...activeOverlays]) {
      if (!document.contains(entry.video)) {
        entry.host.remove();
        activeOverlays.delete(entry);
      } else {
        positionOverlay(entry.video, entry);
      }
    }
    if (!enabled) return;
    for (const video of document.querySelectorAll("video")) {
      scanVideo(video);
    }
  }

  let rafPending = false;
  function scheduleScan() {
    if (rafPending) return;
    rafPending = true;
    requestAnimationFrame(() => {
      rafPending = false;
      scanAll();
    });
  }

  chrome.storage.local.get({ videoButton: true }, (stored) => {
    enabled = stored.videoButton !== false;
    scheduleScan();
  });

  chrome.storage.onChanged.addListener((changes, area) => {
    if (area === "local" && "videoButton" in changes) {
      enabled = changes.videoButton.newValue !== false;
      scheduleScan();
    }
  });

  const observer = new MutationObserver(scheduleScan);
  observer.observe(document.documentElement, {
    childList: true,
    subtree: true,
    attributes: true,
    attributeFilter: ["src"],
  });

  window.addEventListener("scroll", scheduleScan, { passive: true, capture: true });
  window.addEventListener("resize", scheduleScan, { passive: true });
  document.addEventListener("loadedmetadata", scheduleScan, true);
  document.addEventListener("playing", scheduleScan, true);
})();
