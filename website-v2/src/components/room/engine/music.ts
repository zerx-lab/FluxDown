import { withBase } from "@/lib/base";
import { OPENERS, coverAt, inOrder, shuffle, type RoomMusicPayload, type Track } from "@/lib/room-music";
import { Spectrum } from "./spectrum";
import { DEFAULT_TONE, toneOf, type Tone } from "./tone";

/** 连续这么多首都放不出来就停下,等用户再点播放 */
const MAX_FAILURES = 4;
/** 放过这么久(秒)再按上一首,是从头放这一首 */
const REWIND = 3;

export interface MusicState {
  /** 开场曲在前,之后是热歌榜 */
  tracks: readonly Track[];
  list: "idle" | "loading" | "ready" | "failed";
  current: Track;
  /** 用户要它响着;还在缓冲时也为 true */
  playing: boolean;
  /** 在等数据,暂时没有声音 */
  waiting: boolean;
  shuffle: boolean;
  /** 单曲循环 */
  repeat: boolean;
  /** 0..1 */
  volume: number;
  /** 这次放不出来的歌 */
  broken: ReadonlySet<number>;
  tone: Tone;
}

/** 音响里的歌:先按顺序放开场曲,之后从热歌榜里随机放;也可以点歌。状态不可变,变了就换新的。 */
export class Music {
  readonly spectrum = new Spectrum();
  /** 全程只用这一个元素:浏览器允许它发声后,换歌不再需要用户手势 */
  private audio: HTMLAudioElement | null = null;
  private gain: GainNode | null = null;
  /** 接下来依次放的歌 */
  private queue = OPENERS.slice(1).map((track) => track.id);
  /** 放过的歌,最近的在最后 */
  private readonly history: number[] = [];
  private failures = 0;
  /** 这首已经响过 */
  private heard = false;
  /** 这首中途断过,已经重新取过一次 */
  private rescued = false;
  private readonly listeners = new Set<() => void>();
  private state: MusicState = {
    tracks: OPENERS,
    list: "idle",
    current: OPENERS[0],
    playing: false,
    waiting: false,
    shuffle: true,
    repeat: false,
    volume: 0.7,
    broken: new Set(),
    tone: DEFAULT_TONE,
  };

  readonly get = (): MusicState => this.state;
  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  private set(patch: Partial<MusicState>): void {
    this.state = { ...this.state, ...patch };
    for (const listener of this.listeners) listener();
  }

  /** 已经放到第几秒 */
  get time(): number {
    return this.audio?.currentTime ?? 0;
  }

  get duration(): number {
    const { audio } = this;
    return audio && Number.isFinite(audio.duration) ? audio.duration : this.state.current.seconds;
  }

  /** 接上音频上下文;须在用户手势里调用,只调用一次。 */
  open(context: AudioContext): void {
    const audio = new Audio();
    // 网易云的音频允许跨域读取;不声明的话频谱全是零,接进上下文后也没有声音
    audio.crossOrigin = "anonymous";
    audio.addEventListener("play", () => this.set({ playing: true }));
    audio.addEventListener("playing", () => {
      this.failures = 0;
      this.heard = true;
      this.set({ waiting: false });
    });
    audio.addEventListener("waiting", () => this.set({ waiting: true }));
    // 耳机按键、来电等也会让它停下;放完一首时也会先报一次暂停
    audio.addEventListener("pause", () => {
      if (!audio.ended) this.set({ playing: false });
    });
    audio.addEventListener("ended", () => {
      if (this.state.repeat) this.start();
      else this.skip();
    });
    audio.addEventListener("error", () => this.fail());
    this.gain = new GainNode(context, { gain: this.state.volume ** 2 });
    context.createMediaElementSource(audio).connect(this.spectrum.open(context)).connect(this.gain).connect(context.destination);
    this.audio = audio;
    if ("mediaSession" in navigator) {
      navigator.mediaSession.setActionHandler("nexttrack", () => this.next());
      navigator.mediaSession.setActionHandler("previoustrack", () => this.previous());
    }
  }

  play(): void {
    this.failures = 0;
    void this.loadList();
    if (!this.audio) return;
    if (this.audio.error) this.skip();
    else if (this.audio.src) this.start();
    else this.load(this.state.current.id);
  }

  pause(): void {
    this.audio?.pause();
    this.set({ playing: false });
  }

  /** 点歌。声音还没打开时只是换好带子,等 `play`。 */
  select(id: number): void {
    this.failures = 0;
    if (id === this.state.current.id && !this.audio?.error) {
      if (this.audio?.src) this.start();
      return;
    }
    this.history.push(this.state.current.id);
    this.queue = this.state.shuffle ? this.queue.filter((queued) => queued !== id) : inOrder(this.ids(), id);
    this.load(id);
  }

  next(): void {
    this.failures = 0;
    this.skip();
  }

  previous(): void {
    this.failures = 0;
    const last = this.time > REWIND ? undefined : this.history.pop();
    if (last === undefined) {
      this.seek(0);
      if (this.audio?.src) this.start();
      return;
    }
    // 再按下一首还能回到这首
    this.queue.unshift(this.state.current.id);
    this.load(last);
  }

  seek(seconds: number): void {
    if (this.audio) this.audio.currentTime = seconds;
  }

  setVolume(volume: number): void {
    // 平方更接近耳朵听到的大小
    if (this.gain) this.gain.gain.setTargetAtTime(volume ** 2, this.gain.context.currentTime, 0.03);
    this.set({ volume });
  }

  setShuffle(on: boolean): void {
    this.set({ shuffle: on });
    this.queue = this.upcoming();
  }

  setRepeat(on: boolean): void {
    this.set({ repeat: on });
  }

  /** 取热歌榜;取到过或正在取时不重复。 */
  async loadList(): Promise<void> {
    if (this.state.list === "loading" || this.state.list === "ready") return;
    this.set({ list: "loading" });
    try {
      const res = await fetch(withBase("/api/room-music"));
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const { tracks }: RoomMusicPayload = await res.json();
      this.set({ tracks: [...OPENERS, ...tracks], list: "ready" });
      const { current } = this.state;
      // 还没放的开场曲先放完
      if (this.state.shuffle) this.queue.push(...shuffle(tracks.map((track) => track.id), current.id));
      else this.queue = this.upcoming();
    } catch (error) {
      console.error("[room] music list failed", error);
      this.set({ list: "failed" });
    }
  }

  private ids(): number[] {
    return this.state.tracks.map((track) => track.id);
  }

  private upcoming(): number[] {
    const { shuffle: random, current } = this.state;
    return random ? shuffle(this.ids(), current.id) : inOrder(this.ids(), current.id);
  }

  private skip(): void {
    // 上次没取到榜单,放完一轮开场曲再试
    if (this.queue.length === 0) {
      void this.loadList();
      this.queue = this.upcoming();
    }
    const id = this.queue.shift();
    if (id === undefined) return;
    this.history.push(this.state.current.id);
    this.load(id);
  }

  private load(id: number): void {
    const track = this.state.tracks.find((each) => each.id === id);
    if (!track) return;
    this.heard = this.rescued = false;
    const broken = new Set(this.state.broken);
    broken.delete(id);
    this.set({ current: track, broken });
    void this.paint(track);
    const { audio } = this;
    if (!audio) return;
    audio.src = withBase(`/api/room-music?id=${id}`);
    this.set({ waiting: true });
    if ("mediaSession" in navigator) {
      const artwork = track.cover ? [{ src: coverAt(track.cover, 512), sizes: "512x512", type: "image/jpeg" }] : [];
      navigator.mediaSession.metadata = new MediaMetadata({ title: track.name, artist: track.artist, artwork });
    }
    this.start();
  }

  private start(): void {
    this.audio?.play().catch((error: unknown) => {
      // 加载中被暂停或换歌是 AbortError;放不出来的歌由 error 事件处理
      if (error instanceof DOMException && (error.name === "AbortError" || error.name === "NotSupportedError")) return;
      console.error("[room] music playback failed", error);
      this.set({ playing: false, waiting: false });
    });
  }

  private fail(): void {
    const { audio, heard, rescued } = this;
    const { current, broken, playing } = this.state;
    if (audio && heard && !rescued) {
      // 音频地址带时效,跳转或停久了再放都可能断:重新取一次,从断掉的地方接着放
      const at = audio.currentTime;
      this.rescued = true;
      audio.src = withBase(`/api/room-music?id=${current.id}`);
      audio.currentTime = at;
      if (playing) this.start();
      return;
    }
    console.warn("[room] track unavailable", current.id, audio?.error?.message);
    this.set({ broken: new Set(broken).add(current.id) });
    if (++this.failures < MAX_FAILURES) this.skip();
    else this.set({ playing: false, waiting: false });
  }

  private async paint(track: Track): Promise<void> {
    let tone = DEFAULT_TONE;
    if (track.cover) {
      try {
        tone = await toneOf(coverAt(track.cover, 64));
      } catch (error) {
        console.warn("[room] cover unavailable", track.id, error);
      }
    }
    if (this.state.current === track) this.set({ tone });
  }

  dispose(): void {
    this.listeners.clear();
    this.audio?.pause();
    this.audio?.removeAttribute("src");
    if (this.audio && "mediaSession" in navigator) {
      navigator.mediaSession.metadata = null;
      navigator.mediaSession.setActionHandler("nexttrack", null);
      navigator.mediaSession.setActionHandler("previoustrack", null);
    }
    this.audio = null;
  }
}
