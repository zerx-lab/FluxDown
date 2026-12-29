// 表格单元格文本。
import type { PortableFrame } from "../protocol";

type FileSizeUnits = PortableFrame["fileSizeUnits"];

// 与 `crates/components/src/size_units.rs`、`web/src/lib/fileSizeUnits.ts` 一致。
const UNITS: Record<FileSizeUnits, readonly string[]> = {
  legacy: ["B", "KB", "MB", "GB", "TB", "PB"],
  iec: ["B", "KiB", "MiB", "GiB", "TiB", "PiB"],
};

/** 数值列没有可显示的值。 */
const EMPTY = "—";

function trimDecimal(value: number, digits: number): string {
  const text = value.toFixed(digits);
  return text.includes(".") ? text.replace(/0+$/, "").replace(/\.$/, "") : text;
}

/** 1024 进制字节数。 */
export function formatBytes(bytes: number, style: FileSizeUnits): string {
  const units = UNITS[style];
  let value = Math.max(0, bytes);
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${trimDecimal(value, unit === 0 ? 0 : 1)} ${units[unit]}`;
}

/** 输入为 0..1 的比例。 */
export function formatPercent(fraction: number): string {
  const percent = Math.min(1, Math.max(0, fraction)) * 100;
  return `${trimDecimal(percent, percent < 10 ? 1 : 0)}%`;
}

const pad = (value: number) => String(value).padStart(2, "0");

/** unix 毫秒 → 本地时间 `YYYY-MM-DD HH:MM:SS`；插件用 0 表示「从未」。 */
export function formatTime(unixMs: number): string {
  const at = new Date(unixMs);
  if (unixMs <= 0 || Number.isNaN(at.getTime())) return EMPTY;
  return `${at.getFullYear()}-${pad(at.getMonth() + 1)}-${pad(at.getDate())} ${pad(at.getHours())}:${pad(at.getMinutes())}:${pad(at.getSeconds())}`;
}

export function cellText(kind: string, value: unknown, units: FileSizeUnits): string {
  switch (kind) {
    case "bytes":
    case "speed":
    case "percent":
    case "progress":
    case "time": {
      if (typeof value !== "number" || !Number.isFinite(value)) return EMPTY;
      if (kind === "percent") return formatPercent(value);
      if (kind === "time") return formatTime(value);
      return kind === "speed" ? `${formatBytes(value, units)}/s` : formatBytes(value, units);
    }
    default:
      if (value === null || value === undefined) return "";
      return typeof value === "object" ? JSON.stringify(value) : String(value);
  }
}
