// Mirrors the serde output of can2modbus-core (camelCase).

import type { LogLevel } from "./log";

export type BridgeState = "running" | "stopped";

export interface BridgeConfig {
  /** `can0`, `slcan`, `slcan:<port>` or `sim`. */
  canInterface: string;
  /** SLCAN bitrate in bit/s; `null` for the default (500000). */
  canBitrate: number | null;
  /** Modbus server address, e.g. `127.0.0.1:512` (0.0.0.0 = all network interfaces). */
  modbusBind: string;
}

export interface Status {
  state: BridgeState;
  uptimeSecs: number;
  /** The CAN interface is open. */
  canConnected: boolean;
  /** Why the CAN interface is down, if it is. */
  canError: string | null;
  canFramesRx: number;
  /** Address the Modbus server is listening on, while it is. */
  modbusAddress: string | null;
  /** Why the Modbus server could not start, if it didn't. */
  modbusError: string | null;
  modbusRequests: number;
  errors: number;
  config: BridgeConfig;
}

export interface AppInfo {
  name: string;
  version: string;
  repository: string;
  gitCommit: string;
  buildDate: string;
}

/** Everything the UI needs from a backend; implemented by Tauri and the mock. */
export interface Backend {
  readonly kind: "tauri" | "mock";
  appInfo(): Promise<AppInfo>;
  getStatus(): Promise<Status>;
  start(): Promise<Status>;
  stop(): Promise<Status>;
  openUrl(url: string): Promise<void>;
  heartbeatInfo(): Promise<HeartbeatInfo>;
  /** Log level the backend was started with. */
  logLevel(): Promise<LogLevel>;
  /** Forwards a frontend log message to the backend's log; `null` if there is none. */
  readonly logMessage: ((level: LogLevel, module: string, message: string) => Promise<void>) | null;
}

/** Heartbeat sender / WebSocket state from the backend. */
export interface HeartbeatInfo {
  /** WebSocket URL that delivers the service's heartbeats (see ws.rs). */
  wsUrl: string | null;
  senderError: string | null;
  wsError: string | null;
}

/** JSON messages sent by the service's WebSocket (crates/can2modbus-core/src/ws.rs). */
export type WsMessage =
  | { type: "hello"; group: string; port: number }
  | {
      type: "heartbeat";
      sentAtMs: number;
      /** Protobuf-encoded can2modbus.v1.Heartbeat, exactly as multicast. */
      payload: number[];
      /** Set if the multicast send failed. */
      multicastError: string | null;
    };
