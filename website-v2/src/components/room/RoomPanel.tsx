/** 清单抽屉:屋里的每样东西都有对应链接,键盘与读屏用户不依赖画布。 */
import { useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { room } from "@/i18n/messages/room";
import type { Lang } from "@/i18n/config";
import type { RoomFrame, RoomPayload, RoomTarget } from "@/lib/room";
import { inventory, legendValue, type LegendKey } from "./describe";

const LEGEND: readonly LegendKey[] = ["issues", "pr", "runs", "board", "cups", "bin", "people", "stars", "rain", "release"];
const LIMIT = 60;

interface Shared {
  lang: Lang;
  data: RoomPayload;
  frame: RoomFrame;
  onPoint(target: RoomTarget | null): void;
  /** 在屋里看这样东西;没有 3D 画面时为 null */
  onVisit: ((target: RoomTarget) => void) | null;
}

export default function RoomPanel({ onClose, ...shared }: Shared & { onClose(): void }) {
  const { lang, data, frame, onPoint } = shared;
  const t = room[lang];
  const [open, setOpen] = useState<LegendKey | null>("issues");
  const close = useRef<HTMLButtonElement>(null);
  useEffect(() => close.current?.focus({ preventScroll: true }), []);
  return (
    <aside id="room-panel" className="room-panel room-glass" aria-labelledby="room-panel-title" onPointerLeave={() => onPoint(null)}>
      <header>
        <h2 id="room-panel-title">{t.legendTitle}</h2>
        <button ref={close} type="button" className="room-tool" onClick={onClose} aria-label={t.controls.close} title={t.controls.close}>
          <X size={16} strokeWidth={1.6} aria-hidden />
        </button>
      </header>
      <ul className="room-legend">
        {LEGEND.map((key) => (
          <li key={key}>
            <button type="button" aria-expanded={open === key} onClick={() => setOpen((prev) => (prev === key ? null : key))}>
              <strong>{t.legend[key].name}</strong>
              <span className="room-legend-value">{legendValue(key, data, frame, lang)}</span>
              <span className="room-legend-means">{t.legend[key].means}</span>
            </button>
            {open === key && <Inventory kind={key} {...shared} />}
          </li>
        ))}
      </ul>
    </aside>
  );
}

function Inventory({ lang, kind, data, frame, onPoint, onVisit }: Shared & { kind: LegendKey }) {
  const t = room[lang].card;
  const entries = inventory(kind, data, frame);
  if (entries.length === 0) return <p className="room-inventory-empty">{t.empty}</p>;
  const rest = entries.length - LIMIT;
  return (
    <ul className="room-inventory">
      {entries.slice(0, LIMIT).map(({ key, code, title, href, target }) => (
        <li key={key} onPointerEnter={() => onPoint(target)} onFocus={() => onPoint(target)} onBlur={() => onPoint(null)}>
          <a href={href} target="_blank" rel="noopener">
            {code && <span>{code}</span>}
            {title || t.open}
          </a>
          {onVisit && target && (
            <button type="button" className="room-show" onClick={() => onVisit(target)} aria-label={`${t.show} ${title || room[lang].legend[kind].name}`}>
              {t.show}
            </button>
          )}
        </li>
      ))}
      {rest > 0 && (
        <li>
          <a href={`${data.repo.url}/issues`} target="_blank" rel="noopener">
            {t.more(rest)}
          </a>
        </li>
      )}
    </ul>
  );
}
