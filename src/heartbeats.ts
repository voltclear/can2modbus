import { fromBinary } from "@bufbuild/protobuf";
import { HeartbeatSchema } from "./gen/heartbeat_pb";
import type { Backend, WsMessage } from "./types";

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
  if (className) td.className = className;
  return td;
}

function row(msg: HeartbeatMessage, receivedAtMs: number): HTMLTableRowElement {
  const tr = document.createElement("tr");
  tr.append(cell(formatTime(receivedAtMs)));
  try {
    const hb = fromBinary(HeartbeatSchema, new Uint8Array(msg.payload));
    tr.append(
      cell(hb.serviceName),
      cell(String(hb.serialNumber), "num"),
      cell(String(hb.sequenceNumber), "num"),
    );
  } catch (err) {
    const td = cell(`Undecodable packet (${msg.payload.length} bytes): ${err}`, "error");
    td.colSpan = 3;
    tr.append(td);
  }
  if (msg.multicastError) {
    tr.title = `Multicast send failed: ${msg.multicastError}`;
    tr.classList.add("failed");
  }
  return tr;
}

/**
 * Connects to the service's WebSocket and shows the heartbeats it sends,
 * newest first, with the time the UI received them. Reconnects automatically,
 * e.g. when the service is started after the page.
 */
export async function startHeartbeatView(backend: Backend): Promise<void> {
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
  if (!url) {
    connection.textContent = "unavailable";
    return;
  }

  const setConnection = (text: string, ok: boolean) => {
    connection.textContent = text;
    connection.className = ok ? "ok" : "warn";
  };

  const connect = () => {
    setConnection(`connecting to ${url}…`, false);
    const ws = new WebSocket(url);

    ws.onopen = () => setConnection(`connected to ${url}`, true);

    ws.onmessage = (event) => {
      const receivedAtMs = Date.now();
      const msg = JSON.parse(String(event.data)) as WsMessage;
      if (msg.type === "hello") {
        group.textContent = `[${msg.group}]:${msg.port}`;
      } else if (msg.type === "heartbeat") {
        empty.hidden = true;
        body.prepend(row(msg, receivedAtMs));
        while (body.rows.length > MAX_ROWS) body.deleteRow(-1);
      }
    };

    ws.onclose = () => {
      const hint = backend.kind === "mock" ? " (is the service running? `cargo run`)" : "";
      setConnection(`not connected to ${url}${hint}; retrying…`, false);
      setTimeout(connect, RECONNECT_MS);
    };
  };
  connect();
}
