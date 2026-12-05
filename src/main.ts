import "./styles.css";
import { createBackend } from "./backend";
import { HEARTBEAT_STALE_MS, startHeartbeatView } from "./heartbeats";
import { configureLogging, createLogger, logUncaughtErrors } from "./log";
import { ModbusMapView } from "./modbusmap";
import type { Status } from "./types";

const POLL_MS = 500;
const log = createLogger("main");

/** Where the Modbus server is, as far as the UI knows. */
interface ModbusInfo {
  /** Listening address, e.g. `0.0.0.0:1502`; `null` if not listening or unknown. */
  address: string | null;
  error: string | null;
  /** Shown instead of "stopped" when the state is unknown. */
  unknown: string | null;
}

/**
 * In browser dev mode the status comes from the mock backend, which can't
 * know the real service's CAN interface and Modbus address, so they are taken
 * from the service's latest heartbeat (`modbus_addr` is empty while the
 * server isn't running).
 */
let modbusFromHeartbeat = false;
let lastHeartbeat: {
  modbusAddr: string;
  modbusBind: string;
  canInterface: string;
  receivedAtMs: number;
} | null = null;

/** The latest heartbeat, if it isn't too old to trust. */
function freshHeartbeat(): typeof lastHeartbeat {
  if (lastHeartbeat === null || Date.now() - lastHeartbeat.receivedAtMs > HEARTBEAT_STALE_MS) {
    return null;
  }
  return lastHeartbeat;
}

function modbusInfo(status: Status): ModbusInfo {
  if (!modbusFromHeartbeat) {
    return { address: status.modbusAddress, error: status.modbusError, unknown: null };
  }
  const heartbeat = freshHeartbeat();
  if (heartbeat === null) {
    return { address: null, error: null, unknown: "unknown: no heartbeat from the service" };
  }
  return { address: heartbeat.modbusAddr || null, error: null, unknown: null };
}

const $ = <T extends HTMLElement = HTMLElement>(id: string) =>
  document.getElementById(id) as T;

function formatUptime(total: number): string {
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${h}:${pad(m)}:${pad(s)}`;
}

function canLinkText(status: Status): string {
  if (status.canConnected) {
    const bitrate = status.config.canBitrate;
    return bitrate === null ? "connected" : `connected, ${bitrate / 1000} kbit/s`;
  }
  if (status.canError !== null) {
    return `down: ${status.canError}`;
  }
  return "down";
}

/** Splits `host:port` / `[v6]:port`. */
function splitAddress(address: string): { host: string; port: string } {
  const colon = address.lastIndexOf(":");
  return { host: address.slice(0, colon).replace(/^\[|\]$/g, ""), port: address.slice(colon + 1) };
}

function modbusStateText(modbus: ModbusInfo): string {
  if (modbus.address !== null) {
    const { host } = splitAddress(modbus.address);
    const everywhere = host === "0.0.0.0" || host === "::";
    return everywhere ? "listening on all network interfaces" : "listening";
  }
  if (modbus.error !== null) {
    return `not running: ${modbus.error}`;
  }
  return modbus.unknown ?? "stopped";
}

/** Tells the user where a Modbus client should connect. */
function modbusHintText(modbus: ModbusInfo): string {
  if (modbus.address === null) {
    return "";
  }
  const { host, port } = splitAddress(modbus.address);
  const target =
    host === "0.0.0.0" || host === "::" ? "this computer's IP address" : host;
  return (
    `Connect a Modbus TCP client to ${target}, port ${port}. ` +
    "Input registers 0–1 (30001–30002, function 04) hold the heartbeat sequence number " +
    "(32-bit, high word first). The Modbus map tab lists the CAN signals in the other registers."
  );
}

function render(status: Status): void {
  const running = status.state === "running";
  const badge = $("state");
  badge.textContent = running ? "Running" : "Stopped";
  badge.className = `badge ${running ? "ok" : "off"}`;
  $("uptime").textContent = formatUptime(status.uptimeSecs);
  $("can-rx").textContent = status.canFramesRx.toLocaleString();
  $("modbus").textContent = status.modbusRequests.toLocaleString();
  $("errors").textContent = status.errors.toLocaleString();
  const heartbeat = modbusFromHeartbeat ? freshHeartbeat() : null;
  $("can-if").textContent = modbusFromHeartbeat
    ? (heartbeat?.canInterface ?? "—")
    : status.config.canInterface;
  $("can-link").textContent = canLinkText(status);
  const modbus = modbusInfo(status);
  $("modbus-bind").textContent =
    modbus.address ??
    (modbusFromHeartbeat ? heartbeat?.modbusBind || "—" : status.config.modbusBind);
  $("modbus-state").textContent = modbusStateText(modbus);
  const hint = $("modbus-hint");
  hint.textContent = modbusHintText(modbus);
  hint.hidden = hint.textContent === "";
  $<HTMLButtonElement>("start").disabled = running;
  $<HTMLButtonElement>("stop").disabled = !running;
}

/** Shows the page named by the URL hash (`#status`, `#map`). */
function showPage(): void {
  const page = location.hash === "#map" ? "map" : "status";
  for (const name of ["status", "map"]) {
    $(`page-${name}`).hidden = name !== page;
  }
  for (const tab of document.querySelectorAll<HTMLAnchorElement>(".tab")) {
    tab.classList.toggle("active", tab.dataset.page === page);
  }
  // The map's tables need more room.
  document.querySelector(".app")!.classList.toggle("wide", page === "map");
}

function showError(err: unknown): void {
  log.error(err);
  const el = $("error");
  el.textContent = String(err);
  el.hidden = false;
}

async function main(): Promise<void> {
  logUncaughtErrors();
  showPage();
  window.addEventListener("hashchange", showPage);
  const mapView = new ModbusMapView($("page-map"));
  const backend = await createBackend();
  configureLogging(await backend.logLevel(), backend.logMessage);
  const info = await backend.appInfo();
  log.notice(
    `UI started (${backend.kind === "tauri" ? "desktop app" : "browser dev mode"}), version ${info.version}, commit ${info.gitCommit}`,
  );

  $("version").textContent = `v${info.version}`;
  $("version").title = `commit ${info.gitCommit}, built ${info.buildDate}`;
  $("mode").textContent =
    backend.kind === "tauri" ? "Desktop app" : "Browser dev mode (mock backend)";

  const repo = $<HTMLAnchorElement>("repo");
  repo.href = info.repository;
  repo.textContent = info.repository.replace(/^https?:\/\//, "");
  repo.addEventListener("click", (e) => {
    e.preventDefault();
    backend.openUrl(info.repository).catch(showError);
  });

  $("start").addEventListener("click", () => {
    log.info("Start clicked");
    backend.start().then(render, showError);
  });
  $("stop").addEventListener("click", () => {
    log.info("Stop clicked");
    backend.stop().then(render, showError);
  });

  // Only log when polling starts or stops failing, not every 500 ms.
  let pollFailing = false;
  const poll = async () => {
    try {
      render(await backend.getStatus());
      $("error").hidden = true;
      if (pollFailing) {
        log.notice("status polling works again");
      }
      pollFailing = false;
    } catch (err) {
      if (!pollFailing) {
        showError(err);
      }
      pollFailing = true;
    }
  };
  await poll();
  setInterval(poll, POLL_MS);

  modbusFromHeartbeat = backend.kind === "mock";
  await startHeartbeatView(
    backend,
    (heartbeat, receivedAtMs) => {
      lastHeartbeat = {
        modbusAddr: heartbeat.modbusAddr,
        modbusBind: heartbeat.modbusBind,
        canInterface: heartbeat.canInterface,
        receivedAtMs,
      };
    },
    (msg) => mapView.onMessage(msg),
  );
}

main().catch(showError);
