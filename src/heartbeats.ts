import { fromBinary } from "@bufbuild/protobuf";
import { type Heartbeat, HeartbeatSchema } from "./gen/heartbeat_pb";
import { createLogger } from "./log";
import type { Backend, WsMessage } from "./types";

const log = createLogger("heartbeats");

const RECONNECT_MS = 2000;
/**
 * The service sends a heartbeat every second; after this long without one the
 * latest is shown greyed out, as it may be out of date.
 */
export const HEARTBEAT_STALE_MS = 3000;
/** How often the age of the latest heartbeat is updated. */
const AGE_UPDATE_MS = 500;

type HeartbeatMessage = Extract<WsMessage, { type: "heartbeat" }>;

/** Local time of day with milliseconds, e.g. 14:03:27.512. */
function formatTime(ms: number): string {
  const d = new Date(ms);
  const pad = (n: number, w = 2) => String(n).padStart(w, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}.${pad(d.getMilliseconds(), 3)}`;
}

/** Called with every heartbeat that could be decoded. */
export type HeartbeatListener = (heartbeat: Heartbeat, receivedAtMs: number) => void;

/** Called with every WebSocket message (e.g. the Modbus map), and with `null` when the connection is lost. */
export type MessageListener = (msg: WsMessage | null) => void;

function decode(msg: HeartbeatMessage): Heartbeat | Error {
  try {
    return fromBinary(HeartbeatSchema, new Uint8Array(msg.payload));
  } catch (err) {
    return err instanceof Error ? err : new Error(String(err));
  }
}

/** `modbus_addr` while the server listens, else the configured `modbus_bind`. */
function modbusText(hb: Heartbeat): string {
  if (hb.modbusAddr) {
    return `${hb.modbusAddr} (listening)`;
  }
  if (hb.modbusBind) {
    return `${hb.modbusBind} (not running)`;
  }
  return "not running";
}

/** The latest heartbeat, shown as a list of its fields. */
class LatestHeartbeat {
  private readonly list = document.getElementById("hb-latest")!;
  private readonly empty = document.getElementById("hb-empty")!;
  private readonly received = document.getElementById("hb-received")!;
  private receivedAtMs: number | null = null;

  constructor() {
    setInterval(() => this.updateAge(), AGE_UPDATE_MS);
  }

  show(msg: HeartbeatMessage, hb: Heartbeat | Error, receivedAtMs: number): void {
    this.receivedAtMs = receivedAtMs;
    const set = (id: string, text: string) => {
      document.getElementById(id)!.textContent = text;
    };
    if (hb instanceof Error) {
      set("hb-service", `undecodable packet (${msg.payload.length} bytes): ${hb.message}`);
      for (const id of ["hb-sequence", "hb-can", "hb-modbus", "hb-dbc"]) {
        set(id, "—");
      }
    } else {
      set("hb-service", `${hb.serviceName}, serial ${hb.serialNumber}`);
      set("hb-sequence", String(hb.sequenceNumber));
      set("hb-can", hb.canInterface || "—");
      set("hb-modbus", modbusText(hb));
      set("hb-dbc", hb.dbc || "none (no Modbus map)");
    }
    const failed = msg.multicastError !== null || hb instanceof Error;
    this.list.classList.toggle("failed", failed);
    this.list.title = msg.multicastError ? `Multicast send failed: ${msg.multicastError}` : "";
    if (msg.multicastError) {
      log.debug("heartbeat with multicast error:", msg.multicastError);
    }
    this.list.hidden = false;
    this.empty.hidden = true;
    this.updateAge();
  }

  /** Greys the heartbeat out once it is older than `HEARTBEAT_STALE_MS`. */
  private updateAge(): void {
    if (this.receivedAtMs === null) {
      return;
    }
    const age = Date.now() - this.receivedAtMs;
    const stale = age > HEARTBEAT_STALE_MS;
    this.list.classList.toggle("stale", stale);
    const time = formatTime(this.receivedAtMs);
    this.received.textContent = stale
      ? `${time} (none since, ${Math.round(age / 1000)} s ago)`
      : time;
  }
}

/**
 * Connects to the service's WebSocket and shows the latest heartbeat it sent,
 * with the time the UI received it, greyed out when no heartbeat has come for
 * a while. Every message is also passed to `onMessage`. Reconnects
 * automatically, e.g. when the service is started after the page.
 */
export async function startHeartbeatView(
  backend: Backend,
  onHeartbeat?: HeartbeatListener,
  onMessage?: MessageListener,
): Promise<void> {
  const info = await backend.heartbeatInfo();
  const group = document.getElementById("hb-group")!;
  const connection = document.getElementById("hb-connection")!;
  const errorEl = document.getElementById("hb-error")!;
  const latest = new LatestHeartbeat();

  const problems = [
    info.senderError && `Sending heartbeats failed: ${info.senderError}`,
    info.wsError && `Heartbeat WebSocket failed: ${info.wsError}`,
  ].filter(Boolean);
  errorEl.textContent = problems.join(" — ");
  errorEl.hidden = problems.length === 0;

  const url = info.wsUrl;
  for (const problem of problems) {
    log.error(problem);
  }
  if (!url) {
    log.error("no heartbeat WebSocket available");
    connection.textContent = "unavailable";
    return;
  }

  const setConnection = (text: string, ok: boolean) => {
    connection.textContent = text;
    connection.className = ok ? "ok" : "warn";
  };

  // Log a lost/unavailable connection once, not on every retry.
  let connected = false;
  let warned = false;

  const connect = () => {
    setConnection(`connecting to ${url}…`, false);
    log.debug(`connecting to ${url}`);
    const ws = new WebSocket(url);

    ws.onopen = () => {
      connected = true;
      warned = false;
      log.info(`connected to ${url}`);
      setConnection(`connected to ${url}`, true);
    };

    ws.onmessage = (event) => {
      const receivedAtMs = Date.now();
      const msg = JSON.parse(String(event.data)) as WsMessage;
      if (onMessage) {
        onMessage(msg);
      }
      if (msg.type === "hello") {
        group.textContent = `[${msg.group}]:${msg.port}`;
      } else if (msg.type === "heartbeat") {
        log.debug(`heartbeat received (${msg.payload.length} bytes)`);
        const hb = decode(msg);
        if (hb instanceof Error) {
          log.warning(`undecodable heartbeat (${msg.payload.length} bytes):`, hb);
        } else if (onHeartbeat) {
          onHeartbeat(hb, receivedAtMs);
        }
        latest.show(msg, hb, receivedAtMs);
      }
    };

    ws.onclose = () => {
      if (onMessage) {
        onMessage(null);
      }
      if (connected) {
        log.warning(`lost connection to ${url}; retrying`);
      } else if (!warned) {
        log.warning(`cannot connect to ${url}; retrying every ${RECONNECT_MS / 1000} s`);
      }
      connected = false;
      warned = true;
      const hint = backend.kind === "mock" ? " (is the service running? `cargo run`)" : "";
      setConnection(`not connected to ${url}${hint}; retrying…`, false);
      setTimeout(connect, RECONNECT_MS);
    };
  };
  connect();
}
