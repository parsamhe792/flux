// Minimal aria2 JSON-RPC client for Flux.
//
// The engine (aria2c) is launched by the Rust side as a sidecar and only
// listens on 127.0.0.1 with a per-launch secret. In a plain browser (no
// Tauri), point VITE_ARIA2_RPC_URL / VITE_ARIA2_SECRET at an aria2c you
// started manually; otherwise the UI falls back to a clearly labelled
// demo mode and never pretends those downloads are real.

import { invoke } from "@tauri-apps/api/core";

export type DownloadStatus =
  | "active"
  | "waiting"
  | "paused"
  | "complete"
  | "error"
  | "removed";

export interface DownloadItem {
  gid: string;
  status: DownloadStatus;
  fileName: string;
  filePath: string;
  uri: string;
  dir: string;
  totalLength: number;
  completedLength: number;
  downloadSpeed: number; // bytes/sec
  connections: number;
  errorMessage?: string;
  demo?: boolean;
}

export interface GlobalStat {
  downloadSpeed: number;
  numActive: number;
  numWaiting: number;
  numStopped: number;
}

export interface EngineInfo {
  mode: "tauri" | "env" | "demo";
  rpcUrl: string | null;
  secret: string | null;
  /** Why the real engine is unavailable, if it is. */
  error?: string;
}

interface RpcInfoFromRust {
  rpc_url: string;
  secret: string;
  error: string | null;
}

const TELL_KEYS = [
  "gid",
  "status",
  "totalLength",
  "completedLength",
  "downloadSpeed",
  "connections",
  "dir",
  "errorMessage",
  "files",
];

/** Segmented-download options sent with every addUri (the IDM-style part). */
export const SEGMENT_OPTIONS: Record<string, string> = {
  split: "8",
  "max-connection-per-server": "8",
  "min-split-size": "1M",
  continue: "true",
  // The engine is launched with --pause=true so downloads restored from a
  // previous session stay stopped until the user presses Resume. A download
  // the user adds right now must start immediately, hence pause=false here.
  pause: "false",
};

export function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export async function resolveEngine(): Promise<EngineInfo> {
  const envUrl = import.meta.env.VITE_ARIA2_RPC_URL as string | undefined;
  if (envUrl) {
    return {
      mode: "env",
      rpcUrl: envUrl,
      secret: (import.meta.env.VITE_ARIA2_SECRET as string | undefined) ?? null,
    };
  }

  if (isTauri()) {
    try {
      const info = await invoke<RpcInfoFromRust>("get_aria2_rpc");
      if (info.error) {
        return { mode: "demo", rpcUrl: null, secret: null, error: info.error };
      }
      return { mode: "tauri", rpcUrl: info.rpc_url, secret: info.secret };
    } catch (e) {
      return {
        mode: "demo",
        rpcUrl: null,
        secret: null,
        error: `Could not reach the native side of the app: ${String(e)}`,
      };
    }
  }

  return { mode: "demo", rpcUrl: null, secret: null };
}

interface Aria2File {
  path: string;
  uris?: { uri: string; status: string }[];
}

interface Aria2Status {
  gid: string;
  status: DownloadStatus;
  totalLength: string;
  completedLength: string;
  downloadSpeed: string;
  connections: string;
  dir: string;
  errorMessage?: string;
  files?: Aria2File[];
}

function baseName(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : path;
}

function sanitizeFileName(name: string): string {
  // Replace characters forbidden in Windows filenames and trim trailing dots/spaces.
  const cleaned = name
    .replace(/[<>:"/\\|?*\x00-\x1f]/g, "_")
    .replace(/[. ]+$/g, "")
    .trim();
  return cleaned || "download";
}

export function fileNameFromUri(uri: string): string {
  try {
    const url = new URL(uri);
    const last = url.pathname.split("/").filter(Boolean).pop();
    if (last) return sanitizeFileName(decodeURIComponent(last));
  } catch {
    /* fall through */
  }
  return "download";
}

function toItem(s: Aria2Status): DownloadItem {
  const file = s.files?.[0];
  const uri = file?.uris?.[0]?.uri ?? "";
  const filePath = file?.path ?? "";
  const pathName = filePath ? baseName(filePath) : "";
  return {
    gid: s.gid,
    status: s.status,
    fileName: pathName || (uri ? fileNameFromUri(uri) : "download"),
    filePath,
    uri,
    dir: s.dir ?? "",
    totalLength: Number(s.totalLength) || 0,
    completedLength: Number(s.completedLength) || 0,
    downloadSpeed: Number(s.downloadSpeed) || 0,
    connections: Number(s.connections) || 0,
    errorMessage: s.errorMessage || undefined,
  };
}

export class Aria2Client {
  private idCounter = 0;

  constructor(
    private readonly rpcUrl: string,
    private readonly secret: string | null,
  ) {}

  private withToken(params: unknown[]): unknown[] {
    return this.secret ? [`token:${this.secret}`, ...params] : params;
  }

  async call<T>(method: string, params: unknown[] = []): Promise<T> {
    const res = await fetch(this.rpcUrl, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        jsonrpc: "2.0",
        id: `flux-${++this.idCounter}`,
        method,
        params: this.withToken(params),
      }),
    });
    if (!res.ok) {
      throw new Error(`aria2 RPC HTTP ${res.status}`);
    }
    const body = (await res.json()) as {
      result?: T;
      error?: { code: number; message: string };
    };
    if (body.error) {
      throw new Error(body.error.message || `aria2 error ${body.error.code}`);
    }
    return body.result as T;
  }

  /** One HTTP round-trip for the whole status snapshot. */
  async snapshot(): Promise<{ items: DownloadItem[]; stat: GlobalStat }> {
    const calls = [
      { methodName: "aria2.tellActive", params: this.withToken([TELL_KEYS]) },
      {
        methodName: "aria2.tellWaiting",
        params: this.withToken([0, 100, TELL_KEYS]),
      },
      {
        methodName: "aria2.tellStopped",
        // Negative offset (-1) returns newest stopped downloads first.
        params: this.withToken([-1, 100, TELL_KEYS]),
      },
      { methodName: "aria2.getGlobalStat", params: this.withToken([]) },
    ];
    // system.multicall itself takes no token; each sub-call carries its own.
    const res = await fetch(this.rpcUrl, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        jsonrpc: "2.0",
        id: `flux-${++this.idCounter}`,
        method: "system.multicall",
        params: [calls],
      }),
    });
    if (!res.ok) throw new Error(`aria2 RPC HTTP ${res.status}`);
    const body = (await res.json()) as {
      result?: unknown[];
      error?: { message: string };
    };
    if (body.error) throw new Error(body.error.message);
    const results = (body.result ?? []).map((entry) => {
      // Each multicall entry is either [result] or a fault object.
      if (Array.isArray(entry)) return entry[0];
      const fault = entry as { faultString?: string };
      throw new Error(fault.faultString ?? "aria2 multicall fault");
    });
    const [active, waiting, stopped, stat] = results as [
      Aria2Status[],
      Aria2Status[],
      Aria2Status[],
      Record<string, string>,
    ];
    const items = [...active, ...waiting, ...stopped].map(toItem);
    return {
      items,
      stat: {
        downloadSpeed: Number(stat.downloadSpeed) || 0,
        numActive: Number(stat.numActive) || 0,
        numWaiting: Number(stat.numWaiting) || 0,
        numStopped: Number(stat.numStopped) || 0,
      },
    };
  }

  addUri(uri: string, dir?: string, paused = false): Promise<string> {
    const options: Record<string, string> = {
      ...SEGMENT_OPTIONS,
      pause: paused ? "true" : "false",
    };
    if (dir && dir.trim()) {
      options.dir = dir.trim();
    }
    const name = fileNameFromUri(uri);
    // Only pin the output name when the URL clearly carries one; otherwise
    // let aria2 honour the server's Content-Disposition filename.
    if (/\.[A-Za-z0-9]{1,10}$/.test(name)) {
      options.out = name;
    }
    return this.call<string>("aria2.addUri", [[uri], options]);
  }

  /** Immediately flush aria2.session to disk so queued/paused items persist. */
  saveSession(): Promise<string> {
    return this.call<string>("aria2.saveSession");
  }

  /**
   * Set the global download speed limit in bytes/sec (0 = unlimited).
   * aria2.changeGlobalOption retunes running downloads immediately, so
   * changing the limit mid-download takes effect without a restart.
   */
  setGlobalSpeedLimit(bytesPerSec: number): Promise<string> {
    return this.call<string>("aria2.changeGlobalOption", [
      { "max-overall-download-limit": String(Math.max(0, Math.floor(bytesPerSec))) },
    ]);
  }

  /** Update default download directory for subsequent downloads. */
  setGlobalDownloadDir(dir: string): Promise<string> {
    return this.call<string>("aria2.changeGlobalOption", [{ dir }]);
  }

  pause(gid: string): Promise<string> {
    return this.call<string>("aria2.pause", [gid]);
  }

  unpause(gid: string): Promise<string> {
    return this.call<string>("aria2.unpause", [gid]);
  }

  /** Cancel an active/waiting/paused download (file stays on disk). */
  remove(gid: string): Promise<string> {
    return this.call<string>("aria2.remove", [gid]);
  }

  /** Forget a completed/error/removed download from the list. */
  removeDownloadResult(gid: string): Promise<string> {
    return this.call<string>("aria2.removeDownloadResult", [gid]);
  }
}
