// Mirrors the serde output of can2modbus-core (camelCase).

import type { LogLevel } from "./log";

export type BridgeState = "running" | "stopped";

export interface BridgeConfig {
  /** `can0`, `slcan`, `slcan:<port>`, or a simulator: `sim`, `bms-sim`, `inv-sim`. */
  canInterface: string;
  /** SLCAN bitrate in bit/s; `null` for the default (500000). */
  canBitrate: number | null;
  /** Modbus server address, e.g. `0.0.0.0:502` (all network interfaces) or `127.0.0.1:502`. */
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
  /** CAN frames sent (from Modbus writes). */
  canFramesTx: number;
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
  | { type: "hello"; group: string; port: number; modbusMap: ModbusMap }
  | {
      type: "heartbeat";
      sentAtMs: number;
      /** Protobuf-encoded can2modbus.v1.Heartbeat, exactly as multicast. */
      payload: number[];
      /** Set if the multicast send failed. */
      multicastError: string | null;
    }
  | {
      type: "modbusLive";
      canFramesRx: number;
      canFramesTx: number;
      /** Same order as `ModbusMap.points`. */
      points: PointLive[];
    };

/** Modbus table; coils and holding registers are writable. */
export type ModbusTable = "COIL" | "INPUT_STATUS" | "HOLDING_REGISTER" | "INPUT_REGISTER";

/** One mapped DBC signal (crates/can2modbus-core/src/modbus_map/mod.rs, `Point`). */
export interface MapPoint {
  table: ModbusTable;
  /** First address, 0-based. */
  address: number;
  dataType: "bool" | "u16" | "i16" | "u32" | "i32" | "f32";
  wordOrder: "high_first" | "low_first";
  /** Register = physical value × scale; `null` = raw CAN value. */
  scale: number | null;
  /** `Source.Signal`. */
  name: string;
  source: string;
  message: string;
  signalName: string;
  canId: number;
  extended: boolean;
  dbcFile: string;
  mapFile: string;
  line: number;
  unit: string;
  description: string;
  factor: number;
  offset: number;
  min: number;
  max: number;
  rawMin: number;
  rawMax: number;
  /** DBC `GenMsgCycleTime`; 0 if not set. */
  cycleTimeMs: number;
  /** Multiplexor value, if the signal is multiplexed. */
  multiplexed: number | null;
  values: [number, string][];
}

export interface ModbusMap {
  points: MapPoint[];
  txMessages: { name: string; canId: number; extended: boolean; cycleTimeMs: number }[];
}

/** Live statistics of a point. */
export interface PointLive {
  /** Received CAN frames that updated it. */
  rx: number;
  /** CAN frames sent with it. */
  tx: number;
  /** Modbus client writes. */
  writes: number;
  /** Current value without the unit. */
  value: string | null;
  /** What set the value last. */
  updatedBy: "can" | "modbus" | null;
  words: number[];
  rxAgeMs: number | null;
}
