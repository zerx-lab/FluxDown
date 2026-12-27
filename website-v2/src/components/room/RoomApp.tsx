/**
 * 「开发者的房间」岛:整屏的 3D 房间加一层很薄的界面。
 * 取数、舞台生命周期、站位、引线标注、读纸卡片、终端输入与 30 天回放;3D 引擎(three)与素材动态加载。
 */
import { memo, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ArrowLeft, ArrowUpRight, List, ListMusic, Pause, Play, Volume2, VolumeX, X } from "lucide-react";
import { room } from "@/i18n/messages/room";
import type { Lang } from "@/i18n/config";
import { href } from "@/i18n/routing";
import { withBase } from "@/lib/base";
import { ROOM_WINDOW_DAYS, roomAt, windowStart, type RoomFrame, type RoomPayload, type RoomTarget } from "@/lib/room";
import { intlLocale, timeAgo } from "@/components/community/shared";
import CoffeeOrder from "./CoffeeOrder";
import MusicDeck, { Bars, toneStyle, useMusic } from "./MusicDeck";
import RoomPanel from "./RoomPanel";
import { describe, describeReason, issueMeta } from "./describe";
import type { CatDoing } from "./engine/cat";
import type { Music } from "./engine/music";
import type { Arrangement, ThrowResult } from "./engine/papers";
import type { SpotName } from "./engine/space";
import type { Stage } from "./engine/stage";
import type { PlantState } from "./engine/watering";
import { commitText, holdKeyboard, inputText, isImeKey, pressKey } from "./typing";

interface Props {
  lang: Lang;
  poster: string;
  /** 3D 素材总字节数,进度条的分母 */
  assetBytes: number;
  /** 灯亮之前的开场白,由页面在服务端渲染 */
  children?: ReactNode;
}

const POLL_MS = 60_000;
/** 上次取到数据超过这么久,就不再把它当作现在 */
const STALE_MS = 5 * 60_000;
const DAY = 86_400_000;
/** 回放 30 天所用的秒数 */
const REPLAY_SECONDS = 40;
const REPLAY_TICK_MS = 80;
const REPLAY_STEP = 60 * 60_000;
const NOTICE_MS = 2600;
const SPEECH_MS = 4200;
const HINT_MS = 9000;
/** 清单在这个宽度以下是底部抽屉;与 RoomStyles 的断点一致 */
const SHEET = "(max-width: 680px)";
/** 可视区被盖住这么多像素,才算屏幕键盘弹出来了 */
const KEYBOARD_MIN = 120;

/** 点了会出卡片(有 GitHub 链接)的东西;其余只在屋里起作用 */
const LINKED: ReadonlySet<RoomTarget["kind"]> = new Set(["issue", "pr", "person", "runs", "board", "bin", "release"]);

const DOCK = ["room", "him", "seat", "window", "floor", "shelf", "cat"] as const satisfies readonly SpotName[];
const ARRANGEMENTS: readonly Arrangement[] = ["scatter", "stack", "storm"];

type Tip = keyof (typeof room)["en"]["tips"];
const hasTip = (spot: SpotName): spot is Tip => spot in room.en.tips;
const targetKey = (target: RoomTarget) => ("n" in target ? `${target.kind}${target.n}` : target.kind);

export default function RoomApp({ lang, poster, assetBytes, children }: Props) {
  const t = room[lang];
  const locale = intlLocale(lang);
  const canvas = useRef<HTMLCanvasElement>(null);
  const root = useRef<HTMLDivElement>(null);
  const pin = useRef<HTMLDivElement>(null);
  const label = useRef<HTMLParagraphElement>(null);
  const free = useRef<HTMLDivElement>(null);
  const cardBox = useRef<HTMLDivElement>(null);
  const paper = useRef<HTMLDivElement>(null);
  const dock = useRef<HTMLDivElement>(null);
  const toggle = useRef<HTMLButtonElement>(null);
  const keyboard = useRef<HTMLInputElement>(null);
  const stage = useRef<Stage | null>(null);

  const [data, setData] = useState<RoomPayload | null>(null);
  const [failed, setFailed] = useState(false);
  const [received, setReceived] = useState(0);
  const [ready, setReady] = useState(false);
  /** 3D 画面出不来的原因:素材没下完可以重试,没有 WebGL2 只能看清单 */
  const [trouble, setTrouble] = useState<"download" | "webgl" | null>(null);
  /** 第几次搭建舞台;每次都用新的画布,上一个绘图上下文留下的状态不会带过来 */
  const [attempt, setAttempt] = useState(0);
  const [paused, setPaused] = useState(false);
  const [sound, setSound] = useState(false);
  const [panel, setPanel] = useState(false);
  /** 底部那行提示:开场一句,之后每个地方头一回到时一句 */
  const [hint, setHint] = useState<Tip | "look" | null>("look");
  const told = useRef(new Set<SpotName>());
  const [spot, setSpot] = useState<SpotName>("room");
  /** null = 实时 */
  const [cursor, setCursor] = useState<number | null>(null);
  const [playing, setPlaying] = useState(false);
  const [hover, setHover] = useState<RoomTarget | null>(null);
  const [selected, setSelected] = useState<RoomTarget | null>(null);
  const [line, setLine] = useState("");
  const [cat, setCat] = useState<CatDoing>("idle");
  const [plant, setPlant] = useState<PlantState>("thirsty");
  /** 请他喝咖啡的弹窗;`from` 是被点到的杯子在窗口里的位置 */
  const [coffee, setCoffee] = useState<{ open: boolean; from: { x: number; y: number } | null }>({ open: false, from: null });
  /** 随舞台来去的播放器 */
  const [music, setMusic] = useState<Music | null>(null);
  const tape = useMusic(music);
  /** 选歌面板;头一回打开之前为 null,不提前去取封面 */
  const [deck, setDeck] = useState<{ open: boolean; from: { x: number; y: number } | null } | null>(null);
  const [arrangement, setArrangement] = useState<Arrangement>("scatter");
  const [thrown, setThrown] = useState<ThrowResult | null>(null);
  /** 上次取到数据的时刻 */
  const [now, setNow] = useState(0);
  /** 上次去取的时刻;一直取不到时与 `now` 越拉越远 */
  const [checked, setChecked] = useState(0);

  // ── 取数:页面可见时每分钟刷新 ──
  const load = useCallback(async () => {
    setFailed(false);
    try {
      const res = await fetch(withBase("/api/room"));
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const payload: RoomPayload = await res.json();
      setData(payload);
      setNow(Date.now());
    } catch (error) {
      console.error("[room] load failed", error);
      setFailed(true);
    }
  }, []);
  useEffect(() => {
    let asked = Date.now();
    void load();
    const refresh = () => {
      // 定时器略有抖动,差一点也算到点
      if (document.hidden || Date.now() - asked < POLL_MS * 0.9) return;
      asked = Date.now();
      setChecked(asked);
      void load();
    };
    const timer = window.setInterval(refresh, POLL_MS);
    // 切回标签页时马上补一次,不等下一分钟
    document.addEventListener("visibilitychange", refresh);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [load]);

  const frame = useMemo<RoomFrame | null>(() => (data ? roomAt(data, cursor ?? now, cursor === null) : null), [data, cursor, now]);
  const start = data ? windowStart(data.generatedAt) : 0;
  const end = data?.generatedAt ?? 0;

  // ── 舞台回调:引擎只创建一次,回调取最新的界面状态 ──
  const toggleSound = useCallback((on: boolean) => {
    setSound(on);
    stage.current?.setSound(on);
  }, []);
  // 声音关着时按了耳机上的播放键:歌已经响了,界面跟上
  const singing = tape?.playing ?? false;
  useEffect(() => {
    if (singing) toggleSound(true);
  }, [singing, toggleSound]);
  const speak = () => {
    if (!frame) return;
    const lines = t.lines[frame.mood];
    setLine((previous) => lines[(lines.indexOf(previous) + 1) % lines.length]);
  };
  const seated = spot === "seat";
  const walk = (next: SpotName) => {
    setSelected(null);
    stage.current?.go(next);
    if (next === "seat") keyboard.current?.focus({ preventScroll: true });
  };
  const dropCard = () => {
    setSelected(null);
    (keyboard.current ?? canvas.current)?.focus({ preventScroll: true });
  };
  const closePanel = () => {
    setPanel(false);
    setHover(null);
    toggle.current?.focus({ preventScroll: true });
  };
  const visit = (target: RoomTarget) => {
    if (window.matchMedia(SHEET).matches) closePanel();
    stage.current?.visit(target);
  };
  const handlers = useRef({ select: (_: RoomTarget | null) => {}, day: (_: number) => {}, sound: () => {}, greet: () => {}, arrive: (_: SpotName) => {}, key: (_: KeyboardEvent) => {} });
  handlers.current = {
    arrive: (next) => {
      setSpot(next);
      if (hasTip(next) && !told.current.has(next)) {
        told.current.add(next);
        setHint(next);
      } else setHint(null);
    },
    key: (event) => {
      // 输入法里按 Esc 是取消选字
      if (isImeKey(event)) return;
      // 弹窗开着时按键都归它,Esc 由浏览器用来关掉它
      if (coffee.open || deck?.open) return;
      // Esc:先放下手里的东西,再收起抽屉,最后走回屋子中间
      if (event.key === "Escape") {
        // 这一下由浏览器用来收起弹出的选项
        if (paper.current?.matches(":popover-open")) return;
        if (selected) {
          if (free.current?.contains(document.activeElement)) dropCard();
          else setSelected(null);
        } else if (panel) closePanel();
        else if (spot !== "room") walk("room");
        return;
      }
      // Shift 不算修饰键:法语键盘要按住它才打得出数字
      if (!ready || seated || event.repeat || event.metaKey || event.ctrlKey || event.altKey || !/^[0-7]$/.test(event.key)) return;
      if (event.target instanceof Element && event.target.closest("input:not([type=range]), textarea, select, [contenteditable]")) return;
      // 坐下后焦点马上进终端,不拦的话这个数字会打进去
      event.preventDefault();
      walk(DOCK[Math.max(0, Number(event.key) - 1)]);
    },
    select: (target) => {
      setHint((previous) => (previous === "look" ? null : previous));
      if (target?.kind === "boombox") {
        setSelected(null);
        setDeck({ open: true, from: stage.current?.locate(target) ?? null });
        if (!sound) toggleSound(true);
        return;
      }
      if (target?.kind === "cups") {
        setSelected(null);
        setCoffee({ open: true, from: stage.current?.locate(target) ?? null });
        return;
      }
      if (target?.kind === "dev") speak();
      setSelected(target && (target.kind === "dev" || LINKED.has(target.kind)) ? target : null);
    },
    day: (index) => {
      setPlaying(false);
      setCursor(index >= ROOM_WINDOW_DAYS - 1 ? null : Math.min(end, start + (index + 0.92) * DAY));
    },
    sound: () => toggleSound(!sound),
    greet: () => {
      speak();
      stage.current?.greet();
      setSelected({ kind: "dev" });
    },
  };

  /** 从头搭一遍舞台:新的屋子里人站在中间,纸散着,没有声音 */
  const restart = () => {
    setTrouble(null);
    setReady(false);
    setSpot("room");
    setSelected(null);
    setHover(null);
    setThrown(null);
    setArrangement("scatter");
    setPlant("thirsty");
    setSound(false);
    setMusic(null);
    setDeck(null);
    setAttempt((n) => n + 1);
  };
  const hasData = data !== null;
  useEffect(() => {
    if (!data || !canvas.current || !pin.current || !label.current || !free.current) return;
    const target = { canvas: canvas.current, pin: pin.current, label: label.current, free: free.current };
    const abort = new AbortController();
    const still = paused || window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (still) setPaused(true);
    setReceived(0);
    Promise.all([import("./engine/stage"), import("./asset-source"), document.fonts.load('600 32px "Geist Mono"'), document.fonts.load('600 32px "Geist"')])
      .then(async ([{ Stage }, { browserAssets }]) => {
        abort.signal.throwIfAborted();
        const created = await Stage.create(
          {
            ...target,
            payload: data,
            frame: roomAt(data, Date.now(), true),
            copy: { kind: t.card.kind, open: t.card.isOpen, meta: (issue) => issueMeta(issue, lang) },
            source: browserAssets(abort.signal, (count) => {
              if (!abort.signal.aborted) setReceived((previous) => previous + count);
            }),
            still,
            onHover: setHover,
            onSelect: (next) => handlers.current.select(next),
            onThrow: setThrown,
            onArrange: setArrangement,
            onSpot: (next) => handlers.current.arrive(next),
            onCat: setCat,
            onPlant: setPlant,
            onDay: (day) => handlers.current.day(day),
            onAction: (action) => {
              if (action.do === "open") window.open(action.url.startsWith("/") ? href(action.url, lang) : action.url, "_blank", "noopener");
              else if (action.do === "sound") handlers.current.sound();
              else handlers.current.greet();
            },
            onRestored: restart,
          },
          abort.signal,
        );
        if (abort.signal.aborted) {
          created.dispose();
          return;
        }
        stage.current = created;
        setMusic(created.music);
        setReady(true);
      })
      .catch((error: unknown) => {
        if (abort.signal.aborted) return;
        console.error("[room] 3D view unavailable", error);
        if (error instanceof Error && error.cause === "webgl") {
          setTrouble("webgl");
          setPanel(true);
        } else setTrouble("download");
      });
    return () => {
      abort.abort();
      stage.current?.dispose();
      stage.current = null;
    };
    // 引擎只随首份数据或重试创建:后续更新走 stage.apply
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [hasData, attempt]);

  useEffect(() => {
    if (ready && data && frame) stage.current?.apply(data, frame);
  }, [ready, data, frame]);
  useEffect(() => stage.current?.setStill(paused), [ready, paused]);
  // 他换了件事做,刚才那句话就不作数了
  const mood = frame?.mood;
  useEffect(() => setLine(""), [mood]);
  useEffect(() => {
    if (!thrown) return;
    const timer = window.setTimeout(() => setThrown(null), NOTICE_MS);
    return () => window.clearTimeout(timer);
  }, [thrown]);
  // 他说完话就收起气泡
  useEffect(() => {
    if (selected?.kind !== "dev") return;
    const timer = window.setTimeout(() => setSelected(null), SPEECH_MS);
    return () => window.clearTimeout(timer);
  }, [selected]);
  useEffect(() => {
    if (!ready || !hint) return;
    const timer = window.setTimeout(() => setHint(null), HINT_MS);
    return () => window.clearTimeout(timer);
  }, [ready, hint]);
  // 窄屏上站位栏放不下:把当前这格滚到中间(抽屉收起后栏会重新出现,也要再滚一次)
  useEffect(() => {
    const row = dock.current;
    const current = row?.querySelector<HTMLElement>("[aria-current]");
    if (row && current) row.scrollTo({ left: current.offsetLeft - (row.clientWidth - current.offsetWidth) / 2 });
  }, [ready, spot, panel]);

  // 扔东西的反馈优先于悬停:手里的动作才是注意力所在
  const pinned = useMemo<RoomTarget | null>(() => {
    if (thrown) return { kind: thrown === "hit" ? "dev" : thrown === "cat" ? "cat" : "bin" };
    return hover ?? (selected?.kind === "issue" ? null : selected);
  }, [thrown, hover, selected]);
  useEffect(() => stage.current?.setPin(pinned), [ready, pinned]);
  const reading = selected?.kind === "issue" ? selected.n : null;
  useEffect(() => stage.current?.read(reading, reading === null ? null : cardBox.current), [ready, reading]);

  useEffect(() => {
    const [field, view, host] = [keyboard.current, canvas.current, root.current];
    if (!seated || !field || !view || !host) return;
    const hold = new AbortController();
    const { signal } = hold;
    holdKeyboard(field, view, signal);
    // 屏幕键盘盖住页面下半截时,把「站起来」抬到键盘上方
    const visible = window.visualViewport;
    const lift = () => {
      // 双指放大时可视区也会变小,那不是键盘
      const covered = visible && visible.scale < 1.05 ? window.innerHeight - visible.height - visible.offsetTop : 0;
      const up = covered > KEYBOARD_MIN;
      host.style.setProperty("--keyboard", up ? `${Math.round(covered)}px` : "0px");
      host.toggleAttribute("data-keyboard", up);
    };
    visible?.addEventListener("resize", lift, { signal });
    visible?.addEventListener("scroll", lift, { signal });
    return () => {
      hold.abort();
      host.style.removeProperty("--keyboard");
      host.removeAttribute("data-keyboard");
      // 输入框随起身消失,焦点交还画面
      if (document.activeElement === document.body) view.focus({ preventScroll: true });
    };
  }, [seated]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => handlers.current.key(event);
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  // ── 回放 ──
  useEffect(() => {
    if (!playing || !end) return;
    const speed = (end - start) / REPLAY_SECONDS / 1000;
    let last = performance.now();
    const timer = window.setInterval(() => {
      const at = performance.now();
      const step = Math.min(at - last, 250) * speed;
      last = at;
      setCursor((previous) => {
        const next = (previous ?? start) + step;
        return next >= end ? null : next;
      });
    }, REPLAY_TICK_MS);
    return () => window.clearInterval(timer);
  }, [playing, start, end]);
  useEffect(() => {
    if (cursor === null) setPlaying(false);
  }, [cursor]);

  const clock = useMemo(() => new Intl.DateTimeFormat(locale, { timeZone: "Asia/Shanghai", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hourCycle: "h23" }), [locale]);
  const calendar = useMemo(() => new Intl.DateTimeFormat(locale, { timeZone: "Asia/Shanghai", month: "2-digit", day: "2-digit" }), [locale]);
  const at = cursor ?? now;
  const stale = cursor === null && checked - now > STALE_MS;
  const doing = { line, cat, plant, song: tape?.playing ? tape.current.name : null };
  const about = selected && frame && data ? describe(selected, frame, data, lang, doing) : null;
  const card = selected?.kind === "dev" ? null : about;
  // 回放到它出现之前,或者刚被关掉:东西已经不在屋里,手里也就没有了
  const gone = selected !== null && data !== null && about === null;
  useEffect(() => {
    if (gone) setSelected(null);
  }, [gone]);
  // 卡片已经写明是什么,引线只留圆点标出是哪一个
  const carded = card !== null && selected !== null && pinned !== null && targetKey(selected) === targetKey(pinned);
  const tag = pinned && frame && data && (thrown || !carded) ? describe(pinned, frame, data, lang, doing) : null;
  const loaded = Math.min(1, received / assetBytes);
  const percent = Math.floor(loaded * 100);
  const phase = !data ? "repo" : loaded < 1 ? "assets" : "shaders";
  // 画面不动时纸扔不出去,换一句说得到做得到的
  const quiet: Partial<Record<Tip | "look", string>> = t.still;
  const hintText = hint && ((paused ? quiet[hint] : undefined) ?? (hint === "look" ? t.hint : t.tips[hint]));
  let spoken = "";
  if (trouble) spoken = trouble === "webgl" ? t.unsupported : t.offline;
  else if (!data) spoken = failed ? t.failed : "";
  else if (frame && cursor === null) spoken = t.mood[frame.mood];

  return (
    <div ref={root} className="room" data-ready={ready || undefined} data-reading={reading !== null || undefined} data-panel={(panel && data !== null) || undefined}>
      <img src={poster} className="room-poster" alt="" width={1920} height={1080} decoding="async" fetchPriority="high" />
      <canvas key={attempt} ref={canvas} className="room-canvas" role="application" aria-label={t.stageAria} tabIndex={ready ? 0 : -1} />

      <div className="room-pin" ref={pin} hidden aria-hidden="true">
        <p ref={label} className="room-glass">
          {tag?.code && !thrown && <span>{tag.code}</span>}
          {tag && (thrown ? t.thrown[thrown] : tag.title)}
        </p>
      </div>

      {/* 只在他换了状态或出错时播报;看得见的那行每分钟都在变 */}
      <p className="sr-only" role="status">
        {spoken}
      </p>

      <div className="room-ui">
        <header className="room-top">
          <a href={href("/", lang)} className="room-back" aria-label={t.home}>
            <ArrowLeft size={16} strokeWidth={1.7} aria-hidden />
            <span>FluxDown</span>
          </a>
          <div className="room-status">
            {frame && data ? (
              <>
                <strong>{t.mood[frame.mood]}</strong>
                <span>{describeReason(frame, data, lang)}</span>
              </>
            ) : failed ? (
              <>
                <strong>{t.failed}</strong>
                <button type="button" onClick={() => void load()}>
                  {t.retry}
                </button>
              </>
            ) : null}
            {trouble === "webgl" && <span>{t.unsupported}</span>}
            {trouble === "download" && (
              <>
                <span>{t.offline}</span>
                <button type="button" onClick={restart}>
                  {t.retry}
                </button>
              </>
            )}
          </div>
          {frame && (
            <time className="room-clock" data-stale={stale || undefined} dateTime={new Date(at).toISOString()}>
              {stale ? t.updated(timeAgo(new Date(now).toISOString(), lang)) : `${t.things.clock} ${clock.format(at)}`}
            </time>
          )}
          <div className="room-tools">
            {ready && (
              <>
                {tape && (
                  <button
                    type="button"
                    className="room-tool room-tool-text room-song"
                    style={toneStyle(tape)}
                    aria-haspopup="dialog"
                    aria-label={tape.playing ? `${t.music.title}: ${tape.current.name}` : t.music.title}
                    title={t.music.title}
                    onClick={(event) => {
                      const { left, top, width, height } = event.currentTarget.getBoundingClientRect();
                      setDeck({ open: true, from: { x: left + width / 2, y: top + height / 2 } });
                    }}
                  >
                    {tape.playing ? <Bars moving={!paused} /> : <ListMusic size={16} strokeWidth={1.6} aria-hidden />}
                    {tape.playing && <span>{tape.current.name}</span>}
                  </button>
                )}
                <button type="button" className="room-tool" aria-pressed={sound} onClick={() => toggleSound(!sound)} aria-label={t.controls.sound} title={t.controls.sound}>
                  {sound ? <Volume2 size={16} strokeWidth={1.6} aria-hidden /> : <VolumeX size={16} strokeWidth={1.6} aria-hidden />}
                </button>
                <button type="button" className="room-tool" onClick={() => setPaused((v) => !v)} aria-label={paused ? t.controls.play : t.controls.pause} title={paused ? t.controls.play : t.controls.pause}>
                  {paused ? <Play size={16} strokeWidth={1.6} aria-hidden /> : <Pause size={16} strokeWidth={1.6} aria-hidden />}
                </button>
              </>
            )}
            {data && (
              <button
                ref={toggle}
                type="button"
                className="room-tool room-tool-text"
                aria-label={t.controls.index}
                aria-expanded={panel}
                aria-controls="room-panel"
                onClick={() => (panel ? closePanel() : setPanel(true))}
              >
                <List size={16} strokeWidth={1.6} aria-hidden />
                <span>{t.controls.index}</span>
              </button>
            )}
          </div>
        </header>

        {children}

        {!ready && !trouble && (data || !failed) && (
          <div className="room-loading" role="progressbar" aria-label={t.loading[phase]} aria-valuemin={0} aria-valuemax={100} aria-valuenow={percent}>
            <strong>{percent}%</strong>
            <span>{t.loading[phase]}</span>
            {phase === "assets" && (
              <span className="room-loading-size">
                {((loaded * assetBytes) / 1e6).toFixed(1)} / {(assetBytes / 1e6).toFixed(1)} MB
              </span>
            )}
            <div className="room-loading-bar">
              <i style={{ transform: `scaleX(${loaded})` }} />
            </div>
          </div>
        )}

        <div ref={free} className="room-free" aria-live={cursor === null ? "polite" : "off"}>
          {card && (
            <div ref={cardBox} className="room-card room-glass">
              <button type="button" className="room-tool" onClick={dropCard} aria-label={reading === null ? t.controls.close : t.controls.putBack} title={reading === null ? t.controls.close : t.controls.putBack}>
                <X size={16} strokeWidth={1.6} aria-hidden />
              </button>
              {card.code && <span className="room-card-code">{card.code}</span>}
              <p>{card.title}</p>
              {card.meta && <span className="room-card-meta">{card.meta}</span>}
              {card.href && (
                <a href={card.href} target="_blank" rel="noopener">
                  {reading === null ? t.card.open : t.card.pickUp}
                  <ArrowUpRight size={15} strokeWidth={1.8} aria-hidden />
                </a>
              )}
            </div>
          )}
        </div>

        {ready && (
          <footer className="room-bottom">
            {seated ? (
              <div className="room-seat">
                <label className="room-type">
                  <span>{t.seatHint}</span>
                  <input
                    ref={keyboard}
                    type="text"
                    autoCapitalize="off"
                    autoComplete="off"
                    autoCorrect="off"
                    spellCheck={false}
                    enterKeyHint="go"
                    aria-label={t.typeLabel}
                    // 不受控:组字途中被 React 改写 value 会打断输入法
                    onKeyDown={(event) => {
                      if (stage.current && pressKey(stage.current, event.nativeEvent)) event.preventDefault();
                    }}
                    onInput={(event) => {
                      if (stage.current) inputText(stage.current, event.currentTarget, (event.nativeEvent as InputEvent).isComposing);
                    }}
                    onCompositionEnd={(event) => {
                      if (stage.current) commitText(stage.current, event.currentTarget);
                    }}
                  />
                </label>
                <button type="button" className="room-stand room-glass" title="Esc" aria-keyshortcuts="Escape" onClick={() => walk("room")}>
                  {t.controls.stand}
                </button>
              </div>
            ) : (
              hintText &&
              !card && (
                <p key={hint} className="room-hint">
                  {hintText}
                </p>
              )
            )}
            {/* 只在看得到满地纸的两个位置出现;窄屏上收成一个按钮,选项弹出来 */}
            {(spot === "room" || spot === "floor") && (
              <>
                <button type="button" className="room-fold room-glass" popoverTarget="room-paper">
                  {t.arrange.label}
                </button>
                <div ref={paper} id="room-paper" popover="auto" className="room-paper room-glass" role="group" aria-labelledby="room-paper-label">
                  <span id="room-paper-label">{t.arrange.label}</span>
                  <div className="room-row">
                    {ARRANGEMENTS.map((key) => (
                      <button
                        key={key}
                        type="button"
                        aria-pressed={arrangement === key}
                        onClick={() => {
                          setSelected(null);
                          stage.current?.arrange(key);
                          paper.current?.hidePopover();
                        }}
                      >
                        {t.arrange[key]}
                      </button>
                    ))}
                  </div>
                </div>
              </>
            )}
            <nav className="room-dock room-glass" aria-label={t.spots.label}>
              <div ref={dock} className="room-row">
                {DOCK.map((name, i) => (
                  <button
                    key={name}
                    type="button"
                    title={`${t.spots[name]} (${i + 1})`}
                    aria-keyshortcuts={name === "room" ? "1 0 Escape" : `${i + 1}`}
                    aria-current={spot === name || undefined}
                    onClick={() => walk(name)}
                  >
                    {t.spots[name]}
                  </button>
                ))}
              </div>
            </nav>
            {data && frame && (
              <div className="room-replay room-glass">
                <button
                  type="button"
                  className="room-tool"
                  onClick={() => {
                    if (!playing && cursor === null) setCursor(start);
                    setPlaying((v) => !v);
                  }}
                  aria-label={playing ? t.replay.stop : t.replay.play}
                  title={playing ? t.replay.stop : t.replay.play}
                >
                  {playing ? <Pause size={15} strokeWidth={1.6} aria-hidden /> : <Play size={15} strokeWidth={1.6} aria-hidden />}
                </button>
                <div className="room-timeline">
                  <Days commits={data.commits} start={start} end={end} day={frame.dayIndex} />
                  <input
                    type="range"
                    min={start}
                    max={end}
                    step={REPLAY_STEP}
                    value={Math.min(end, at)}
                    onChange={(event) => {
                      const value = Number(event.target.value);
                      setPlaying(false);
                      setCursor(value >= end - REPLAY_STEP ? null : value);
                    }}
                    aria-label={t.replay.slider}
                    aria-valuetext={clock.format(at)}
                  />
                </div>
                <div className="room-when">
                  <span className="room-day" aria-hidden="true">
                    {calendar.format(at)}
                  </span>
                  <button type="button" className="room-live" aria-pressed={cursor === null} onClick={() => setCursor(null)}>
                    {t.replay.live}
                  </button>
                </div>
              </div>
            )}
          </footer>
        )}
      </div>

      {data && frame && (
        <CoffeeOrder
          lang={lang}
          open={coffee.open}
          from={coffee.from}
          still={paused}
          commits={frame.commitsToday}
          commitsUrl={`${data.repo.url}/commits`}
          onClose={(paid) => {
            setCoffee((previous) => ({ ...previous, open: false }));
            canvas.current?.focus({ preventScroll: true });
            if (!paid) return;
            // 喝到咖啡,抬头道声谢
            stage.current?.greet();
            setLine(t.coffee.said);
            setSelected({ kind: "dev" });
          }}
        />
      )}
      {music && tape && deck && (
        <MusicDeck
          lang={lang}
          music={music}
          state={tape}
          open={deck.open}
          from={deck.from}
          still={paused}
          onPlay={() => {
            if (sound) music.play();
            else toggleSound(true);
          }}
          onClose={() => setDeck((previous) => previous && { ...previous, open: false })}
        />
      )}
      {panel && data && frame && <RoomPanel lang={lang} data={data} frame={frame} onPoint={setHover} onVisit={ready ? visit : null} onClose={closePanel} />}
    </div>
  );
}

/** 时间轴底下的逐日提交柱:`day`(含)之前亮,之后暗。横轴与滑块同一刻度,今天只占已过去的那一截。 */
const Days = memo(function Days({ commits, start, end, day }: { commits: readonly number[]; start: number; end: number; day: number }) {
  const bars = useMemo(() => {
    const counts = new Array<number>(ROOM_WINDOW_DAYS).fill(0);
    for (const at of commits) {
      const index = Math.floor((at - start) / DAY);
      if (index >= 0 && index < ROOM_WINDOW_DAYS) counts[index] += 1;
    }
    const most = Math.max(1, ...counts);
    // 开方压一压:某天提交特别多时,其余日子仍看得出高低;没有提交的日子留一条底
    return counts.map((n, i) => `M${i + 0.14} 1V${(0.92 - 0.92 * Math.sqrt(n / most)).toFixed(3)}H${i + 0.86}V1Z`);
  }, [commits, start]);
  return (
    <svg className="room-days" viewBox={`0 0 ${(end - start) / DAY} 1`} preserveAspectRatio="none" aria-hidden="true">
      <path className="room-days-past" d={bars.slice(0, day + 1).join("")} />
      <path d={bars.slice(day + 1).join("")} />
    </svg>
  );
});
