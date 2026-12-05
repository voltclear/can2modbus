// "Modbus map" page: which DBC signal is in which Modbus register, which way
// the data flows (in each table's heading), how often it is updated, and its
// current value.
//
// The map comes from the service's WebSocket `hello` message (generated from
// database/*.csv by build.rs); live statistics from its `modbusLive` messages, sent
// every 250 ms.

import { createLogger } from "./log";
import type { MapPoint, ModbusMap, ModbusTable, PointLive, WsMessage } from "./types";

const log = createLogger("modbusmap");

/** Window for the measured update rate (between the latest updates). */
const RATE_WINDOW_MS = 3000;
/** A row is greyed out after this many cycle times without a CAN update. */
const STALE_CYCLES = 10;
/** Stale limit for messages without a cycle time in the DBC. */
const STALE_NO_CYCLE_MS = 10000;
/** A measured rate below this fraction of the DBC rate is shown as slow. */
const SLOW_FRACTION = 0.8;

interface TableInfo {
  table: ModbusTable;
  title: string;
  /** Leading digit in the "30001" style of client software. */
  prefix: number;
  functions: string;
  writable: boolean;
}

/** In the order shown on the page. */
const TABLES: TableInfo[] = [
  {
    table: "COIL",
    title: "Coil status",
    prefix: 0,
    functions: "read with 01, write with 05 / 15",
    writable: true,
  },
  {
    table: "INPUT_STATUS",
    title: "Input status",
    prefix: 1,
    functions: "read with function 02",
    writable: false,
  },
  {
    table: "HOLDING_REGISTER",
    title: "Holding registers",
    prefix: 4,
    functions: "read with 03, write with 06 / 16",
    writable: true,
  },
  {
    table: "INPUT_REGISTER",
    title: "Input registers",
    prefix: 3,
    functions: "read with function 04",
    writable: false,
  },
];

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  if (className) {
    e.className = className;
  }
  if (text !== undefined) {
    e.textContent = text;
  }
  return e;
}

function registersOf(point: MapPoint): number {
  return point.dataType === "u32" || point.dataType === "i32" || point.dataType === "f32" ? 2 : 1;
}

/** "30003", or "300003" for addresses past 9998. */
function clientAddress(prefix: number, address: number): string {
  const n = address + 1;
  return `${prefix}${String(n).padStart(n > 9999 ? 5 : 4, "0")}`;
}

function addressText(info: TableInfo, point: MapPoint): { main: string; client: string } {
  const last = point.address + registersOf(point) - 1;
  if (last === point.address) {
    return { main: String(point.address), client: clientAddress(info.prefix, point.address) };
  }
  return {
    main: `${point.address}–${last}`,
    client: `${clientAddress(info.prefix, point.address)}–${clientAddress(info.prefix, last)}`,
  };
}

function canIdText(point: MapPoint): string {
  const hex = point.canId.toString(16).toUpperCase();
  return point.extended ? `0x${hex.padStart(8, "0")} (ext)` : `0x${hex.padStart(3, "0")}`;
}

function formatNumber(n: number): string {
  return Number.isInteger(n) ? String(n) : String(Number(n.toPrecision(10)));
}

/** E.g. "u16 × 10", with "1 = 0.1 V" as its explanation. */
function encodingText(point: MapPoint): { type: string; meaning: string } {
  if (point.dataType === "bool") {
    return { type: "bit", meaning: "1 = true" };
  }
  const order = registersOf(point) === 2 && point.wordOrder === "low_first" ? ", low word first" : "";
  const unit = point.unit ? ` ${point.unit}` : "";
  if (point.scale === null) {
    return {
      type: `${point.dataType} raw${order}`,
      meaning: `value = raw × ${formatNumber(point.factor)} + ${formatNumber(point.offset)}${unit}`,
    };
  }
  const scale = point.scale === 1 ? "" : ` × ${formatNumber(point.scale)}`;
  return {
    type: `${point.dataType}${scale}${order}`,
    meaning:
      point.dataType === "f32" && point.scale === 1
        ? `value in${unit || " units"}`
        : `1 = ${formatNumber(1 / point.scale)}${unit}`,
  };
}

function rateText(hz: number): string {
  if (hz <= 0) {
    return "0 Hz";
  }
  return hz >= 10 ? `${hz.toFixed(0)} Hz` : `${hz.toFixed(1)} Hz`;
}

/** The signal's details, shown as its tooltip and when it is clicked. */
function signalDetails(info: TableInfo, point: MapPoint, client: string): string {
  const lines: string[] = [];
  if (point.description) {
    lines.push(point.description);
  }
  if (point.message) {
    const mux = point.multiplexed === null ? "" : `, group ${point.multiplexed}`;
    lines.push(`CAN: ${point.message} ${canIdText(point)}${mux}`);
  }
  const encoding = encodingText(point);
  lines.push(`Encoding: ${encoding.type} (${encoding.meaning})`);
  if (point.cycleTimeMs > 0) {
    lines.push(`DBC rate: ${rateText(1000 / point.cycleTimeMs)} (every ${point.cycleTimeMs} ms)`);
  }
  if (point.min < point.max) {
    const unit = point.unit ? ` ${point.unit}` : "";
    lines.push(`Range: ${formatNumber(point.min)} … ${formatNumber(point.max)}${unit}`);
  }
  if (point.values.length > 0) {
    lines.push(`Values: ${point.values.map(([v, name]) => `${v} ${name}`).join(", ")}`);
  }
  lines.push(`Address ${client} in client software, ${info.functions}`);
  if (point.mapFile) {
    lines.push(`Defined in ${point.mapFile}:${point.line}`);
  }
  return lines.join("\n");
}

/**
 * Rate from counter samples over the RATE_WINDOW_MS before the latest update.
 * Only samples where the counter went up count, so when updates stop it keeps
 * the rate they last came at.
 */
class RateMeter {
  private samples: { at: number; count: number }[] = [];

  add(at: number, count: number): void {
    const last = this.samples[this.samples.length - 1];
    if (last && count === last.count) {
      return;
    }
    this.samples.push({ at, count });
    while (this.samples.length > 2 && at - this.samples[0].at > RATE_WINDOW_MS) {
      this.samples.shift();
    }
  }

  hz(): number | null {
    if (this.samples.length < 2) {
      return null;
    }
    const first = this.samples[0];
    const last = this.samples[this.samples.length - 1];
    const seconds = (last.at - first.at) / 1000;
    return seconds > 0 ? Math.max(0, last.count - first.count) / seconds : null;
  }
}

interface Row {
  point: MapPoint;
  rxRate: RateMeter;
  rateEl: HTMLElement;
  valueEl: HTMLElement;
}

export class ModbusMapView {
  /** Indexed like the map's points. */
  private rows: (Row | undefined)[] = [];
  private readonly body: HTMLElement;
  private popup: HTMLElement | null = null;
  private popupAnchor: HTMLElement | null = null;

  constructor(root: HTMLElement) {
    this.body = root.querySelector<HTMLElement>("#map-tables")!;
    this.body.append(el("p", "muted", "Waiting for the service…"));
    document.addEventListener("click", () => this.closePopup());
    window.addEventListener("scroll", () => this.closePopup(), true);
    window.addEventListener("resize", () => this.closePopup());
  }

  /** Feed every WebSocket message here; `null` when the connection is lost. */
  onMessage(msg: WsMessage | null): void {
    if (msg === null) {
      this.setDisconnected();
    } else if (msg.type === "hello") {
      this.setMap(msg.modbusMap);
    } else if (msg.type === "modbusLive") {
      this.setLive(msg.points);
    }
  }

  private setMap(map: ModbusMap): void {
    log.info(`Modbus map: ${map.points.length} points`);
    this.rows = [];
    this.body.replaceChildren();
    if (map.points.length === 0) {
      this.body.append(
        el(
          "p",
          "muted",
          'No signals are mapped: this build has no Modbus map. Choose one (database/<name>.csv) with scripts/config.sh or scripts/config.ps1; see BUILD.md.',
        ),
      );
      return;
    }
    for (const info of TABLES) {
      const points = map.points
        .map((point, index) => ({ point, index }))
        .filter(({ point }) => point.table === info.table)
        .sort((a, b) => a.point.address - b.point.address);
      if (info.table === "INPUT_REGISTER") {
        // Not in the map files, but always there.
        points.unshift({ point: heartbeatPoint(), index: -1 });
      }
      if (points.length === 0) {
        continue;
      }
      this.body.append(this.renderTable(info, points));
    }
  }

  private renderTable(info: TableInfo, points: { point: MapPoint; index: number }[]): HTMLElement {
    const section = el("section", info.writable ? "map-table writable" : "map-table");
    const heading = el("div", "map-heading");
    const flow = el(
      "span",
      `flow ${info.writable ? "rw" : "ro"}`,
      info.writable ? "CAN ⇄ Modbus" : "CAN → Modbus",
    );
    flow.title = info.writable
      ? "Read/write: values from CAN are shown here, and client writes are sent as CAN frames."
      : "Read-only: received CAN frames update these; clients can only read them.";
    heading.append(el("h3", undefined, info.title), flow);
    heading.title = info.functions;
    section.append(heading);

    const wrap = el("div", "table-wrap");
    const table = el("table", "map");
    const head = el("thead");
    const hr = el("tr");
    for (const [text, cls] of [
      ["Address", ""],
      ["Signal", ""],
      ["Rate", "num"],
      ["Value", "num"],
      ["Unit", ""],
    ]) {
      hr.append(el("th", cls, text));
    }
    head.append(hr);
    const body = el("tbody");
    for (const { point, index } of points) {
      body.append(this.renderRow(info, point, index));
    }
    table.append(head, body);
    wrap.append(table);
    section.append(wrap);
    return section;
  }

  private renderRow(info: TableInfo, point: MapPoint, index: number): HTMLTableRowElement {
    const tr = el("tr");
    const address = addressText(info, point);
    const addrCell = el("td", "addr mono", address.main);
    addrCell.title = `${address.client} in client software`;

    const details = signalDetails(info, point, address.client);
    const signalCell = el("td", "signal");
    const name = el("span", "signal-name mono", point.name);
    name.title = details;
    name.addEventListener("click", (event) => {
      event.stopPropagation();
      this.togglePopup(name, details);
    });
    signalCell.append(name);

    // Fixed-width boxes, so the columns don't change width with the text.
    const rateCell = el("td", "rate num");
    const rateEl = el("div", "fixed rate-box");
    rateCell.append(rateEl);
    const valueCell = el("td", "value num mono");
    const valueEl = el("div", "fixed value-box", "—");
    valueCell.append(valueEl);
    const unitCell = el("td", "unit", point.unit);

    tr.append(addrCell, signalCell, rateCell, valueCell, unitCell);
    if (index >= 0) {
      tr.classList.add("stale");
      this.rows[index] = { point, rxRate: new RateMeter(), rateEl, valueEl };
    } else {
      // The heartbeat: set by the service itself once a second.
      rateEl.textContent = "1 Hz";
      rateCell.classList.add("fast");
    }
    return tr;
  }

  /** Shows `text` under `anchor`, or hides it if it is already shown. */
  private togglePopup(anchor: HTMLElement, text: string): void {
    const open = this.popupAnchor === anchor;
    this.closePopup();
    if (open) {
      return;
    }
    // Fixed, so the table's scroll box doesn't clip it.
    const popup = el("div", "popup", text);
    const rect = anchor.getBoundingClientRect();
    popup.style.top = `${rect.bottom + 4}px`;
    popup.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - 436))}px`;
    popup.addEventListener("click", (event) => event.stopPropagation());
    document.body.append(popup);
    this.popup = popup;
    this.popupAnchor = anchor;
  }

  private closePopup(): void {
    this.popup?.remove();
    this.popup = null;
    this.popupAnchor = null;
  }

  private setLive(points: PointLive[]): void {
    const now = Date.now();
    points.forEach((live, i) => {
      const row = this.rows[i];
      if (!row) {
        return;
      }
      row.rxRate.add(now, live.rx);
      const value = live.value ?? "—";
      const words = live.words
        .map((w) => `0x${w.toString(16).toUpperCase().padStart(4, "0")}`)
        .join(" ");
      row.valueEl.textContent = value;
      // The full value too, in case it doesn't fit the column.
      row.valueEl.title = `${value} ${row.point.unit}\nRegisters: ${words}`;
      const valueCell = row.valueEl.parentElement!;
      valueCell.classList.toggle("by-can", live.updatedBy === "can");
      valueCell.classList.toggle("by-modbus", live.updatedBy === "modbus");

      const cycle = row.point.cycleTimeMs;
      const staleAfter = cycle > 0 ? STALE_CYCLES * cycle : STALE_NO_CYCLE_MS;
      const stale = live.rxAgeMs === null || live.rxAgeMs > staleAfter;
      // While stale this is the rate the updates last came at, greyed out.
      const hz = row.rxRate.hz();
      row.rateEl.textContent = hz === null ? "" : rateText(hz);
      const slow = hz !== null && cycle > 0 && hz < (SLOW_FRACTION * 1000) / cycle;
      const rateCell = row.rateEl.parentElement!;
      rateCell.classList.toggle("slow", !stale && slow);
      rateCell.classList.toggle("fast", !stale && !slow);
      rateCell.parentElement!.classList.toggle("stale", stale);
    });
  }

  /** Greys out every row, keeping the last rate and value. */
  private setDisconnected(): void {
    for (const row of this.rows) {
      if (!row) {
        continue;
      }
      row.rateEl.parentElement!.parentElement!.classList.add("stale");
    }
  }
}

/** Input registers 0–1: not in the map files, documented here for completeness. */
function heartbeatPoint(): MapPoint {
  return {
    table: "INPUT_REGISTER",
    address: 0,
    dataType: "u32",
    wordOrder: "high_first",
    scale: 1,
    name: "Heartbeat sequence number",
    source: "",
    message: "",
    signalName: "",
    canId: 0,
    extended: false,
    dbcFile: "",
    mapFile: "",
    line: 0,
    unit: "",
    description:
      "Set by the service itself, not from CAN: goes up by one with every heartbeat, so clients can see the service is alive.",
    factor: 1,
    offset: 0,
    min: 0,
    max: 0,
    rawMin: 0,
    rawMax: 0,
    cycleTimeMs: 1000,
    multiplexed: null,
    values: [],
  };
}
