import "./styles.css";
import { createBackend } from "./backend";
import { startHeartbeatView } from "./heartbeats";
import { configureLogging, createLogger, logUncaughtErrors } from "./log";
import type { Status } from "./types";

const POLL_MS = 500;
const log = createLogger("main");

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

function render(status: Status): void {
  const running = status.state === "running";
  const badge = $("state");
  badge.textContent = running ? "Running" : "Stopped";
  badge.className = `badge ${running ? "ok" : "off"}`;
  $("uptime").textContent = formatUptime(status.uptimeSecs);
  $("can-rx").textContent = status.canFramesRx.toLocaleString();
  $("modbus").textContent = status.modbusRequests.toLocaleString();
  $("errors").textContent = status.errors.toLocaleString();
  $("can-if").textContent = status.config.canInterface;
  $("can-link").textContent = canLinkText(status);
  $("modbus-bind").textContent = status.config.modbusBind;
  $<HTMLButtonElement>("start").disabled = running;
  $<HTMLButtonElement>("stop").disabled = !running;
}

function showError(err: unknown): void {
  log.error(err);
  const el = $("error");
  el.textContent = String(err);
  el.hidden = false;
}

async function main(): Promise<void> {
  logUncaughtErrors();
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

  await startHeartbeatView(backend);
}

main().catch(showError);
