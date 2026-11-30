// Mirrors the serde output of can2modbus-core (camelCase).

export type BridgeState = "running" | "stopped";

export interface BridgeConfig {
  canInterface: string;
  modbusBind: string;
}

export interface Status {
  state: BridgeState;
  uptimeSecs: number;
  canFramesRx: number;
  modbusRequests: number;
  errors: number;
  config: BridgeConfig;
}

export interface AppInfo {
  name: string;
  version: string;
  repository: string;
}

/** Everything the UI needs from a backend; implemented by Tauri and the mock. */
export interface Backend {
  readonly kind: "tauri" | "mock";
  appInfo(): Promise<AppInfo>;
  getStatus(): Promise<Status>;
  start(): Promise<Status>;
  stop(): Promise<Status>;
  openUrl(url: string): Promise<void>;
}
