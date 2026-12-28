import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  Aria2Client,
  fileNameFromUri,
  isTauri,
  resolveEngine,
  type DownloadItem,
  type DownloadStatus,
  type EngineInfo,
  type GlobalStat,
} from "./aria2";

type Filter = "all" | "active" | "paused" | "complete" | "error";
type ThemeMood = "dark" | "light";
type FileCategory =
  | "Video"
  | "Music"
  | "Archive"
  | "Program"
  | "Document"
  | "Image"
  | "Other";

const FILTERS: { key: Filter; label: string; title: string }[] = [
  { key: "all", label: "All", title: "All Downloads" },
  { key: "active", label: "Downloading", title: "Active Downloads" },
  { key: "paused", label: "Paused", title: "Paused Downloads" },
  { key: "complete", label: "Completed", title: "Completed" },
  { key: "error", label: "Failed", title: "Failed" },
];

const STATUS_LABEL: Record<DownloadStatus, string> = {
  active: "Downloading",
  waiting: "Queued",
  paused: "Paused",
  complete: "Completed",
  error: "Failed",
  removed: "Cancelled",
};

const THEME_STORAGE_KEY = "flux.themeMood";
const SEEN_RELEASE_KEY = "flux.seenReleaseTag";
const EXT_DISMISSED_KEY = "flux.extHintDismissed";
const EXT_CONNECTED_BEFORE_KEY = "flux.extEverConnected";
const CURRENT_VERSION = "0.1.2";
const RELEASES_API_URL =
  "https://api.github.com/repos/parsamhe792/flux/releases?per_page=4";
const RELEASES_PAGE_URL = "https://github.com/parsamhe792/flux/releases";

interface ReleaseNote {
  tag: string;
  name: string;
  body: string;
  url: string;
  date: string;
  setupUrl?: string;
  setupSha256?: string;
}

interface PersistedHistoryItem {
  gid: string;
  status: DownloadStatus;
  fileName: string;
  filePath: string;
  uri: string;
  dir: string;
  totalLength: number;
  completedLength: number;
  errorMessage?: string | null;
  finishedAt?: number;
}

interface PendingAdd {
  url: string;
  fileName: string;
  targetDir: string;
}

function extractSetupSha256(body: string): string | undefined {
  const m = body.match(/Flux-Setup\.exe\s+SHA256:\s*`?([a-fA-F0-9]{64})`?/i);
  return m ? m[1].toLowerCase() : undefined;
}

const BUILTIN_RELEASE: ReleaseNote = {
  tag: `v${CURRENT_VERSION}`,
  name: "Flux v0.1.2",
  body: [
    "• Persistent download history — completed & saved downloads now stay in Flux after closing and reopening",
    "• New 'Download Now' / 'Download Later' popup when pasting or adding links",
    "• Fixed 'Show in folder' & automatic category subfolders (Video, Compressed, Programs, Music, Documents, Images)",
  ].join("\n"),
  url: RELEASES_PAGE_URL,
  date: "Current version",
};

function compareSemver(a: string, b: string): number {
  const pa = a.replace(/^v/i, "").split(".").map((n) => parseInt(n, 10) || 0);
  const pb = b.replace(/^v/i, "").split(".").map((n) => parseInt(n, 10) || 0);
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
    const da = pa[i] ?? 0;
    const db = pb[i] ?? 0;
    if (da !== db) return da > db ? 1 : -1;
  }
  return 0;
}

// --- Icons (crisp minimal stroke SVGs, zero external deps) -------------------

function FilterIcon({ filter }: { filter: Filter }) {
  switch (filter) {
    case "all":
      return (
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <rect x="4" y="4" width="7" height="7" rx="2" />
          <rect x="13" y="4" width="7" height="7" rx="2" />
          <rect x="4" y="13" width="7" height="7" rx="2" />
          <rect x="13" y="13" width="7" height="7" rx="2" />
        </svg>
      );
    case "active":
      return (
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M12 4v12m0 0-4.5-4.5M12 16l4.5-4.5" />
          <path d="M5 20h14" />
        </svg>
      );
    case "paused":
      return (
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <rect x="6" y="5" width="4" height="14" rx="1.2" />
          <rect x="14" y="5" width="4" height="14" rx="1.2" />
        </svg>
      );
    case "complete":
      return (
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <circle cx="12" cy="12" r="8.5" />
          <path d="m8.5 12.2 2.3 2.3 4.7-4.8" />
        </svg>
      );
    case "error":
      return (
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <circle cx="12" cy="12" r="8.5" />
          <path d="M12 8.2v4.5M12 15.8h.01" />
        </svg>
      );
  }
}

function PauseIcon() {
  return (
    <svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true">
      <rect x="6.5" y="5" width="3.8" height="14" rx="1.2" fill="currentColor" />
      <rect x="13.7" y="5" width="3.8" height="14" rx="1.2" fill="currentColor" />
    </svg>
  );
}

function PlayIcon() {
  return (
    <svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true">
      <path
        d="M8 5.5v13c0 .8.9 1.3 1.6.9l10-6.5c.6-.4.6-1.4 0-1.8l-10-6.5c-.7-.4-1.6.1-1.6.9Z"
        fill="currentColor"
      />
    </svg>
  );
}

function TrashIcon() {
  return (
    <svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M4 7h16" />
      <path d="M9 7V5a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2" />
      <path d="M6 7l1 13a1 1 0 0 0 1 1h8a1 1 0 0 0 1-1l1-13" />
    </svg>
  );
}

function RetryIcon() {
  return (
    <svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
      <path d="M20 12a8 8 0 1 1-2.3-5.6" />
      <path d="M20 3v4h-4" />
    </svg>
  );
}

function PlusIcon() {
  return (
    <svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round">
      <path d="M12 5v14M5 12h14" />
    </svg>
  );
}

function LinkIcon() {
  return (
    <svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M10 13a5 5 0 0 0 7.07 0l2.83-2.83a5 5 0 0 0-7.07-7.07L11 4.93" />
      <path d="M14 11a5 5 0 0 0-7.07 0L4.1 13.83a5 5 0 0 0 7.07 7.07L13 19.07" />
    </svg>
  );
}

function SearchIcon() {
  return (
    <svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <circle cx="11" cy="11" r="7" />
      <path d="m20 20-3.5-3.5" />
    </svg>
  );
}

function GaugeIcon() {
  return (
    <svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round">
      <path d="M4 14a8 8 0 1 1 16 0" />
      <path d="M12 14l4-4" />
      <path d="M3 19h18" />
    </svg>
  );
}

function FolderIcon() {
  return (
    <svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round">
      <path d="M3 6.5A2.5 2.5 0 0 1 5.5 4H9l2 2h7.5A2.5 2.5 0 0 1 21 8.5v9a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 17.5v-11Z" />
    </svg>
  );
}

function OpenFileIcon() {
  return (
    <svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M14 4h6v6" />
      <path d="M10 14 20 4" />
      <path d="M20 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h4" />
    </svg>
  );
}

function SunIcon() {
  return (
    <svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round">
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2.5v2M12 19.5v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2.5 12h2M19.5 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
    </svg>
  );
}

function MoonIcon() {
  return (
    <svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round">
      <path d="M20.5 14.5A8.5 8.5 0 0 1 9.5 3.5a8.5 8.5 0 1 0 11 11Z" />
    </svg>
  );
}

function BellIcon() {
  return (
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      <path d="M18 8.5a6 6 0 1 0-12 0c0 7-3 8.5-3 8.5h18s-3-1.5-3-8.5" />
      <path d="M10.3 21a1.9 1.9 0 0 0 3.4 0" />
    </svg>
  );
}

function StartupIcon() {
  return (
    <svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round">
      <path d="M12 3v8" />
      <path d="M6.8 6.8a7.5 7.5 0 1 0 10.4 0" />
    </svg>
  );
}

function PuzzleIcon() {
  return (
    <svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round">
      <path d="M10 4.5a2 2 0 1 1 4 0v1.5h3a2 2 0 0 1 2 2v3h-1.5a2 2 0 1 0 0 4H19v3a2 2 0 0 1-2 2h-3v-1.5a2 2 0 1 0-4 0V20H7a2 2 0 0 1-2-2v-3h1.5a2 2 0 1 0 0-4H5V8a2 2 0 0 1 2-2h3V4.5Z" />
    </svg>
  );
}

function WindowCloseGlyph() {
  return (
    <svg viewBox="0 0 10 10" width="8" height="8" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.65" strokeLinecap="round">
      <path d="M2.2 2.2 7.8 7.8M7.8 2.2 2.2 7.8" />
    </svg>
  );
}

function WindowMinGlyph() {
  return (
    <svg viewBox="0 0 10 10" width="8" height="8" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.65" strokeLinecap="round">
      <path d="M2 5h6" />
    </svg>
  );
}

function WindowZoomGlyph() {
  return (
    <svg viewBox="0 0 10 10" width="8" height="8" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.65" strokeLinecap="round">
      <path d="M5 2v6M2 5h6" />
    </svg>
  );
}

function CategoryGlyph({ category }: { category: FileCategory }) {
  switch (category) {
    case "Video":
      return (
        <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <rect x="3" y="5" width="18" height="14" rx="3" />
          <path d="m10 9.5 5 2.5-5 2.5v-5Z" fill="currentColor" stroke="none" />
        </svg>
      );
    case "Music":
      return (
        <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M9 18V6l11-2v12" />
          <circle cx="6.5" cy="18" r="2.5" />
          <circle cx="17.5" cy="16" r="2.5" />
        </svg>
      );
    case "Archive":
      return (
        <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <rect x="4" y="4" width="16" height="16" rx="3" />
          <path d="M12 4v16M10 8h2M12 11h2M10 14h2" />
        </svg>
      );
    case "Program":
      return (
        <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="m12 3 8 4.5v9L12 21l-8-4.5v-9L12 3Z" />
          <path d="M12 12 20 7.5M12 12v9M12 12 4 7.5" />
        </svg>
      );
    case "Document":
      return (
        <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8l-5-5Z" />
          <path d="M14 3v5h5M9 13h6M9 17h4" />
        </svg>
      );
    case "Image":
      return (
        <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <rect x="3" y="4" width="18" height="16" rx="3" />
          <circle cx="8.5" cy="9.5" r="1.5" fill="currentColor" stroke="none" />
          <path d="m21 16-5-5-6 6-2.5-2.5L3 19" />
        </svg>
      );
    default:
      return (
        <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M12 4v11m0 0-4-4m4 4 4-4" />
          <path d="M5 19h14" />
        </svg>
      );
  }
}

/** Smooth Bezier spline wave in Flux signature blue. */
function SpeedWave({ samples }: { samples: number[] }) {
  const width = 220;
  const height = 46;
  const max = Math.max(...samples, 1);
  const hasFlow = samples.some((v) => v > 0);
  const step = width / Math.max(1, samples.length - 1);

  const pts = samples.map((v, idx) => {
    const x = idx * step;
    const y = hasFlow ? height - 6 - (v / max) * (height - 14) : height - 6;
    return [x, y] as const;
  });

  let linePath = `M${pts[0][0].toFixed(1)},${pts[0][1].toFixed(1)}`;
  for (let i = 1; i < pts.length; i++) {
    const [x0, y0] = pts[i - 1];
    const [x1, y1] = pts[i];
    const cx = ((x0 + x1) / 2).toFixed(1);
    linePath += ` C${cx},${y0.toFixed(1)} ${cx},${y1.toFixed(1)} ${x1.toFixed(1)},${y1.toFixed(1)}`;
  }
  const areaPath = `${linePath} L${width},${height} L0,${height} Z`;

  return (
    <svg
      className="sparkline"
      viewBox={`0 0 ${width} ${height}`}
      width="100%"
      height={height}
      preserveAspectRatio="none"
      aria-hidden="true"
    >
      <defs>
        <linearGradient id="flux-wave-fill" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stopColor="#38a3ff" stopOpacity="0.32" />
          <stop offset="100%" stopColor="#0a84ff" stopOpacity="0" />
        </linearGradient>
        <linearGradient id="flux-wave-stroke" x1="0" y1="0" x2="1" y2="0">
          <stop offset="0%" stopColor="#0a84ff" stopOpacity="0.45" />
          <stop offset="55%" stopColor="#38a3ff" stopOpacity="0.95" />
          <stop offset="100%" stopColor="#7cc4ff" stopOpacity="1" />
        </linearGradient>
      </defs>
      {hasFlow && <path d={areaPath} fill="url(#flux-wave-fill)" />}
      <path
        d={linePath}
        fill="none"
        stroke={hasFlow ? "url(#flux-wave-stroke)" : "rgba(255,255,255,0.18)"}
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

// Global download speed limit presets, in bytes/sec (0 = unlimited).
const KB = 1024;
const MB = 1024 * KB;
const SPEED_PRESETS: { label: string; bytes: number }[] = [
  { label: "Unlimited", bytes: 0 },
  { label: "100 KB/s", bytes: 100 * KB },
  { label: "250 KB/s", bytes: 250 * KB },
  { label: "500 KB/s", bytes: 500 * KB },
  { label: "1 MB/s", bytes: 1 * MB },
  { label: "2 MB/s", bytes: 2 * MB },
  { label: "5 MB/s", bytes: 5 * MB },
  { label: "10 MB/s", bytes: 10 * MB },
];
const MAX_SPEED_LIMIT = 1024 * MB;
const SPEED_LIMIT_STORAGE_KEY = "flux.speedLimitBytes";
const SPARKLINE_POINTS = 28;

function formatSpeedLimit(bytes: number): string {
  if (bytes <= 0) return "Unlimited";
  const preset = SPEED_PRESETS.find((p) => p.bytes === bytes);
  if (preset) return preset.label;
  return `${formatBytes(bytes).replace(/\.0 /, " ")}/s`;
}

function categoryOf(fileName: string): FileCategory {
  const ext = fileName.split(".").pop()?.toLowerCase() ?? "";
  if (["mp4", "mkv", "avi", "mov", "webm"].includes(ext)) return "Video";
  if (["mp3", "wav", "flac", "m4a", "ogg"].includes(ext)) return "Music";
  if (["zip", "rar", "7z", "tar", "gz", "xz"].includes(ext)) return "Archive";
  if (["exe", "msi", "dmg", "iso", "apk"].includes(ext)) return "Program";
  if (["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt"].includes(ext))
    return "Document";
  if (["jpg", "jpeg", "png", "gif", "webp", "svg"].includes(ext)) return "Image";
  return "Other";
}

function formatBytes(n: number): string {
  if (!n) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const i = Math.min(units.length - 1, Math.floor(Math.log(n) / Math.log(1024)));
  return `${(n / 1024 ** i).toFixed(i === 0 ? 0 : 1)} ${units[i]}`;
}

function formatEta(item: DownloadItem): string {
  if (item.status !== "active" || item.downloadSpeed <= 0 || !item.totalLength)
    return "—";
  const sec = Math.max(
    0,
    Math.round((item.totalLength - item.completedLength) / item.downloadSpeed),
  );
  if (sec < 60) return `${sec}s left`;
  if (sec < 3600) return `${Math.floor(sec / 60)}m ${sec % 60}s left`;
  return `${Math.floor(sec / 3600)}h ${Math.floor((sec % 3600) / 60)}m left`;
}

function percentOf(item: DownloadItem): number {
  if (item.status === "complete") return 100;
  if (!item.totalLength) return 0;
  return Math.min(100, (item.completedLength / item.totalLength) * 100);
}

// --- Demo data (browser preview only, always labelled as demo) -------------

let demoCounter = 0;
function demoItem(
  uri: string,
  overrides?: Partial<DownloadItem>,
): DownloadItem {
  demoCounter += 1;
  const total = overrides?.totalLength ?? (64 + demoCounter * 41) * MB;
  return {
    gid: `demo-${demoCounter}`,
    status: "active",
    fileName: fileNameFromUri(uri),
    filePath: "",
    uri,
    dir: "Downloads",
    totalLength: total,
    completedLength: Math.floor(total * 0.24),
    downloadSpeed: 3.4 * MB,
    connections: 8,
    demo: true,
    ...overrides,
  };
}

const INITIAL_DEMO: DownloadItem[] = [
  demoItem("https://releases.ubuntu.com/24.04/ubuntu-24.04.2-desktop-amd64.iso", {
    totalLength: 580 * MB,
    completedLength: Math.floor(580 * MB * 0.42),
    downloadSpeed: 4.8 * MB,
  }),
  demoItem("https://cdn.example.com/media/spatial-ui-keynote-4k.mp4", {
    totalLength: 210 * MB,
    completedLength: Math.floor(210 * MB * 0.68),
    downloadSpeed: 2.9 * MB,
  }),
  demoItem("https://cdn.example.com/releases/flux-assets-pack.zip", {
    status: "paused",
    totalLength: 148 * MB,
    completedLength: Math.floor(148 * MB * 0.55),
    downloadSpeed: 0,
    connections: 0,
  }),
  demoItem("https://cdn.example.com/docs/architecture-guide.pdf", {
    status: "complete",
    totalLength: 24 * MB,
    completedLength: 24 * MB,
    downloadSpeed: 0,
    connections: 0,
  }),
];

// --- App --------------------------------------------------------------------

export default function App() {
  const [engine, setEngine] = useState<EngineInfo | null>(null);
  const [items, setItems] = useState<DownloadItem[]>([]);
  const [historyItems, setHistoryItems] = useState<DownloadItem[]>([]);
  const [stat, setStat] = useState<GlobalStat | null>(null);
  const [rpcError, setRpcError] = useState<string | null>(null);
  const [url, setUrl] = useState("");
  const [formError, setFormError] = useState<string | null>(null);
  const [pendingAdd, setPendingAdd] = useState<PendingAdd | null>(null);
  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const [cancelTarget, setCancelTarget] = useState<DownloadItem | null>(null);
  const [closePrompt, setClosePrompt] = useState(false);
  const [speedLimit, setSpeedLimit] = useState<number | null>(null);
  const [limitMenuOpen, setLimitMenuOpen] = useState(false);
  const [customLimit, setCustomLimit] = useState("");
  const [customUnit, setCustomUnit] = useState<"KB" | "MB">("KB");
  const [customError, setCustomError] = useState<string | null>(null);
  const [downloadDir, setDownloadDir] = useState<string>("");
  const [sortByCategory, setSortByCategory] = useState(true);
  const [folderMenuOpen, setFolderMenuOpen] = useState(false);
  const [launchAtStartup, setLaunchAtStartup] = useState(false);
  const [extModalOpen, setExtModalOpen] = useState(false);
  const [extConnected, setExtConnected] = useState(false);
  const [extEverConnected, setExtEverConnected] = useState<boolean>(() => {
    if (typeof window === "undefined") return false;
    return window.localStorage.getItem(EXT_CONNECTED_BEFORE_KEY) === "1";
  });
  const [extHintDismissed, setExtHintDismissed] = useState<boolean>(() => {
    if (typeof window === "undefined") return false;
    return window.localStorage.getItem(EXT_DISMISSED_KEY) === "1";
  });
  const [extPath, setExtPath] = useState<string | null>(null);
  const [extCopied, setExtCopied] = useState<"url" | "path" | null>(null);
  const [notifOpen, setNotifOpen] = useState(false);
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [updatingState, setUpdatingState] = useState<{
    percent: number;
    stage: string;
  } | null>(null);
  const [updateError, setUpdateError] = useState<string | null>(null);
  const [releases, setReleases] = useState<ReleaseNote[]>([BUILTIN_RELEASE]);
  const [seenReleaseTag, setSeenReleaseTag] = useState<string>(() => {
    if (typeof window === "undefined") return "";
    return window.localStorage.getItem(SEEN_RELEASE_KEY) ?? "";
  });
  const [pendingGids, setPendingGids] = useState<Set<string>>(() => new Set());
  const [mood, setMood] = useState<ThemeMood>(() => {
    if (typeof window === "undefined") return "dark";
    return window.localStorage.getItem(THEME_STORAGE_KEY) === "light"
      ? "light"
      : "dark";
  });
  const [speedHistory, setSpeedHistory] = useState<number[]>(() =>
    Array(SPARKLINE_POINTS).fill(0),
  );
  const clientRef = useRef<Aria2Client | null>(null);
  const limitMenuRef = useRef<HTMLDivElement | null>(null);
  const notifMenuRef = useRef<HTMLDivElement | null>(null);
  const folderMenuRef = useRef<HTMLDivElement | null>(null);
  const urlInputRef = useRef<HTMLInputElement | null>(null);
  const limitAppliedForEngineRef = useRef(false);
  const safeButtonRef = useRef<HTMLButtonElement | null>(null);
  const closeSafeButtonRef = useRef<HTMLButtonElement | null>(null);
  const addNowButtonRef = useRef<HTMLButtonElement | null>(null);

  const demo = engine?.mode === "demo";

  useEffect(() => {
    let cancelled = false;
    resolveEngine().then((info) => {
      if (cancelled) return;
      setEngine(info);
      if (info.mode === "demo") {
        setItems(INITIAL_DEMO);
      } else if (info.rpcUrl) {
        clientRef.current = new Aria2Client(info.rpcUrl, info.secret);
      }
    });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    async function load() {
      let saved = 0;
      if (isTauri()) {
        try {
          saved = await invoke<number>("get_speed_limit");
        } catch {
          saved = 0;
        }
      } else {
        const raw = window.localStorage.getItem(SPEED_LIMIT_STORAGE_KEY);
        const parsed = raw ? Number(raw) : 0;
        saved =
          Number.isFinite(parsed) && parsed > 0 && parsed <= MAX_SPEED_LIMIT
            ? Math.floor(parsed)
            : 0;
      }
      if (!cancelled) setSpeedLimit(saved);
    }
    void load();
    return () => {
      cancelled = true;
    };
  }, []);

  const loadHistory = useCallback(async () => {
    if (!isTauri()) return;
    try {
      const list = await invoke<PersistedHistoryItem[]>("get_download_history");
      setHistoryItems(
        list.map((h) => ({
          gid: h.gid,
          status: h.status,
          fileName: h.fileName,
          filePath: h.filePath,
          uri: h.uri,
          dir: h.dir,
          totalLength: h.totalLength,
          completedLength: h.completedLength,
          downloadSpeed: 0,
          connections: 0,
          errorMessage: h.errorMessage || undefined,
        })),
      );
    } catch {
      /* ignore */
    }
  }, []);

  useEffect(() => {
    void loadHistory();
  }, [loadHistory]);

  useEffect(() => {
    if (!isTauri()) return;
    let cancelled = false;
    void invoke<string>("get_download_dir")
      .then((dir) => {
        if (!cancelled) setDownloadDir(dir);
      })
      .catch(() => {});
    void invoke<boolean>("get_sort_by_category")
      .then((enabled) => {
        if (!cancelled) setSortByCategory(enabled);
      })
      .catch(() => {});
    void invoke<boolean>("get_launch_at_startup")
      .then((enabled) => {
        if (!cancelled) setLaunchAtStartup(enabled);
      })
      .catch(() => {});
    void invoke<{ connected: boolean; path: string | null }>(
      "get_extension_status",
    )
      .then((st) => {
        if (!cancelled) {
          setExtConnected(st.connected);
          if (st.connected) {
            setExtEverConnected(true);
            window.localStorage.setItem(EXT_CONNECTED_BEFORE_KEY, "1");
          }
          setExtPath(st.path);
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, []);

  const checkForUpdates = useCallback(async () => {
    setCheckingUpdates(true);
    try {
      const res = await fetch(RELEASES_API_URL, {
        headers: { Accept: "application/vnd.github+json" },
      });
      if (!res.ok) return;
      const raw = (await res.json()) as {
        tag_name?: string;
        name?: string;
        body?: string;
        html_url?: string;
        published_at?: string;
        draft?: boolean;
        assets?: { name?: string; browser_download_url?: string }[];
      }[];
      const parsed: ReleaseNote[] = raw
        .filter((r) => !r.draft && r.tag_name)
        .map((r) => {
          const bodyText = (r.body || "Bug fixes and improvements.").trim();
          const setupAsset = r.assets?.find(
            (a) =>
              a.name &&
              /^flux.*setup\.exe$/i.test(a.name) &&
              a.browser_download_url,
          );
          return {
            tag: r.tag_name!,
            name: r.name || r.tag_name!,
            body: bodyText
              .replace(/\n*<!--[\s\S]*?-->/g, "")
              .replace(/\n*Flux-Setup\.exe\s+SHA256:.*$/im, "")
              .trim(),
            url: r.html_url || RELEASES_PAGE_URL,
            setupUrl: setupAsset?.browser_download_url,
            setupSha256: extractSetupSha256(bodyText),
            date: r.published_at
              ? new Date(r.published_at).toLocaleDateString(undefined, {
                  month: "short",
                  day: "numeric",
                  year: "numeric",
                })
              : "",
          };
        });
      if (parsed.length > 0) {
        setReleases(parsed);
      }
    } catch {
      /* offline or private repo: keep built-in release note */
    } finally {
      setCheckingUpdates(false);
    }
  }, []);

  useEffect(() => {
    void checkForUpdates();
  }, [checkForUpdates]);

  useEffect(() => {
    if (!notifOpen) return;
    function onPointerDown(e: PointerEvent) {
      if (
        notifMenuRef.current &&
        !notifMenuRef.current.contains(e.target as Node)
      ) {
        setNotifOpen(false);
      }
    }
    function onKeyDown(e: KeyboardEvent) {
      if (e.key === "Escape") setNotifOpen(false);
    }
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [notifOpen]);

  useEffect(() => {
    if (!folderMenuOpen) return;
    function onPointerDown(e: PointerEvent) {
      if (
        folderMenuRef.current &&
        !folderMenuRef.current.contains(e.target as Node)
      ) {
        setFolderMenuOpen(false);
      }
    }
    function onKeyDown(e: KeyboardEvent) {
      if (e.key === "Escape") setFolderMenuOpen(false);
    }
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [folderMenuOpen]);

  useEffect(() => {
    if (!engine || engine.mode === "demo" || speedLimit === null) return;
    if (limitAppliedForEngineRef.current) return;
    let cancelled = false;
    void clientRef.current
      ?.setGlobalSpeedLimit(speedLimit)
      .then(() => {
        if (!cancelled) limitAppliedForEngineRef.current = true;
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [engine, speedLimit, stat]);

  useEffect(() => {
    if (!limitMenuOpen) return;
    function onPointerDown(e: PointerEvent) {
      if (
        limitMenuRef.current &&
        !limitMenuRef.current.contains(e.target as Node)
      ) {
        setLimitMenuOpen(false);
      }
    }
    function onKeyDown(e: KeyboardEvent) {
      if (e.key === "Escape") setLimitMenuOpen(false);
    }
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [limitMenuOpen]);

  const promptNewDownload = useCallback(
    async (rawUrl: string) => {
      const value = rawUrl.trim();
      let parsed: URL;
      try {
        parsed = new URL(value);
      } catch {
        setFormError("That link is not valid.");
        return;
      }
      if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
        setFormError("Only direct HTTP or HTTPS links are supported.");
        return;
      }
      setFormError(null);
      let targetDir = downloadDir || "Downloads";
      if (isTauri()) {
        targetDir = await invoke<string>("resolve_download_dir_for_url", {
          url: value,
        }).catch(() => downloadDir || "Downloads");
      }
      setPendingAdd({
        url: value,
        fileName: fileNameFromUri(value),
        targetDir,
      });
    },
    [downloadDir],
  );

  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        urlInputRef.current?.focus();
        urlInputRef.current?.select();
      }
    }
    function onPaste(e: ClipboardEvent) {
      const activeEl = document.activeElement;
      if (
        activeEl &&
        (activeEl.tagName === "INPUT" || activeEl.tagName === "TEXTAREA")
      ) {
        return;
      }
      const text = e.clipboardData?.getData("text")?.trim() ?? "";
      if (/^https?:\/\//i.test(text)) {
        e.preventDefault();
        setUrl(text);
        setFormError(null);
        void promptNewDownload(text);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("paste", onPaste);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("paste", onPaste);
    };
  }, [promptNewDownload]);

  const refresh = useCallback(async () => {
    const client = clientRef.current;
    if (!client) return;
    try {
      const snap = await client.snapshot();
      setItems(snap.items);
      setStat(snap.stat);
      setRpcError(null);
    } catch (e) {
      setRpcError(
        `The download engine is not responding: ${e instanceof Error ? e.message : String(e)}`,
      );
    }
  }, []);

  useEffect(() => {
    if (!engine || engine.mode === "demo") return;
    void refresh();
    const t = setInterval(() => void refresh(), 1000);
    return () => clearInterval(t);
  }, [engine, refresh]);

  useEffect(() => {
    if (!demo) return;
    const t = setInterval(() => {
      setItems((prev) => {
        const activeCount = prev.filter((i) => i.status === "active").length;
        const perItemCap =
          speedLimit && speedLimit > 0 && activeCount > 0
            ? Math.floor(speedLimit / activeCount)
            : Number.POSITIVE_INFINITY;
        return prev.map((it) => {
          if (it.status !== "active") return it;
          const jitter = 0.86 + Math.random() * 0.28;
          const base = 3.8 * MB * jitter;
          const speed = Math.min(base, perItemCap);
          const completed = Math.min(
            it.totalLength,
            it.completedLength + speed,
          );
          return {
            ...it,
            completedLength: completed,
            status: completed >= it.totalLength ? "complete" : "active",
            downloadSpeed: completed >= it.totalLength ? 0 : speed,
          };
        });
      });
    }, 1000);
    return () => clearInterval(t);
  }, [demo, speedLimit]);

  useEffect(() => {
    if (cancelTarget) safeButtonRef.current?.focus();
  }, [cancelTarget]);
  useEffect(() => {
    if (closePrompt) closeSafeButtonRef.current?.focus();
  }, [closePrompt]);
  useEffect(() => {
    if (pendingAdd) addNowButtonRef.current?.focus();
  }, [pendingAdd]);

  // Merge live aria2 items with persisted history so completed downloads
  // remain in the list even after closing and reopening Flux.
  const allItems = useMemo(() => {
    if (demo || historyItems.length === 0) return items;
    const seenGids = new Set(items.map((it) => it.gid));
    const seenPaths = new Set(items.map((it) => it.filePath).filter(Boolean));
    const extras = historyItems.filter(
      (h) => !seenGids.has(h.gid) && (!h.filePath || !seenPaths.has(h.filePath)),
    );
    return [...items, ...extras];
  }, [demo, items, historyItems]);

  const hasActiveDownloads = items.some(
    (i) => i.status === "active" || i.status === "waiting",
  );
  const activeCount = items.filter(
    (i) => i.status === "active" || i.status === "waiting",
  ).length;

  useEffect(() => {
    if (!hasActiveDownloads && closePrompt) {
      setClosePrompt(false);
    }
    if (!isTauri()) return;
    void invoke("set_downloads_active", { active: hasActiveDownloads }).catch(
      () => {},
    );
  }, [hasActiveDownloads, closePrompt]);

  useEffect(() => {
    if (!isTauri()) return;
    const unlisteners: Promise<() => void>[] = [
      listen("flux://close-requested", () => setClosePrompt(true)),
      listen("flux://window-shown", () => {
        void refresh();
        void loadHistory();
      }),
      listen("flux://download-added", () => void refresh()),
      listen("flux://history-updated", () => void loadHistory()),
      listen("flux://extension-connected", () => {
        setExtConnected(true);
        setExtEverConnected(true);
        window.localStorage.setItem(EXT_CONNECTED_BEFORE_KEY, "1");
      }),
      listen<{ percent: number; stage: string }>(
        "flux://update-progress",
        (ev) => {
          setUpdatingState(ev.payload);
        },
      ),
    ];
    return () => {
      for (const p of unlisteners) void p.then((unlisten) => unlisten());
    };
  }, [refresh, loadHistory]);

  const totalSpeed = demo
    ? items
        .filter((i) => i.status === "active")
        .reduce((sum, i) => sum + i.downloadSpeed, 0)
    : (stat?.downloadSpeed ?? 0);

  const totalSpeedRef = useRef(totalSpeed);
  totalSpeedRef.current = totalSpeed;
  useEffect(() => {
    const t = setInterval(() => {
      setSpeedHistory((prev) => [
        ...prev.slice(1),
        Math.max(0, totalSpeedRef.current),
      ]);
    }, 1000);
    return () => clearInterval(t);
  }, []);

  const counts = useMemo(() => {
    const c: Record<Filter, number> = {
      all: allItems.length,
      active: 0,
      paused: 0,
      complete: 0,
      error: 0,
    };
    for (const it of allItems) {
      if (it.status === "active" || it.status === "waiting") c.active += 1;
      else if (it.status === "paused") c.paused += 1;
      else if (it.status === "complete") c.complete += 1;
      else c.error += 1;
    }
    return c;
  }, [allItems]);

  const visible = useMemo(() => {
    return allItems.filter((it) => {
      if (search && !it.fileName.toLowerCase().includes(search.toLowerCase()))
        return false;
      switch (filter) {
        case "active":
          return it.status === "active" || it.status === "waiting";
        case "paused":
          return it.status === "paused";
        case "complete":
          return it.status === "complete";
        case "error":
          return it.status === "error" || it.status === "removed";
        default:
          return true;
      }
    });
  }, [allItems, search, filter]);

  function copyExtText(kind: "url" | "path", text: string) {
    void navigator.clipboard
      .writeText(text)
      .then(() => {
        setExtCopied(kind);
        setTimeout(() => {
          setExtCopied((curr) => (curr === kind ? null : curr));
        }, 1800);
      })
      .catch(() => {});
  }

  async function openBundledExtensionFolder() {
    if (!isTauri()) return;
    try {
      await invoke("open_extension_folder");
    } catch (err) {
      setRpcError(err instanceof Error ? err.message : String(err));
    }
  }

  function dismissExtHint() {
    setExtHintDismissed(true);
    window.localStorage.setItem(EXT_DISMISSED_KEY, "1");
  }

  async function installUpdateNow(rel: ReleaseNote) {
    if (!isTauri() || !rel.setupUrl) {
      openExternalUrl(rel.url);
      return;
    }
    setUpdateError(null);
    setUpdatingState({ percent: 0, stage: "Starting update…" });
    try {
      await invoke("download_and_install_update", {
        url: rel.setupUrl,
        expectedSha256: rel.setupSha256 ?? null,
      });
    } catch (err) {
      setUpdatingState(null);
      setUpdateError(err instanceof Error ? err.message : String(err));
    }
  }

  function openExtModal() {
    setExtModalOpen(true);
    if (isTauri()) {
      void invoke<{ connected: boolean; path: string | null }>(
        "get_extension_status",
      )
        .then((st) => {
          setExtConnected(st.connected);
          setExtPath(st.path);
        })
        .catch(() => {});
    }
  }

  async function toggleLaunchAtStartup() {
    if (!isTauri()) return;
    try {
      const next = await invoke<boolean>("set_launch_at_startup", {
        enabled: !launchAtStartup,
      });
      setLaunchAtStartup(next);
    } catch (err) {
      setRpcError(err instanceof Error ? err.message : String(err));
    }
  }

  function openExternalUrl(target: string) {
    if (isTauri()) {
      void invoke("open_url", { url: target }).catch(() => {});
    } else {
      window.open(target, "_blank", "noopener,noreferrer");
    }
  }

  function toggleNotifications() {
    setNotifOpen((open) => {
      const next = !open;
      if (next && releases[0]?.tag) {
        setSeenReleaseTag(releases[0].tag);
        window.localStorage.setItem(SEEN_RELEASE_KEY, releases[0].tag);
      }
      return next;
    });
  }

  function toggleMood() {
    setMood((prev) => {
      const next: ThemeMood = prev === "dark" ? "light" : "dark";
      window.localStorage.setItem(THEME_STORAGE_KEY, next);
      return next;
    });
  }

  async function handleAdd(e: React.FormEvent) {
    e.preventDefault();
    await promptNewDownload(url);
  }

  async function confirmPendingAdd(paused: boolean) {
    const target = pendingAdd;
    setPendingAdd(null);
    if (!target) return;
    if (demo) {
      setItems((prev) => [
        demoItem(target.url, {
          status: paused ? "paused" : "active",
          downloadSpeed: paused ? 0 : 3.4 * MB,
          connections: paused ? 0 : 8,
        }),
        ...prev,
      ]);
      setUrl("");
      return;
    }
    try {
      await clientRef.current?.addUri(target.url, target.targetDir, paused);
      await clientRef.current?.saveSession().catch(() => {});
      setUrl("");
      await refresh();
    } catch (err) {
      setFormError(
        `Could not add the download: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  async function act(
    fn: (c: Aria2Client) => Promise<unknown>,
    gid?: string,
  ) {
    if (gid) {
      setPendingGids((prev) => {
        if (prev.has(gid)) return prev;
        const next = new Set(prev);
        next.add(gid);
        return next;
      });
    }
    try {
      if (clientRef.current) await fn(clientRef.current);
      setRpcError(null);
      await refresh();
    } catch (err) {
      setRpcError(err instanceof Error ? err.message : String(err));
    } finally {
      if (gid) {
        setPendingGids((prev) => {
          if (!prev.has(gid)) return prev;
          const next = new Set(prev);
          next.delete(gid);
          return next;
        });
      }
    }
  }

  function pauseOrResume(item: DownloadItem) {
    if (pendingGids.has(item.gid)) return;
    if (demo) {
      setItems((prev) =>
        prev.map((it) =>
          it.gid === item.gid
            ? {
                ...it,
                status: it.status === "paused" ? "active" : "paused",
                downloadSpeed: it.status === "paused" ? 3.2 * MB : 0,
                connections: it.status === "paused" ? 8 : 0,
              }
            : it,
        ),
      );
      return;
    }
    void act(
      (c) =>
        item.status === "paused" ? c.unpause(item.gid) : c.pause(item.gid),
      item.gid,
    );
  }

  function confirmCancel() {
    const target = cancelTarget;
    setCancelTarget(null);
    if (!target) return;
    if (demo) {
      setItems((prev) =>
        prev.map((it) =>
          it.gid === target.gid
            ? { ...it, status: "removed", downloadSpeed: 0, connections: 0 }
            : it,
        ),
      );
      return;
    }
    void act((c) => c.remove(target.gid), target.gid);
  }

  function removeFromList(item: DownloadItem) {
    if (pendingGids.has(item.gid)) return;
    if (demo) {
      setItems((prev) => prev.filter((it) => it.gid !== item.gid));
      return;
    }
    setHistoryItems((prev) => prev.filter((it) => it.gid !== item.gid));
    if (isTauri()) {
      void invoke("remove_history_item", { gid: item.gid }).catch(() => {});
    }
    void act(async (c) => {
      await c.removeDownloadResult(item.gid).catch(() => {});
    }, item.gid);
  }

  function retry(item: DownloadItem) {
    if (!item.uri || pendingGids.has(item.gid)) return;
    if (demo) {
      setItems((prev) =>
        prev.map((it) =>
          it.gid === item.gid
            ? { ...it, status: "active", downloadSpeed: 3.2 * MB, connections: 8 }
            : it,
        ),
      );
      return;
    }
    setHistoryItems((prev) => prev.filter((it) => it.gid !== item.gid));
    if (isTauri()) {
      void invoke("remove_history_item", { gid: item.gid }).catch(() => {});
    }
    void act(async (c) => {
      let targetDir: string | undefined;
      if (isTauri()) {
        targetDir = await invoke<string>("resolve_download_dir_for_url", {
          url: item.uri,
        }).catch(() => undefined);
      }
      await c.addUri(item.uri, targetDir, false);
      await c.saveSession().catch(() => {});
      await c.removeDownloadResult(item.gid).catch(() => {});
    }, item.gid);
  }

  async function toggleSortByCategory() {
    if (!isTauri()) {
      setSortByCategory((v) => !v);
      return;
    }
    try {
      const next = await invoke<boolean>("set_sort_by_category", {
        enabled: !sortByCategory,
      });
      setSortByCategory(next);
    } catch (err) {
      setRpcError(err instanceof Error ? err.message : String(err));
    }
  }

  async function openRootDownloadFolder() {
    if (!isTauri() || !downloadDir) return;
    try {
      await invoke("open_folder", { path: downloadDir });
      setFolderMenuOpen(false);
    } catch (err) {
      setRpcError(err instanceof Error ? err.message : String(err));
    }
  }

  async function chooseDownloadFolder() {
    if (!isTauri()) return;
    try {
      const picked = await invoke<string | null>("pick_download_dir");
      if (!picked) return;
      const saved = await invoke<string>("set_download_dir", { dir: picked });
      setDownloadDir(saved);
      if (!demo && clientRef.current) {
        await clientRef.current.setGlobalDownloadDir(saved);
      }
      setRpcError(null);
      setFolderMenuOpen(false);
    } catch (err) {
      setRpcError(
        `Could not change download folder: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  async function openCompletedFile(item: DownloadItem) {
    if (!isTauri() || !item.filePath) return;
    try {
      await invoke("open_file", { path: item.filePath });
    } catch (err) {
      setRpcError(err instanceof Error ? err.message : String(err));
    }
  }

  async function openItemFolder(item: DownloadItem) {
    if (!isTauri()) return;
    const target = item.filePath || item.dir || downloadDir;
    if (!target) return;
    try {
      await invoke("open_folder", { path: target });
    } catch (err) {
      setRpcError(err instanceof Error ? err.message : String(err));
    }
  }

  async function applySpeedLimit(bytes: number, fromPreset = false) {
    const value = Math.max(0, Math.floor(bytes));
    try {
      if (!demo && clientRef.current) {
        await clientRef.current.setGlobalSpeedLimit(value);
      }
      setSpeedLimit(value);
      if (fromPreset) setCustomLimit("");
      if (isTauri()) {
        await invoke("set_speed_limit", { limitBytes: value });
      } else {
        window.localStorage.setItem(SPEED_LIMIT_STORAGE_KEY, String(value));
      }
      setCustomError(null);
      setLimitMenuOpen(false);
    } catch (err) {
      setCustomError(
        `Could not set the speed limit: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  function submitCustomLimit(e: React.FormEvent) {
    e.preventDefault();
    const amount = Number(customLimit.replace(",", "."));
    if (!Number.isFinite(amount) || amount <= 0) {
      setCustomError("Enter a positive number.");
      return;
    }
    const bytes = Math.round(amount * (customUnit === "MB" ? MB : KB));
    if (bytes < KB) {
      setCustomError("The minimum limit is 1 KB/s.");
      return;
    }
    if (bytes > MAX_SPEED_LIMIT) {
      setCustomError("The maximum limit is 1 GB/s. Use Unlimited instead.");
      return;
    }
    void applySpeedLimit(bytes);
  }

  function minimizeToTray() {
    setClosePrompt(false);
    if (isTauri()) void invoke("hide_to_tray").catch(() => {});
  }

  function quitCompletely() {
    setClosePrompt(false);
    if (isTauri()) void invoke("quit_app").catch(() => {});
  }

  function trafficClose() {
    if (isTauri()) {
      void invoke("request_close").catch(() => {});
    } else if (hasActiveDownloads) {
      setClosePrompt(true);
    }
  }
  function trafficMinimize() {
    if (isTauri()) void getCurrentWindow().minimize().catch(() => {});
  }
  function trafficZoom() {
    if (isTauri()) void getCurrentWindow().toggleMaximize().catch(() => {});
  }

  const isSpeedLimited = Boolean(speedLimit && speedLimit > 0);
  const latestRelease = releases[0] ?? BUILTIN_RELEASE;
  const hasNewUpdate = compareSemver(latestRelease.tag, CURRENT_VERSION) > 0;
  const hasUnreadNotif =
    hasNewUpdate ||
    (Boolean(latestRelease.tag) && seenReleaseTag !== latestRelease.tag);
  const currentFilterObj = FILTERS.find((f) => f.key === filter) ?? FILTERS[0];
  const folderShortName = downloadDir
    ? downloadDir.split(/[\\/]/).filter(Boolean).pop() || downloadDir
    : "Downloads";

  return (
    <div className={`app mood-${mood}`}>
      {/* Architectural diffused light orbs behind the frosted glass */}
      <div className="backdrop-orbs" aria-hidden="true">
        <div className="orb orb-1" />
        <div className="orb orb-2" />
        <div className="orb orb-3" />
      </div>

      <div className="shell">
        {/* Inset Floating Smoked-Glass Icon Rail (VisionOS / Pinterest style) */}
        <aside className="rail" data-tauri-drag-region>
          <div className="traffic-lights">
            <button
              type="button"
              className="light light-close"
              title="Close"
              aria-label="Close"
              onClick={trafficClose}
            >
              <WindowCloseGlyph />
            </button>
            <button
              type="button"
              className="light light-minimize"
              title="Minimize"
              aria-label="Minimize"
              onClick={trafficMinimize}
            >
              <WindowMinGlyph />
            </button>
            <button
              type="button"
              className="light light-zoom"
              title="Maximize"
              aria-label="Maximize"
              onClick={trafficZoom}
            >
              <WindowZoomGlyph />
            </button>
          </div>

          <div className="rail-brand" title="Flux Download Manager">
            <svg viewBox="0 0 24 24" width="16" height="16" fill="none" aria-hidden="true">
              <path
                d="M7 5.5h10.5M7 12h7.5M7 5.5v13"
                stroke="#fff"
                strokeWidth="2.4"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
          </div>

          <nav className="rail-nav" aria-label="Filter downloads">
            {FILTERS.map((f) => (
              <button
                key={f.key}
                type="button"
                className={filter === f.key ? "rail-btn active" : "rail-btn"}
                title={`${f.label} (${counts[f.key]})`}
                aria-label={f.label}
                onClick={() => setFilter(f.key)}
              >
                <FilterIcon filter={f.key} />
                {counts[f.key] > 0 && f.key !== "all" && (
                  <span className="rail-badge">{counts[f.key]}</span>
                )}
              </button>
            ))}
          </nav>

          <div className="rail-bottom">
            <button
              type="button"
              className="rail-btn"
              title={
                extConnected
                  ? "Browser Extension: Connected"
                  : "Browser Extension not connected — click to set up"
              }
              aria-label="Browser Extension setup"
              onClick={openExtModal}
            >
              <PuzzleIcon />
              <span
                className={extConnected ? "rail-dot-ok" : "rail-dot-warn"}
                aria-hidden="true"
              />
            </button>
            {isTauri() && (
              <button
                type="button"
                className={launchAtStartup ? "rail-btn active" : "rail-btn"}
                title={
                  launchAtStartup
                    ? "Start in tray with Windows: ON"
                    : "Start in tray with Windows: OFF"
                }
                aria-label="Start in tray with Windows"
                onClick={() => void toggleLaunchAtStartup()}
              >
                <StartupIcon />
              </button>
            )}
            <button
              type="button"
              className="rail-btn"
              title={mood === "dark" ? "Switch to Light mode" : "Switch to Dark mode"}
              aria-label={mood === "dark" ? "Switch to Light mode" : "Switch to Dark mode"}
              onClick={toggleMood}
            >
              {mood === "dark" ? <SunIcon /> : <MoonIcon />}
            </button>
            <div className="folder-menu-wrap" ref={folderMenuRef}>
              <button
                type="button"
                className={folderMenuOpen ? "rail-btn active" : "rail-btn"}
                title={
                  downloadDir
                    ? `Download folder: ${downloadDir}`
                    : `Download folder: ${folderShortName}`
                }
                aria-label="Download folder & sorting settings"
                aria-haspopup="dialog"
                aria-expanded={folderMenuOpen}
                onClick={() => setFolderMenuOpen((open) => !open)}
              >
                <FolderIcon />
              </button>
              {folderMenuOpen && (
                <div
                  className="folder-popover"
                  role="dialog"
                  aria-label="Download folder settings"
                >
                  <div className="limit-title">Download folder</div>
                  <div className="folder-path" title={downloadDir || folderShortName}>
                    {downloadDir || folderShortName}
                  </div>
                  <div className="folder-actions">
                    <button
                      type="button"
                      className="primary folder-action-btn"
                      disabled={!isTauri()}
                      onClick={() => void chooseDownloadFolder()}
                    >
                      Change folder…
                    </button>
                    <button
                      type="button"
                      className="folder-action-btn"
                      disabled={!isTauri() || !downloadDir}
                      onClick={() => void openRootDownloadFolder()}
                    >
                      Open
                    </button>
                  </div>
                  <label className="sort-toggle-row">
                    <div>
                      <div className="sort-title">Sort into subfolders</div>
                      <div className="sort-sub">
                        Video, Compressed, Programs, Music, Documents, Images
                      </div>
                    </div>
                    <input
                      type="checkbox"
                      checked={sortByCategory}
                      onChange={() => void toggleSortByCategory()}
                    />
                    <span className="mini-switch" aria-hidden="true" />
                  </label>
                </div>
              )}
            </div>
          </div>
        </aside>

        {/* Main Workspace Stage */}
        <div className="stage">
          {/* Seamless Top Bar */}
          <header className="topbar" data-tauri-drag-region>
            <div className="topbar-title" data-tauri-drag-region>
              <h1 data-tauri-drag-region>{currentFilterObj.title}</h1>
              <span className="engine-chip" data-tauri-drag-region>
                <span
                  className={
                    engine === null
                      ? "status-dot dot-muted"
                      : demo
                        ? "status-dot dot-blue"
                        : "status-dot dot-sage"
                  }
                  aria-hidden="true"
                />
                {engine === null
                  ? "Connecting"
                  : demo
                    ? "Preview · 8×"
                    : "aria2 · 8×"}
              </span>
            </div>

            <div className="topbar-controls">
              <div className="search-pill">
                <span className="search-icon" aria-hidden="true">
                  <SearchIcon />
                </span>
                <input
                  type="search"
                  placeholder="Search…"
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                  aria-label="Search downloads"
                />
              </div>

              <div className="notif-wrap" ref={notifMenuRef}>
                <button
                  type="button"
                  className="glass-pill notif-btn"
                  title={
                    hasNewUpdate
                      ? `Update available: ${latestRelease.tag}`
                      : "Updates & release notes"
                  }
                  aria-haspopup="dialog"
                  aria-expanded={notifOpen}
                  aria-label="Updates and notifications"
                  onClick={toggleNotifications}
                >
                  <BellIcon />
                  {hasUnreadNotif && <span className="notif-dot" aria-hidden="true" />}
                </button>
                {notifOpen && (
                  <div className="notif-popover" role="dialog" aria-label="Updates and release notes">
                    <div className="notif-head">
                      <div>
                        <div className="notif-title">What&apos;s New</div>
                        <div className="notif-sub">Flux v{CURRENT_VERSION}</div>
                      </div>
                      <button
                        type="button"
                        className="notif-refresh"
                        disabled={checkingUpdates}
                        onClick={() => void checkForUpdates()}
                      >
                        {checkingUpdates ? "Checking…" : "Check updates"}
                      </button>
                    </div>

                    {hasNewUpdate && (
                      <div className="update-card">
                        <div className="update-badge">Update available · {latestRelease.tag}</div>
                        <div className="update-name">{latestRelease.name}</div>
                        {updatingState ? (
                          <div className="update-progress-wrap">
                            <div className="update-progress-label">
                              <span>{updatingState.stage}</span>
                              <span>{updatingState.percent}%</span>
                            </div>
                            <div className="progress update-progress-track">
                              <div
                                className="bar bar-active"
                                style={{ width: `${updatingState.percent}%` }}
                              />
                            </div>
                          </div>
                        ) : (
                          <div className="update-actions">
                            <button
                              type="button"
                              className="primary update-cta"
                              onClick={() => void installUpdateNow(latestRelease)}
                            >
                              {isTauri() && latestRelease.setupUrl
                                ? `Install ${latestRelease.tag}`
                                : `Download ${latestRelease.tag}`}
                            </button>
                            <button
                              type="button"
                              className="notif-refresh"
                              onClick={() => openExternalUrl(latestRelease.url)}
                            >
                              Release page
                            </button>
                          </div>
                        )}
                        {updateError && (
                          <div className="update-err">{updateError}</div>
                        )}
                      </div>
                    )}

                    <div className="release-list">
                      {releases.map((rel) => (
                        <div key={rel.tag} className="release-item">
                          <div className="release-top">
                            <span className="release-tag">{rel.tag}</span>
                            {rel.date && <span className="release-date">{rel.date}</span>}
                          </div>
                          <div className="release-name">{rel.name}</div>
                          <div className="release-body">{rel.body}</div>
                        </div>
                      ))}
                    </div>
                  </div>
                )}
              </div>

              <div className="limit-wrap" ref={limitMenuRef}>
                <button
                  type="button"
                  className={
                    isSpeedLimited
                      ? "glass-pill limit-btn limit-active"
                      : "glass-pill limit-btn"
                  }
                  title="Download speed limit"
                  aria-haspopup="menu"
                  aria-expanded={limitMenuOpen}
                  onClick={() => setLimitMenuOpen((open) => !open)}
                >
                  <GaugeIcon />
                  <span>
                    {speedLimit === null
                      ? "Limit"
                      : speedLimit > 0
                        ? formatSpeedLimit(speedLimit)
                        : "Unlimited"}
                  </span>
                </button>
                {limitMenuOpen && (
                  <div className="limit-popover" role="menu" aria-label="Speed limit">
                    <div className="limit-title">Download speed limit</div>
                    {SPEED_PRESETS.map((preset) => (
                      <button
                        key={preset.label}
                        type="button"
                        role="menuitemradio"
                        aria-checked={speedLimit === preset.bytes}
                        className={
                          speedLimit === preset.bytes
                            ? "limit-option selected"
                            : "limit-option"
                        }
                        onClick={() => void applySpeedLimit(preset.bytes, true)}
                      >
                        <span>{preset.label}</span>
                        {speedLimit === preset.bytes && (
                          <span className="limit-check" aria-hidden="true">
                            ✓
                          </span>
                        )}
                      </button>
                    ))}
                    <form className="limit-custom" onSubmit={submitCustomLimit}>
                      <input
                        type="text"
                        inputMode="decimal"
                        placeholder="Custom"
                        value={customLimit}
                        onChange={(e) => {
                          setCustomLimit(e.target.value);
                          if (customError) setCustomError(null);
                        }}
                        aria-label="Custom speed limit value"
                      />
                      <select
                        value={customUnit}
                        onChange={(e) =>
                          setCustomUnit(e.target.value as "KB" | "MB")
                        }
                        aria-label="Custom speed limit unit"
                      >
                        <option value="KB">KB/s</option>
                        <option value="MB">MB/s</option>
                      </select>
                      <button type="submit" className="primary limit-apply">
                        Apply
                      </button>
                    </form>
                    {customError && (
                      <div className="limit-error">{customError}</div>
                    )}
                    <div className="limit-hint">
                      Applies immediately across all active downloads.
                    </div>
                  </div>
                )}
              </div>
            </div>
          </header>

          {/* Unified Frosted-Glass Telemetry & Quick-Add Hero Strip */}
          <section className="hero-strip">
            <div className="hero-top">
              <div className="hero-speed">
                <span className="eyebrow">Live Throughput</span>
                <div className="hero-speed-row">
                  <span className="speed-num">{formatBytes(totalSpeed)}/s</span>
                  <div className="wave-box">
                    <SpeedWave samples={speedHistory} />
                  </div>
                </div>
              </div>

              <div className="kpi-group">
                <div className="kpi">
                  <span className="kpi-val">{counts.active}</span>
                  <span className="kpi-lbl">Active</span>
                  <span className="kpi-bar kpi-bar-blue" />
                </div>
                <div className="kpi">
                  <span className="kpi-val">{counts.paused}</span>
                  <span className="kpi-lbl">Paused</span>
                  <span className="kpi-bar kpi-bar-muted" />
                </div>
                <div className="kpi">
                  <span className="kpi-val">{counts.complete}</span>
                  <span className="kpi-lbl">Done</span>
                  <span className="kpi-bar kpi-bar-sage" />
                </div>
              </div>
            </div>

            <form className="command-bar" onSubmit={handleAdd}>
              <span className="command-icon" aria-hidden="true">
                <LinkIcon />
              </span>
              <input
                ref={urlInputRef}
                type="text"
                inputMode="url"
                placeholder="Paste a direct download link… (Ctrl+V anywhere)"
                value={url}
                onChange={(e) => {
                  setUrl(e.target.value);
                  if (formError) setFormError(null);
                }}
                aria-label="Download URL"
              />
              {!url && <kbd className="kbd-hint">Ctrl K</kbd>}
              <button type="submit" className="primary add-btn">
                <PlusIcon />
                <span>Download</span>
              </button>
            </form>
            {formError && <div className="form-error">{formError}</div>}
          </section>

          {/* Downloads Glass List */}
          <main className="list-wrap">
            {isTauri() &&
              !extConnected &&
              !extEverConnected &&
              !extHintDismissed && (
                <div className="ext-banner">
                  <div className="ext-banner-left">
                    <span className="ext-banner-dot" aria-hidden="true" />
                    <span>
                      Connect <strong>Chrome / Edge</strong> to catch downloads
                      and web videos automatically.
                    </span>
                  </div>
                  <div className="ext-banner-actions">
                    <button
                      type="button"
                      className="primary ext-banner-cta"
                      onClick={openExtModal}
                    >
                      Set up
                    </button>
                    <button
                      type="button"
                      className="ext-banner-close"
                      title="Dismiss"
                      aria-label="Dismiss browser extension hint"
                      onClick={dismissExtHint}
                    >
                      ×
                    </button>
                  </div>
                </div>
              )}
            {rpcError && !demo && <div className="banner error">{rpcError}</div>}

            <div className="list">
              {visible.length === 0 && (
                <div className="empty">
                  <div className="empty-orb" aria-hidden="true">
                    <CategoryGlyph category="Other" />
                  </div>
                  <div className="empty-title">No downloads here</div>
                  <div className="empty-sub">
                    Paste a direct HTTP/HTTPS link above, or press{" "}
                    <kbd>Ctrl+V</kbd> anywhere.
                  </div>
                </div>
              )}

              {visible.map((item) => {
                const pct = percentOf(item);
                const cat = categoryOf(item.fileName);
                const cancellable =
                  item.status === "active" ||
                  item.status === "waiting" ||
                  item.status === "paused";
                const busy = pendingGids.has(item.gid);

                return (
                  <article
                    key={item.gid}
                    className={`row-card row-${item.status}`}
                  >
                    <div className="row-main">
                      <div className="cat-tile" title={cat}>
                        <CategoryGlyph category={cat} />
                      </div>

                      <div className="file-col">
                        <div className="file-title-row">
                          <span className="file-name" title={item.fileName}>
                            {item.fileName}
                          </span>
                          {item.demo && <span className="demo-tag">Demo</span>}
                        </div>
                        <div className="file-sub">
                          <span className={`st st-${item.status}`}>
                            <span className="st-dot" aria-hidden="true" />
                            {STATUS_LABEL[item.status]}
                          </span>
                          <span className="sep">·</span>
                          <span>
                            {formatBytes(item.completedLength)} /{" "}
                            {item.totalLength ? formatBytes(item.totalLength) : "?"}
                          </span>
                          {item.status === "active" && (
                            <>
                              <span className="sep">·</span>
                              <span>{formatEta(item)}</span>
                              {item.connections > 0 && (
                                <>
                                  <span className="sep">·</span>
                                  <span>{item.connections}×</span>
                                </>
                              )}
                            </>
                          )}
                          {item.status === "error" && item.errorMessage && (
                            <>
                              <span className="sep">·</span>
                              <span className="err-text">{item.errorMessage}</span>
                            </>
                          )}
                        </div>
                      </div>

                      <div className="metric-col">
                        <span className="metric-primary">
                          {item.status === "active"
                            ? `${formatBytes(item.downloadSpeed)}/s`
                            : `${pct.toFixed(0)}%`}
                        </span>
                        <span className="metric-secondary">
                          {item.status === "active"
                            ? `${pct.toFixed(1)}%`
                            : STATUS_LABEL[item.status]}
                        </span>
                      </div>

                      <div className="row-actions">
                        {(item.status === "active" ||
                          item.status === "waiting" ||
                          item.status === "paused") && (
                          <button
                            type="button"
                            className="icon-btn"
                            disabled={busy}
                            title={item.status === "paused" ? "Resume" : "Pause"}
                            aria-label={item.status === "paused" ? "Resume" : "Pause"}
                            onClick={() => pauseOrResume(item)}
                          >
                            {item.status === "paused" ? <PlayIcon /> : <PauseIcon />}
                          </button>
                        )}
                        {isTauri() && item.status === "complete" && item.filePath && (
                          <button
                            type="button"
                            className="icon-btn"
                            title="Open file"
                            aria-label="Open file"
                            onClick={() => void openCompletedFile(item)}
                          >
                            <OpenFileIcon />
                          </button>
                        )}
                        {isTauri() &&
                          item.status === "complete" &&
                          (item.filePath || item.dir) && (
                            <button
                              type="button"
                              className="icon-btn"
                              title="Show in folder"
                              aria-label="Show in folder"
                              onClick={() => void openItemFolder(item)}
                            >
                              <FolderIcon />
                            </button>
                          )}
                        {item.status === "error" && item.uri && (
                          <button
                            type="button"
                            className="icon-btn"
                            disabled={busy}
                            title="Retry"
                            aria-label="Retry"
                            onClick={() => retry(item)}
                          >
                            <RetryIcon />
                          </button>
                        )}
                        {cancellable && (
                          <button
                            type="button"
                            className="icon-btn icon-btn-danger"
                            disabled={busy}
                            title="Cancel download"
                            aria-label="Cancel download"
                            onClick={() => setCancelTarget(item)}
                          >
                            <TrashIcon />
                          </button>
                        )}
                        {(item.status === "complete" ||
                          item.status === "error" ||
                          item.status === "removed") && (
                          <button
                            type="button"
                            className="icon-btn icon-btn-danger"
                            disabled={busy}
                            title="Remove from list"
                            aria-label="Remove from list"
                            onClick={() => removeFromList(item)}
                          >
                            <TrashIcon />
                          </button>
                        )}
                      </div>
                    </div>

                    <div className="progress">
                      <div
                        className={`bar bar-${item.status}`}
                        style={{ width: `${pct}%` }}
                      />
                    </div>
                  </article>
                );
              })}
            </div>
          </main>
        </div>
      </div>

      {pendingAdd && (
        <div
          className="overlay"
          onClick={() => setPendingAdd(null)}
          onKeyDown={(e) => {
            if (e.key === "Escape") setPendingAdd(null);
          }}
        >
          <div
            className="modal add-modal"
            role="dialog"
            aria-modal="true"
            aria-label="New download options"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="add-modal-head">
              <div className="cat-tile">
                <CategoryGlyph category={categoryOf(pendingAdd.fileName)} />
              </div>
              <div className="add-modal-meta">
                <h2>Add download</h2>
                <div className="add-modal-file" title={pendingAdd.fileName}>
                  {pendingAdd.fileName}
                </div>
              </div>
            </div>
            <div className="add-modal-box">
              <div className="add-modal-row">
                <span className="add-modal-lbl">Save to</span>
                <span className="add-modal-val" title={pendingAdd.targetDir}>
                  {pendingAdd.targetDir}
                </span>
              </div>
              <div className="add-modal-row">
                <span className="add-modal-lbl">Link</span>
                <span className="add-modal-val" title={pendingAdd.url}>
                  {pendingAdd.url}
                </span>
              </div>
            </div>
            <div className="modal-actions">
              <button
                ref={addNowButtonRef}
                type="button"
                className="primary"
                onClick={() => void confirmPendingAdd(false)}
              >
                Download Now
              </button>
              <button
                type="button"
                onClick={() => void confirmPendingAdd(true)}
              >
                Download Later
              </button>
            </div>
          </div>
        </div>
      )}

      {extModalOpen && (
        <div
          className="overlay"
          onClick={() => setExtModalOpen(false)}
          onKeyDown={(e) => {
            if (e.key === "Escape") setExtModalOpen(false);
          }}
        >
          <div
            className="modal ext-modal"
            role="dialog"
            aria-modal="true"
            aria-label="Connect Browser Extension"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="ext-head">
              <h2>Connect Browser Extension</h2>
              <span
                className={
                  extConnected ? "ext-status ext-status-ok" : "ext-status"
                }
              >
                <span className="ext-status-dot" aria-hidden="true" />
                {extConnected ? "Connected ✓" : "Waiting for browser"}
              </span>
            </div>
            <p className="ext-lead">
              Works in Chrome, Edge, and Brave — catch downloads, right-click
              links, and download direct web videos in 3 quick steps:
            </p>

            <ol className="ext-steps">
              <li>
                <div className="ext-step-text">
                  <strong>Open Extensions</strong> in your browser and turn on{" "}
                  <strong>Developer mode</strong> (top-right switch).
                </div>
                <button
                  type="button"
                  className="ext-step-btn"
                  onClick={() => copyExtText("url", "chrome://extensions")}
                >
                  {extCopied === "url" ? "Copied ✓" : "Copy chrome://extensions"}
                </button>
              </li>

              <li>
                <div className="ext-step-text">
                  <strong>Open the ready extension folder</strong> — Flux already
                  included it for you (nothing to unzip).
                </div>
                <div className="ext-btn-row">
                  <button
                    type="button"
                    className="primary ext-step-btn"
                    disabled={!isTauri()}
                    onClick={() => void openBundledExtensionFolder()}
                  >
                    Open Extension Folder
                  </button>
                  {extPath && (
                    <button
                      type="button"
                      className="ext-step-btn"
                      onClick={() => copyExtText("path", extPath)}
                    >
                      {extCopied === "path" ? "Path copied ✓" : "Copy path"}
                    </button>
                  )}
                </div>
              </li>

              <li>
                <div className="ext-step-text">
                  <strong>Drag &amp; drop</strong> the highlighted{" "}
                  <code>extension</code> folder straight onto the Chrome
                  extensions page — done!
                </div>
              </li>
            </ol>

            <div className="modal-actions">
              <button
                type="button"
                className="primary"
                onClick={() => setExtModalOpen(false)}
              >
                Done
              </button>
            </div>
          </div>
        </div>
      )}

      {cancelTarget && (
        <div
          className="overlay"
          onClick={() => setCancelTarget(null)}
          onKeyDown={(e) => {
            if (e.key === "Escape") setCancelTarget(null);
          }}
        >
          <div
            className="modal"
            role="alertdialog"
            aria-modal="true"
            aria-label="Confirm cancel download"
            onClick={(e) => e.stopPropagation()}
          >
            <h2>Cancel this download?</h2>
            <p className="modal-file">{cancelTarget.fileName}</p>
            <p className="modal-sub">
              {percentOf(cancelTarget).toFixed(1)}% has been downloaded so far.
              The partial file stays on disk, but the download will be removed
              from the queue.
            </p>
            <div className="modal-actions">
              <button
                ref={safeButtonRef}
                className="primary"
                onClick={() => setCancelTarget(null)}
              >
                No, keep downloading
              </button>
              <button className="danger" onClick={confirmCancel}>
                Yes, cancel it
              </button>
            </div>
          </div>
        </div>
      )}

      {closePrompt && (
        <div
          className="overlay"
          onClick={() => setClosePrompt(false)}
          onKeyDown={(e) => {
            if (e.key === "Escape") setClosePrompt(false);
          }}
        >
          <div
            className="modal"
            role="alertdialog"
            aria-modal="true"
            aria-label="Close Flux while downloading"
            onClick={(e) => e.stopPropagation()}
          >
            <h2>A download is in progress</h2>
            <p className="modal-sub">
              {activeCount > 0
                ? `You have ${activeCount} active or queued download${activeCount === 1 ? "" : "s"}. `
                : ""}
              Minimize to the tray to keep downloading in the background, or
              close completely (downloads stay paused until you press Play next
              time).
            </p>
            <div className="modal-actions modal-actions-stack">
              <button
                ref={closeSafeButtonRef}
                className="primary"
                onClick={minimizeToTray}
              >
                Minimize to tray
              </button>
              <button className="danger" onClick={quitCompletely}>
                Close completely
              </button>
              <button onClick={() => setClosePrompt(false)}>Cancel</button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
