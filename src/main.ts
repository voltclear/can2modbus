import "./styles.css";
import { createBackend } from "./backend";
import { startHeartbeatView } from "./heartbeats";
import type { Status } from "./types";

const POLL_MS = 500;

const $ = <T extends HTMLElement = HTMLElement>(id: string) =>
  document.getElementById(id) as T;

function formatUptime(total: number): string {
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${h}:${pad(m)}:${pad(s)}`;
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
  $("modbus-bind").textContent = status.config.modbusBind;
  $<HTMLButtonElement>("start").disabled = running;
  $<HTMLButtonElement>("stop").disabled = !running;
}

function showError(err: unknown): void {
  const el = $("error");
  el.textContent = String(err);
  el.hidden = false;
}

async function main(): Promise<void> {
  const backend = await createBackend();
  const info = await backend.appInfo();

  $("version").textContent = `v${info.version}`;
  $("mode").textContent =
    backend.kind === "tauri" ? "Desktop app" : "Browser dev mode (mock backend)";

  const repo = $<HTMLAnchorElement>("repo");
  repo.href = info.repository;
  repo.textContent = info.repository.replace(/^https?:\/\//, "");
  repo.addEventListener("click", (e) => {
    e.preventDefault();
    backend.openUrl(info.repository).catch(showError);
  });

  $("start").addEventListener("click", () => backend.start().then(render, showError));
  $("stop").addEventListener("click", () => backend.stop().then(render, showError));

  const poll = async () => {
    try {
      render(await backend.getStatus());
      $("error").hidden = true;
    } catch (err) {
      showError(err);
    }
  };
  await poll();
  setInterval(poll, POLL_MS);

  await startHeartbeatView(backend);
}

main().catch(showError);
