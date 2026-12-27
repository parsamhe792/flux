const statusPill = document.getElementById("statusPill");
const statusText = document.getElementById("statusText");
const autoIntercept = document.getElementById("autoIntercept");
const videoButton = document.getElementById("videoButton");
const quickForm = document.getElementById("quickForm");
const urlInput = document.getElementById("urlInput");
const feedback = document.getElementById("feedback");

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

chrome.runtime.sendMessage({ type: "CHECK_HEALTH" }, (res) => {
  if (chrome.runtime.lastError || !res?.connected) {
    statusPill.className = "pill pill-off";
    statusText.textContent = "Flux offline";
  } else {
    statusPill.className = "pill pill-ok";
    statusText.textContent = "Connected";
  }
});

quickForm.addEventListener("submit", (e) => {
  e.preventDefault();
  const url = urlInput.value.trim();
  if (!/^https?:\/\//i.test(url)) {
    feedback.className = "feedback err";
    feedback.textContent = "Enter a valid HTTP or HTTPS link.";
    return;
  }
  feedback.className = "feedback";
  feedback.textContent = "Sending to Flux…";
  chrome.runtime.sendMessage(
    { type: "DOWNLOAD_URL", url, showWindow: true },
    (res) => {
      if (chrome.runtime.lastError || !res?.ok) {
        feedback.className = "feedback err";
        feedback.textContent = res?.error || "Flux is not running.";
      } else {
        feedback.className = "feedback";
        feedback.textContent = "Download started in Flux ✓";
        urlInput.value = "";
      }
    },
  );
});
