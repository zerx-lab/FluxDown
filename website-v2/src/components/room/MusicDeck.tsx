/**
 * 音响的选歌面板:点了矮柜上的音响就从那儿展开。左边是正在转的卡带、频谱与播放控制,右边是歌单。
 * 颜色取自当前歌的封面。样式在 MusicStyles.astro。
 */
import { useDeferredValue, useEffect, useMemo, useRef, useState, useSyncExternalStore, type CSSProperties } from "react";
import { ArrowUpRight, Pause, Play, Repeat1, Search, Shuffle, SkipBack, SkipForward, Volume2, X } from "lucide-react";
import { room } from "@/i18n/messages/room";
import type { Lang } from "@/i18n/config";
import { coverAt, findTracks, type Track } from "@/lib/room-music";
import type { Music, MusicState } from "./engine/music";

/** 频谱每根柱子的格数 */
const CELLS = 14;
/** 峰值每帧回落多少 */
const FALL = 0.008;
/** 画面停着时,磁带余量隔这么久更新一次 */
const STILL_MS = 500;
const CLOCK_MS = 250;

const never = () => () => {};

/** 订阅播放器;屋子还没搭好时为 null。 */
export function useMusic(music: Music | null): MusicState | null {
  return useSyncExternalStore(music?.subscribe ?? never, () => music?.get() ?? null, () => null);
}

/** 当前歌的代表色,写到用 `--tone` 的节点上。 */
export const toneStyle = ({ tone }: MusicState): CSSProperties => ({ "--tone": `rgb(${tone.map((channel) => Math.round(channel * 255)).join(" ")})` }) as CSSProperties;

const clock = (seconds: number) => `${Math.floor(seconds / 60)}:${String(Math.floor(seconds % 60)).padStart(2, "0")}`;

interface Props {
  lang: Lang;
  music: Music;
  state: MusicState;
  open: boolean;
  /** 从窗口里的哪个位置展开;null 从中间展开 */
  from: { x: number; y: number } | null;
  /** 画面已暂停或系统要求减少动态效果 */
  still: boolean;
  /** 打开屋里的声音并开始放 */
  onPlay(): void;
  onClose(): void;
}

export default function MusicDeck({ lang, music, state, open, from, still, onPlay, onClose }: Props) {
  const t = room[lang].music;
  const { current, playing, waiting, volume } = state;
  const dialog = useRef<HTMLDialogElement>(null);
  const key = useRef<HTMLButtonElement>(null);
  /** 按下时就在面板外面,松手才算点了外面:从里面拖出去不会误关 */
  const outside = useRef(false);

  useEffect(() => {
    const node = dialog.current;
    if (!node) return;
    if (open && !node.open) {
      node.showModal();
      // 浏览器默认聚焦第一个能聚焦的,那是个外链
      key.current?.focus({ preventScroll: true });
      void music.loadList();
    } else if (!open && node.open) node.close();
  }, [open, music]);

  const origin = from ? { "--from-x": `calc(${Math.round(from.x)}px - 50vw)`, "--from-y": `calc(${Math.round(from.y)}px - 50dvh)` } : {};
  return (
    <dialog
      ref={dialog}
      className="room-music"
      aria-labelledby="room-music-title"
      data-still={still || undefined}
      data-turning={(playing && !waiting) || undefined}
      style={{ ...toneStyle(state), ...origin }}
      onPointerDown={(event) => {
        outside.current = event.target === event.currentTarget;
      }}
      onClick={(event) => {
        if (outside.current && event.target === event.currentTarget) event.currentTarget.close();
      }}
      onClose={onClose}
    >
      <div className="music">
        <section className="music-deck">
          <Stage music={music} track={current} active={open} still={still} />
          <div className="music-now" aria-live="polite">
            <strong>{current.name}</strong>
            <span>
              {current.artist}
              <a href={`https://music.163.com/#/song?id=${current.id}`} target="_blank" rel="noopener">
                {t.source}
                <ArrowUpRight size={13} strokeWidth={1.8} aria-hidden />
              </a>
            </span>
          </div>
          <Progress key={current.id} music={music} active={open} label={t.seek} />
          <div className="music-keys">
            <button type="button" className="room-tool" aria-pressed={state.shuffle} onClick={() => music.setShuffle(!state.shuffle)} aria-label={t.shuffle} title={t.shuffle}>
              <Shuffle size={17} strokeWidth={1.7} aria-hidden />
            </button>
            <button type="button" className="room-tool" onClick={() => music.previous()} aria-label={t.previous} title={t.previous}>
              <SkipBack size={19} strokeWidth={1.7} fill="currentColor" aria-hidden />
            </button>
            <button ref={key} type="button" className="music-play" aria-busy={(playing && waiting) || undefined} onClick={() => (playing ? music.pause() : onPlay())} aria-label={playing ? t.pause : t.play} title={playing ? t.pause : t.play}>
              {playing ? <Pause size={22} strokeWidth={0} fill="currentColor" aria-hidden /> : <Play size={22} strokeWidth={0} fill="currentColor" aria-hidden />}
            </button>
            <button type="button" className="room-tool" onClick={() => music.next()} aria-label={t.next} title={t.next}>
              <SkipForward size={19} strokeWidth={1.7} fill="currentColor" aria-hidden />
            </button>
            <button type="button" className="room-tool" aria-pressed={state.repeat} onClick={() => music.setRepeat(!state.repeat)} aria-label={t.repeat} title={t.repeat}>
              <Repeat1 size={17} strokeWidth={1.7} aria-hidden />
            </button>
          </div>
          <label className="music-volume">
            <Volume2 size={16} strokeWidth={1.6} aria-hidden />
            <input
              type="range"
              min={0}
              max={1}
              step={0.01}
              value={volume}
              style={{ "--fill": `${volume * 100}%` } as CSSProperties}
              onChange={(event) => music.setVolume(Number(event.target.value))}
              aria-label={t.volume}
              aria-valuetext={`${Math.round(volume * 100)}%`}
            />
          </label>
        </section>

        <Shelf
          lang={lang}
          state={state}
          active={open}
          still={still}
          onRetry={() => void music.loadList()}
          onPick={(id) => {
            music.select(id);
            onPlay();
          }}
        />

        <button type="button" className="room-tool music-close" onClick={() => dialog.current?.close()} aria-label={room[lang].controls.close} title={room[lang].controls.close}>
          <X size={16} strokeWidth={1.6} aria-hidden />
        </button>
      </div>
    </dialog>
  );
}

/** 频谱前面一盘卡带。频谱、低音的晃动与磁带余量逐帧直接写进节点,不经过 React。 */
function Stage({ music, track, active, still }: { music: Music; track: Track; active: boolean; still: boolean }) {
  const box = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const [host, view] = [box.current, canvas.current];
    const context = view?.getContext("2d");
    if (!active || !host || !view || !context) return;
    const { spectrum } = music;
    const peaks = new Float32Array(spectrum.levels.length);
    const resize = () => {
      const ratio = Math.min(2, window.devicePixelRatio || 1);
      view.width = Math.round(view.clientWidth * ratio);
      view.height = Math.round(view.clientHeight * ratio);
      paint();
    };
    const paint = () => {
      const { width, height } = view;
      const [column, row] = [width / peaks.length, height / CELLS];
      context.clearRect(0, 0, width, height);
      context.fillStyle = `rgb(${music
        .get()
        .tone.map((channel) => Math.round(channel * 255))
        .join(" ")})`;
      peaks.forEach((peak, i) => {
        const level = spectrum.levels[i];
        peaks[i] = Math.max(level, peak - FALL);
        const [lit, cap] = [Math.round(level * CELLS), Math.round(peaks[i] * CELLS) - 1];
        for (let cell = 0; cell < CELLS; cell++) {
          context.globalAlpha = cell === cap ? 1 : cell < lit ? 0.45 + (0.5 * cell) / CELLS : 0.07;
          context.fillRect(i * column + column * 0.14, height - (cell + 1) * row + row * 0.2, column * 0.72, row * 0.6);
        }
      });
      host.style.setProperty("--bass", spectrum.bass.toFixed(3));
      host.style.setProperty("--beat", spectrum.beat.toFixed(3));
      host.style.setProperty("--played", Math.min(1, music.time / (music.duration || 1)).toFixed(4));
    };
    const sizer = new ResizeObserver(resize);
    sizer.observe(view);
    if (still) {
      const timer = window.setInterval(paint, STILL_MS);
      return () => {
        sizer.disconnect();
        window.clearInterval(timer);
      };
    }
    let handle = requestAnimationFrame(function tick() {
      paint();
      handle = requestAnimationFrame(tick);
    });
    return () => {
      sizer.disconnect();
      cancelAnimationFrame(handle);
    };
  }, [music, active, still]);

  return (
    <div ref={box} className="music-stage">
      <canvas ref={canvas} aria-hidden="true" />
      {/* 换一首就弹出旧带子、推进新的 */}
      <Cassette key={track.id} track={track} />
    </div>
  );
}

const REELS = [
  { side: "left", x: 112 },
  { side: "right", x: 208 },
] as const;

/** 和屋里同一种画法的卡带:深色墨线、两块平涂的光,标签是专辑封面。 */
function Cassette({ track }: { track: Track }) {
  return (
    <svg className="music-tape" viewBox="0 0 320 204" aria-hidden="true">
      <defs>
        <clipPath id="music-shell">
          <rect x="4" y="4" width="312" height="196" rx="16" />
        </clipPath>
        <clipPath id="music-label">
          <rect x="24" y="20" width="272" height="128" rx="8" />
        </clipPath>
        <clipPath id="music-window">
          <rect x="76" y="70" width="168" height="54" rx="27" />
        </clipPath>
      </defs>
      <rect className="tape-shell" x="4" y="4" width="312" height="196" rx="16" />
      <g clipPath="url(#music-shell)">
        <path className="tape-neon" d="M0 0H11V204H0Z" />
        <path className="tape-lamp" d="M309 0H320V204H309Z" />
      </g>
      <g clipPath="url(#music-label)">
        <rect className="tape-blank" x="24" y="20" width="272" height="128" />
        {track.cover && <image href={coverAt(track.cover, 400)} x="24" y="-52" width="272" height="272" preserveAspectRatio="xMidYMid slice" />}
        <rect className="tape-paper" x="24" y="20" width="272" height="36" />
        <text className="tape-side" x="36" y="45">
          A
        </text>
        <text className="tape-title" x="58" y="44">
          {track.name}
        </text>
      </g>
      <rect className="tape-frame" x="24" y="20" width="272" height="128" rx="8" />
      <rect className="tape-window" x="76" y="70" width="168" height="54" rx="27" />
      <g clipPath="url(#music-window)">
        {REELS.map(({ side, x }) => (
          <circle key={side} className={`tape-pack tape-pack-${side}`} cx={x} cy="97" r="46" />
        ))}
      </g>
      {REELS.map(({ side, x }) => (
        <g key={side} className="tape-reel">
          <circle cx={x} cy="97" r="17" />
          <path d={`M${x} 82V89M${x} 105V112M${x - 13} 89.500L${x - 7} 93M${x + 7} 101L${x + 13} 104.500M${x - 13} 104.500L${x - 7} 101M${x + 7} 93L${x + 13} 89.500`} />
        </g>
      ))}
      <path className="tape-foot" d="M72 200L82 162H238L248 200Z" />
      {[104, 136, 184, 216].map((x) => (
        <circle key={x} className="tape-hole" cx={x} cy="183" r="5" />
      ))}
      {[
        [16, 16],
        [304, 16],
        [16, 188],
        [304, 188],
      ].map(([x, y]) => (
        <circle key={`${x},${y}`} className="tape-screw" cx={x} cy={y} r="3.500" />
      ))}
    </svg>
  );
}

function Progress({ music, active, label }: { music: Music; active: boolean; label: string }) {
  const input = useRef<HTMLInputElement>(null);
  const [time, setTime] = useState(music.time);
  /** 拖着的位置;松手才跳过去,免得沿途每一处都去取音频 */
  const [drag, setDrag] = useState<number | null>(null);

  useEffect(() => {
    if (!active) return;
    const read = () => setTime(music.time);
    read();
    const timer = window.setInterval(read, CLOCK_MS);
    return () => window.clearInterval(timer);
  }, [music, active]);
  useEffect(() => {
    const node = input.current;
    if (!node) return;
    // React 的 onChange 是 input 事件;原生 change 在松手或按键后才来
    const commit = () => {
      music.seek(Number(node.value));
      setTime(Number(node.value));
      setDrag(null);
    };
    node.addEventListener("change", commit);
    return () => node.removeEventListener("change", commit);
  }, [music]);

  const { duration } = music;
  const at = Math.min(drag ?? time, duration);
  return (
    <div className="music-progress">
      <span aria-hidden="true">{clock(at)}</span>
      <input
        ref={input}
        type="range"
        min={0}
        max={Math.max(1, duration)}
        step={1}
        value={at}
        style={{ "--fill": `${(at / Math.max(1, duration)) * 100}%` } as CSSProperties}
        onChange={(event) => setDrag(Number(event.target.value))}
        aria-label={label}
        aria-valuetext={`${clock(at)} / ${clock(duration)}`}
      />
      <span aria-hidden="true">{clock(duration)}</span>
    </div>
  );
}

interface ShelfProps {
  lang: Lang;
  state: MusicState;
  active: boolean;
  still: boolean;
  onPick(id: number): void;
  onRetry(): void;
}

function Shelf({ lang, state, active, still, onPick, onRetry }: ShelfProps) {
  const t = room[lang].music;
  const { tracks, current, broken, list, playing } = state;
  const rows = useRef<HTMLOListElement>(null);
  const [query, setQuery] = useState("");
  const wanted = useDeferredValue(query);
  const found = useMemo(() => findTracks(tracks, wanted), [tracks, wanted]);

  // 打开时滚到正在放的那首
  useEffect(() => {
    const row = rows.current;
    const on = active ? row?.querySelector<HTMLElement>("[aria-current]") : null;
    if (row && on) row.scrollTop = on.offsetTop - (row.clientHeight - on.offsetHeight) / 2;
  }, [active, list]);

  return (
    <section className="music-shelf">
      <h2 id="room-music-title">{t.title}</h2>
      <label className="music-search">
        <Search size={15} strokeWidth={1.8} aria-hidden />
        <input type="search" value={query} onChange={(event) => setQuery(event.target.value)} placeholder={t.search} aria-label={t.search} autoComplete="off" spellCheck={false} enterKeyHint="search" />
      </label>
      <ol ref={rows} className="music-list">
        {found.map((track) => {
          const on = track.id === current.id;
          return (
            <li key={track.id}>
              <button type="button" aria-current={on || undefined} data-broken={broken.has(track.id) || undefined} onClick={() => onPick(track.id)}>
                <span className="music-cover">
                  {track.cover && <img src={coverAt(track.cover, 88)} alt="" width={44} height={44} loading="lazy" decoding="async" />}
                  {on && <Bars moving={playing && !still} />}
                </span>
                <span className="music-name">
                  <strong>{track.name}</strong>
                  <span>{broken.has(track.id) ? t.broken : track.artist}</span>
                </span>
                <span className="music-length">{clock(track.seconds)}</span>
              </button>
            </li>
          );
        })}
      </ol>
      <p className="music-note" role="status">
        {list === "loading" && t.loading}
        {list === "failed" && (
          <>
            {t.failed}{" "}
            <button type="button" onClick={onRetry}>
              {room[lang].retry}
            </button>
          </>
        )}
        {list === "ready" && (found.length === 0 ? t.none : t.count(found.length))}
      </p>
    </section>
  );
}

/** 四根跳动的小柱子:这首正在放。 */
export function Bars({ moving }: { moving: boolean }) {
  return (
    <i className="music-bars" data-moving={moving || undefined} aria-hidden="true">
      <b />
      <b />
      <b />
      <b />
    </i>
  );
}
