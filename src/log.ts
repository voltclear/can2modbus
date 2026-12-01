/**
 * Frontend logging with the same levels and line format as the Rust side:
 *
 *   2026-12-01 15:52:09.104+10:00 INFO    [web:heartbeats] connected to ws://…
 *
 * Lines always go to the browser/webview console. In the desktop app they are
 * also forwarded to Rust (`log_message` command), which writes them to the
 * app's console and log file as `[web:<module>]`. Messages below the level the
 * app was started with are dropped.
 */

export type LogLevel = "error" | "warning" | "notice" | "info" | "debug";

const RANK: Record<LogLevel, number> = { error: 0, warning: 1, notice: 2, info: 3, debug: 4 };

type Sink = (level: LogLevel, module: string, message: string) => Promise<void>;

let threshold: LogLevel = "notice";
let sink: Sink | null = null;

/** Sets the level and, in the desktop app, where to forward messages. */
export function configureLogging(level: LogLevel, forward: Sink | null): void {
  threshold = level;
  sink = forward;
}

function timestamp(d = new Date()): string {
  const pad = (n: number, w = 2) => String(Math.abs(n)).padStart(w, "0");
  const off = -d.getTimezoneOffset();
  const tz = `${off >= 0 ? "+" : "-"}${pad(Math.trunc(off / 60))}:${pad(off % 60)}`;
  return (
    `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ` +
    `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}.${pad(d.getMilliseconds(), 3)}${tz}`
  );
}

function stringify(part: unknown): string {
  if (typeof part === "string") {
    return part;
  }
  if (part instanceof Error) {
    return part.stack ?? `${part.name}: ${part.message}`;
  }
  try {
    return JSON.stringify(part);
  } catch {
    return String(part);
  }
}

function write(level: LogLevel, module: string, parts: unknown[]): void {
  if (RANK[level] > RANK[threshold]) {
    return;
  }
  const message = parts.map(stringify).join(" ");
  const line = `${timestamp()} ${level.toUpperCase().padEnd(7)} [web:${module}] ${message}`;
  const out =
    level === "error" ? console.error
    : level === "warning" ? console.warn
    : level === "debug" ? console.debug
    : console.info;
  out(line);
  // Never log failures of the forwarder itself, to avoid loops.
  sink?.(level, module, message).catch(() => {});
}

export interface Logger {
  error(...parts: unknown[]): void;
  warning(...parts: unknown[]): void;
  notice(...parts: unknown[]): void;
  info(...parts: unknown[]): void;
  debug(...parts: unknown[]): void;
}

/** Logger for one frontend module; lines are tagged `[web:<module>]`. */
export function createLogger(module: string): Logger {
  return {
    error: (...p) => write("error", module, p),
    warning: (...p) => write("warning", module, p),
    notice: (...p) => write("notice", module, p),
    info: (...p) => write("info", module, p),
    debug: (...p) => write("debug", module, p),
  };
}

/** Logs uncaught errors and unhandled promise rejections as `[web:window]`. */
export function logUncaughtErrors(): void {
  const log = createLogger("window");
  window.addEventListener("error", (e) => log.error("uncaught error:", e.error ?? e.message));
  window.addEventListener("unhandledrejection", (e) => log.error("unhandled rejection:", e.reason));
}
