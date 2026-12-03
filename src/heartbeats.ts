import { fromBinary } from "@bufbuild/protobuf";
import { type Heartbeat, HeartbeatSchema } from "./gen/heartbeat_pb";
import { createLogger } from "./log";
import type { Backend, WsMessage } from "./types";

const log = createLogger("heartbeats");

const MAX_ROWS = 20;
const RECONNECT_MS = 2000;

type HeartbeatMessage = Extract<WsMessage, { type: "heartbeat" }>;

/** Local time of day with milliseconds, e.g. 14:03:27.512. */
function formatTime(ms: number): string {
  const d = new Date(ms);
  const pad = (n: number, w = 2) => String(n).padStart(w, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}.${pad(d.getMilliseconds(), 3)}`;
}

function cell(text: string, className?: string): HTMLTableCellElement {
  const td = document.createElement("td");
  td.textContent = text;
  if (className) {
    td.className = className;
  }
  return td;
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

function row(
  msg: HeartbeatMessage,
  hb: Heartbeat | Error,
  receivedAtMs: number,
): HTMLTableRowElement {
  const tr = document.createElement("tr");
  tr.append(cell(formatTime(receivedAtMs)));
  if (hb instanceof Error) {
    const td = cell(`Undecodable packet (${msg.payload.length} bytes): ${hb.message}`, "error");
    td.colSpan = 4;
    tr.append(td);
  } else {
    tr.append(
      cell(hb.serviceName),
      cell(String(hb.serialNumber), "num"),
      cell(String(hb.sequenceNumber), "num"),
      cell(hb.modbusAddr || "not running", "mono"),
    );
  }
  if (msg.multicastError) {
    log.debug("heartbeat with multicast error:", msg.multicastError);
    tr.title = `Multicast send failed: ${msg.multicastError}`;
    tr.classList.add("failed");
  }
  return tr;
}

/**
 * Connects to the service's WebSocket and shows the heartbeats it sends,
 * newest first, with the time the UI received them. Every message is also
 * passed to `onMessage`. Reconnects automatically, e.g. when the service is
 * started after the page.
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
  const body = document.querySelector<HTMLTableSectionElement>("#heartbeats tbody")!;
  const empty = document.getElementById("hb-empty")!;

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
        empty.hidden = true;
        body.prepend(row(msg, hb, receivedAtMs));
        while (body.rows.length > MAX_ROWS) {
          body.deleteRow(-1);
        }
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
