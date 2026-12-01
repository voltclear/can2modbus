/// <reference types="vite/client" />

/** Injected by vite.config.ts from the workspace Cargo.toml. */
declare const __APP_VERSION__: string;
declare const __APP_REPOSITORY__: string;

interface ImportMetaEnv {
  /** Service WebSocket URL for browser dev mode (default ws://127.0.0.1:61149). */
  readonly VITE_HEARTBEAT_WS_URL?: string;
  /** Log level for browser dev mode: error, warning, notice (default), info or debug. */
  readonly VITE_LOG_LEVEL?: string;
}
