import type { LogLevel } from "./log";
import type { AppInfo, Backend, HeartbeatInfo, Status } from "./types";

/** WebSocket of a locally running service (`cargo run`); override with VITE_HEARTBEAT_WS_URL. */
const DEV_HEARTBEAT_WS_URL =
  import.meta.env.VITE_HEARTBEAT_WS_URL ?? "ws://127.0.0.1:61149";

/** True when running inside the Tauri webview (vs. a plain browser). */
export function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** Real backend: calls the Rust commands defined in src-tauri/src/main.rs. */
async function createTauriBackend(): Promise<Backend> {
  const { invoke } = await import("@tauri-apps/api/core");
  const opener = await import("@tauri-apps/plugin-opener");
  return {
    kind: "tauri",
    appInfo: () => invoke<AppInfo>("app_info"),
    getStatus: () => invoke<Status>("get_status"),
    start: () => invoke<Status>("start_bridge"),
    stop: () => invoke<Status>("stop_bridge"),
    openUrl: (url) => opener.openUrl(url),
    heartbeatInfo: () => invoke<HeartbeatInfo>("heartbeat_info"),
    logLevel: () => invoke<LogLevel>("log_level"),
    logMessage: (level, module, message) => invoke("log_message", { level, module, message }),
  };
}

/**
 * Browser-only backend for `npm run dev`: simulates the bridge status so the UI
 * can be developed without building Tauri. Heartbeats are not simulated.
 */
function createMockBackend(): Backend {
  let startedAt: number | null = Date.now();
  let canFramesRx = 0;
  let modbusRequests = 0;
  let lastTick = Date.now();

  const status = (): Status => {
    const now = Date.now();
    if (startedAt !== null) {
      const ticks = Math.floor((now - lastTick) / 50);
      canFramesRx += ticks;
      modbusRequests += Math.floor(ticks / 4);
      lastTick += ticks * 50;
    } else {
      lastTick = now;
    }
    return {
      state: startedAt !== null ? "running" : "stopped",
      uptimeSecs: startedAt !== null ? Math.floor((now - startedAt) / 1000) : 0,
      canConnected: startedAt !== null,
      canError: null,
      canFramesRx,
      canFramesTx: 0,
      // The real address comes from the service's heartbeat (see main.ts).
      modbusAddress: null,
      modbusError: null,
      modbusRequests,
      errors: 0,
      config: {
        canInterface: "can0 (mock)",
        canBitrate: null,
        modbusBind: "unknown (mock)",
      },
    };
  };

  return {
    kind: "mock",
    appInfo: async () => ({
      name: "CAN2Modbus",
      version: __APP_VERSION__,
      repository: __APP_REPOSITORY__,
      gitCommit: "n/a (browser dev mode)",
      buildDate: "n/a (browser dev mode)",
    }),
    getStatus: async () => status(),
    start: async () => {
      if (startedAt === null) {
        startedAt = Date.now();
        lastTick = startedAt;
      }
      return status();
    },
    stop: async () => {
      status();
      startedAt = null;
      return status();
    },
    openUrl: async (url) => {
      window.open(url, "_blank", "noopener");
    },
    // Heartbeats are real even in browser dev mode: they come from the
    // service's WebSocket (start the service with `cargo run`).
    // No backend to forward to: log to the browser console only, at the level
    // from VITE_LOG_LEVEL (default notice).
    logLevel: async () => (import.meta.env.VITE_LOG_LEVEL as LogLevel | undefined) ?? "notice",
    logMessage: null,
    heartbeatInfo: async () => ({
      wsUrl: DEV_HEARTBEAT_WS_URL,
      senderError: null,
      wsError: null,
    }),
  };
}

export async function createBackend(): Promise<Backend> {
  return isTauri() ? createTauriBackend() : createMockBackend();
}
