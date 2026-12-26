/**
 * 请他喝杯咖啡:点了桌上的杯子就从那儿展开。左边现冲一杯,右边打出一张带微信付款码的小票。
 * 样式在 CoffeeStyles.astro。
 */
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { ArrowUpRight, RefreshCw, X } from "lucide-react";
import { QRCodeSVG } from "qrcode.react";
import { room } from "@/i18n/messages/room";
import { sponsor } from "@/i18n/messages/sponsor";
import type { Lang } from "@/i18n/config";
import { href } from "@/i18n/routing";
import { coffeeCups } from "@/lib/room";
import { useWechatPay } from "@/components/pay/useWechatPay";
import { WECHAT_PAY_LOGO } from "@/components/pay/WechatQr";

const DRINKS = [
  { id: "espresso", yuan: 5 },
  { id: "latte", yuan: 15 },
  { id: "filter", yuan: 30 },
] as const;
type Drink = (typeof DRINKS)[number];

const QR = 176;
const LOGO = 34;

interface Props {
  lang: Lang;
  open: boolean;
  /** 被点到的杯子在窗口里的位置;不在画面里时为 null,从中间展开 */
  from: { x: number; y: number } | null;
  /** 画面已暂停或系统要求减少动态效果 */
  still: boolean;
  commits: number;
  commitsUrl: string;
  /** `paid`:这次付了款 */
  onClose(paid: boolean): void;
}

export default function CoffeeOrder({ lang, open, from, still, commits, commitsUrl, onClose }: Props) {
  const t = room[lang].coffee;
  const st = sponsor[lang].pay;
  const dialog = useRef<HTMLDialogElement>(null);
  const [drink, setDrink] = useState<Drink>(DRINKS[1]);
  const { pay, start, stop } = useWechatPay(lang);
  /** 按下时就在卡片外面,松手才算点了外面:从里面拖出去不会误关 */
  const outside = useRef(false);

  useEffect(() => {
    const node = dialog.current;
    if (!node) return;
    if (open && !node.open) {
      node.showModal();
      // 默认会落在第一个链接上;方向键直接换杯更顺手
      node.querySelector<HTMLInputElement>("input:checked")?.focus({ preventScroll: true });
    } else if (!open && node.open) node.close();
  }, [open]);
  useEffect(() => {
    if (open) void start(drink.yuan);
  }, [open, drink, start]);

  const paid = pay.phase === "paid";
  return (
    <dialog
      ref={dialog}
      className="room-coffee"
      aria-labelledby="room-coffee-title"
      data-still={still || undefined}
      style={from ? ({ "--from-x": `calc(${Math.round(from.x)}px - 50vw)`, "--from-y": `calc(${Math.round(from.y)}px - 50dvh)` } as CSSProperties) : undefined}
      onPointerDown={(event) => {
        outside.current = event.target === event.currentTarget;
      }}
      onClick={(event) => {
        if (outside.current && event.target === event.currentTarget) event.currentTarget.close();
      }}
      onClose={() => {
        stop();
        onClose(paid);
      }}
    >
      <div className="coffee">
        <section className="coffee-bar">
          <header>
            <h2 id="room-coffee-title">{t.invite}</h2>
            <p>
              {t.tally(commits, coffeeCups(commits))}{" "}
              <a href={commitsUrl} target="_blank" rel="noopener">
                {t.commits}
              </a>
            </p>
          </header>
          {/* 换一杯就重新冲一次 */}
          <Mug key={drink.id} drink={drink.id} />
          <fieldset className="coffee-menu" disabled={paid}>
            <legend className="sr-only">{t.pick}</legend>
            {DRINKS.map((item) => (
              <label key={item.id}>
                <input type="radio" name="drink" value={item.id} checked={item === drink} onChange={() => setDrink(item)} />
                <span>{t.drinks[item.id]}</span>
                <strong>¥{item.yuan}</strong>
              </label>
            ))}
          </fieldset>
        </section>

        <section className="coffee-printer">
          <div className="coffee-feed">
            <div className="coffee-slip" data-paid={paid || undefined}>
              <div className="coffee-slip-head">
                <strong>FluxDown</strong>
                <span>{t.slip}</span>
              </div>
              <dl>
                <div>
                  <dt>1 × {t.drinks[drink.id]}</dt>
                  <dd>¥{drink.yuan.toFixed(2)}</dd>
                </div>
                <div className="coffee-total">
                  <dt>{t.total}</dt>
                  <dd>¥{drink.yuan.toFixed(2)}</dd>
                </div>
              </dl>
              <div className="coffee-code">
                {pay.phase === "pending" && (
                  <QRCodeSVG
                    key={pay.codeUrl}
                    value={pay.codeUrl}
                    size={QR}
                    level="H"
                    title={t.scan}
                    fgColor="#21160f"
                    bgColor="transparent"
                    imageSettings={{ src: WECHAT_PAY_LOGO, width: LOGO, height: LOGO, excavate: true }}
                  />
                )}
                {pay.phase === "error" && (
                  <div className="coffee-error">
                    <p>{pay.message}</p>
                    <button type="button" onClick={() => void start(drink.yuan)}>
                      <RefreshCw size={14} strokeWidth={1.8} aria-hidden />
                      {st.retry}
                    </button>
                  </div>
                )}
                {(pay.phase === "creating" || pay.phase === "idle") && <i className="coffee-blank" />}
                {paid && <span className="coffee-stamp">{t.stamp}</span>}
              </div>
              <p className="coffee-status" role="status">
                {pay.phase === "pending" && (
                  <>
                    <strong>{t.scan}</strong>
                    <span>{st.waiting}</span>
                  </>
                )}
                {(pay.phase === "creating" || pay.phase === "idle") && <span>{t.printing}</span>}
                {paid && <strong>{t.thanks}</strong>}
                {pay.phase === "error" && <strong>{st.errorTitle}</strong>}
              </p>
            </div>
          </div>
          <a className="coffee-others" href={href("/sponsor", lang)}>
            {t.others}
            <ArrowUpRight size={14} strokeWidth={1.8} aria-hidden />
          </a>
        </section>

        <button type="button" className="room-tool coffee-close" onClick={() => dialog.current?.close()} aria-label={st.close} title={st.close}>
          <X size={16} strokeWidth={1.6} aria-hidden />
        </button>
      </div>
    </dialog>
  );
}

/** 和桌上同款的黑杯子:左边映着窗外的霓虹,右边是台灯。咖啡从上面冲下来,液面跟着涨。 */
function Mug({ drink }: { drink: Drink["id"] }) {
  return (
    <svg className="coffee-mug" data-drink={drink} viewBox="0 0 260 210" aria-hidden="true">
      <defs>
        <clipPath id="coffee-body">
          <path d="M62 78V158C62 184 88 196 124 196S186 184 186 158V78Z" />
        </clipPath>
        <clipPath id="coffee-mouth">
          <ellipse cx="124" cy="78" rx="55" ry="18.5" />
        </clipPath>
      </defs>
      <ellipse className="coffee-shadow" cx="136" cy="192" rx="92" ry="14" />
      <path className="coffee-handle-ink" d="M184 98C222 90 230 114 224 134S200 164 180 160" />
      <path className="coffee-handle" d="M184 98C222 90 230 114 224 134S200 164 180 160" />
      <path className="coffee-handle-light" d="M192 95C220 92 227 113 221 133" />
      <path className="coffee-body" d="M62 78V158C62 184 88 196 124 196S186 184 186 158V78Z" />
      <g clipPath="url(#coffee-body)">
        <path className="coffee-neon" d="M58 70H72V160C72 178 80 186 92 192H58Z" />
        <path className="coffee-shade" d="M112 84H150V200H112Z" />
        <path className="coffee-lamp" d="M190 70H172V156C172 172 166 182 154 190H190Z" />
      </g>
      <ellipse className="coffee-rim" cx="124" cy="78" rx="62" ry="22" />
      <ellipse className="coffee-inside" cx="124" cy="78" rx="55" ry="18.5" />
      <g clipPath="url(#coffee-mouth)">
        <g className="coffee-surface">
          <ellipse className="coffee-crema" cx="124" cy="82" rx="54" ry="17" />
          <ellipse className="coffee-liquid" cx="124" cy="82.5" rx="49" ry="14.6" />
          {drink === "latte" && <path className="coffee-art" d="M124 93C108 87 96 82 100 76S118 72 124 78C130 72 144 70 148 76S140 87 124 93Z" />}
          {drink === "filter" && <path className="coffee-glint" d="M86 80C92 73 106 70 120 69.500C106 73 96 77 92 83Z" />}
          {drink === "espresso" && <path className="coffee-swirl" d="M96 84C104 74 140 72 148 81S116 93 112 85S132 79 134 83" />}
        </g>
        <path className="coffee-stream" d="M124 -10V86" />
      </g>
      <path className="coffee-stream" d="M124 -10V70" />
      <g className="coffee-steam">
        <path d="M100 62C88 46 112 38 100 20S108 0 102 -8" />
        <path d="M124 58C112 42 138 32 125 14S132 -6 126 -14" />
        <path d="M148 62C138 48 160 38 149 22S156 4 150 -4" />
      </g>
    </svg>
  );
}
