/**
 * 首页的粒子猫:平时跟着鼠标在页面上走,点它就散成粒子,拼出左右两处去处。
 *
 * - 平时画布只有猫身边一小块,随猫移动,`pointer-events: none`;点击在捕获阶段按猫的轮廓判定,
 *   压在按钮等小控件上时让给控件,不挡页面操作。
 * - 引导是原生 `<dialog>`,左右两半是真正的链接;WebGL2 不可用时仍可打开与跳转。
 * - 触屏、关闭跟随或 `prefers-reduced-motion` 时猫待在左下角的按钮上;后者不播放任何动画,只画静帧。
 * - 睡熟、页面隐藏时停帧。
 */
import { loadActivity, readActivityCache } from "@/lib/activity-client";
import { formatCompactNumber, type ActivityPayload } from "@/lib/activity";
import { withBase } from "@/lib/base";
import { roomAt, type RoomPayload } from "@/lib/room";
import { resolvePalette } from "@/scripts/particle-stage";
import catUrl from "./cat.bin?url";
import { CatMind, type Point } from "./cat-mind";
import { CatPose, parseCat, type Weights } from "./cat-pose";
import { clamp, damp, smoothstep } from "./math";
import { Renderer, TRAIL, type Frame } from "./renderer";

/** 平时的画布:猫站在 (ANCHOR_X, ANCHOR_Y),四周留给尾迹 */
const BOX = { width: 620, height: 460, x: 310, y: 300 } as const;
const TRAIL_STEP = 0.025;
const DARK_ACCENT = [0.28, 0.545, 0.97] as const;
/** 离场动画多久后跳转 */
const LEAVE_MS = 620;
/** 刚展开的一小段时间不接受选择:双击猫不该直接跳走 */
const GUARD_MS = 450;
const MET_KEY = "fd:cat:met";
const STAY_KEY = "fd:cat:stay";

type Mode = "roam" | "open" | "closing" | "leaving";
type Side = 0 | 1;

function remembered(key: string): boolean {
  try {
    return window.localStorage.getItem(key) === "1";
  } catch {
    return false;
  }
}

function remember(key: string, on: boolean): void {
  try {
    if (on) window.localStorage.setItem(key, "1");
    else window.localStorage.removeItem(key);
  } catch {
    // 隐私模式:只在本次访问内有效
  }
}

function required<T extends Element>(root: ParentNode, selector: string): T {
  const found = root.querySelector<T>(selector);
  if (!found) throw new Error(`companion: missing ${selector}`);
  return found;
}

/** 最近走过的位置,每 25 毫秒存一个,插值成相对现在的偏移。 */
class Trail {
  readonly offsets = new Float32Array(TRAIL * 2);
  private readonly past = new Float32Array(TRAIL * 2);
  private elapsed = 0;

  reset(x: number, y: number): void {
    for (let i = 0; i < TRAIL; i++) this.past.set([x, y], i * 2);
    this.offsets.fill(0);
  }

  /** 页面滚动时,走过的路跟着页面走 */
  shift(dy: number): void {
    for (let i = 0; i < TRAIL; i++) this.past[i * 2 + 1] += dy;
  }

  step(dt: number, x: number, y: number): void {
    this.elapsed += dt;
    while (this.elapsed >= TRAIL_STEP) {
      this.elapsed -= TRAIL_STEP;
      this.past.copyWithin(2, 0, (TRAIL - 1) * 2);
      this.past.set([x, y], 0);
    }
    const blend = 1 - this.elapsed / TRAIL_STEP;
    for (let i = 1; i < TRAIL; i++) {
      for (const [axis, now] of [[0, x], [1, y]] as const) {
        const near = this.past[(i - 1) * 2 + axis];
        this.offsets[i * 2 + axis] = near + (this.past[i * 2 + axis] - near) * blend - now;
      }
    }
  }
}

class Companion {
  private readonly canvas: HTMLCanvasElement;
  private readonly hint: HTMLElement;
  private readonly dock: HTMLButtonElement;
  private readonly dialog: HTMLDialogElement;
  private readonly links: readonly [HTMLAnchorElement, HTMLAnchorElement];
  private readonly figures: readonly [HTMLElement, HTMLElement];
  private readonly perch: HTMLElement;
  private readonly toggle: HTMLButtonElement;

  private readonly hovering = window.matchMedia("(hover: hover) and (pointer: fine)");
  private readonly reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
  private stay = remembered(STAY_KEY);
  private met = remembered(MET_KEY);

  private renderer: Renderer | null = null;
  private pose: CatPose | null = null;
  private palette = resolvePalette();
  private readonly mind: CatMind;
  private readonly trail = new Trail();

  private mode: Mode = "roam";
  private raf = 0;
  private last = 0;
  private time = 0;
  private scrollY = window.scrollY;
  /** 鼠标的视口位置;还没动过时为 `null` */
  private pointer: Point | null = null;
  private pressed: Point | null = null;
  private hot = false;

  private scatter = 1;
  private hover = 0;
  private night = 0;
  private flight = 0;
  private assemble = 0;
  private grow = 0;
  private clock = 0;
  private hasDays = false;
  private side: Side | null = null;
  private readonly focus: [number, number] = [0, 0];
  private readonly posture = { heading: 0, yaw: 0, pitch: 0 };
  private places: [[number, number, number], [number, number, number]] = [
    [0, 0, 1],
    [0, 0, 1],
  ];
  private seat: [number, number, number] = [0, 0, 1];
  private leaveTimer = 0;
  private openedAt = 0;

  constructor(private readonly root: HTMLElement) {
    this.canvas = required(root, "[data-cat-canvas]");
    this.hint = required(root, "[data-cat-hint]");
    this.dock = required(root, "[data-cat-dock]");
    this.dialog = required(root, "[data-guide]");
    this.links = [required(root, "[data-guide-link='0']"), required(root, "[data-guide-link='1']")];
    this.figures = [required(root, "[data-guide-figure='0']"), required(root, "[data-guide-figure='1']")];
    this.perch = required(root, "[data-guide-perch]");
    this.toggle = required(root, "[data-guide-toggle]");
    this.mind = new CatMind(this.scale);
    this.dock.hidden = false;
    this.settle();
    this.listen();
  }

  /** 载入粒子数据并开始绘制;失败时按钮上改显示图标,引导照常可用。 */
  async awaken(): Promise<void> {
    const gl = this.canvas.getContext("webgl2", { alpha: true, antialias: false, depth: false, premultipliedAlpha: true, powerPreference: "low-power" });
    if (!gl) {
      this.root.dataset.plain = "";
      return;
    }
    try {
      const response = await fetch(catUrl);
      if (!response.ok) throw new Error(`cat.bin: HTTP ${response.status}`);
      const data = parseCat(await response.arrayBuffer());
      const modest = !this.hovering.matches || navigator.hardwareConcurrency <= 4;
      this.pose = new CatPose(data);
      this.renderer = new Renderer(gl, data, modest ? 0.6 : 1);
    } catch (error) {
      this.root.dataset.plain = "";
      throw error;
    }
    this.canvas.addEventListener("webglcontextlost", () => {
      this.renderer = null;
      this.root.dataset.plain = "";
      if (this.mode === "closing") this.finish();
    });
    const cached = readActivityCache();
    if (cached) this.useActivity(cached.data);
    if (this.reduced.matches) this.scatter = 0;
    this.night = this.palette.dark ? 1 : 0;
    this.fit();
    this.wake();
  }

  // ── 状态 ──

  private get following(): boolean {
    return this.hovering.matches && !this.reduced.matches && !this.stay;
  }

  /** 平时一个模型单位多少像素:站着约 100 像素高 */
  private get scale(): number {
    return this.hovering.matches ? 148 : 112;
  }

  private settle(): void {
    const { following, mind } = this;
    this.root.toggleAttribute("data-docked", !following);
    const box = this.dock.getBoundingClientRect();
    if (!following || !this.pointer) mind.settle({ x: box.left + box.width / 2, y: box.bottom - 10 }, this.scale);
    this.trail.reset(mind.x, mind.y);
    this.toggle.hidden = !this.hovering.matches || this.reduced.matches;
    this.toggle.textContent = (this.stay ? this.toggle.dataset.follow : this.toggle.dataset.stay) ?? "";
  }

  private hits(x: number, y: number): boolean {
    const { mind, scale } = this;
    return this.renderer !== null && this.mode === "roam" && Math.hypot(x - mind.x, y - (mind.y - scale * 0.36)) < scale * 0.42;
  }

  /** 猫压在按钮、输入框等小控件上时,点击归控件;整块的卡片与分区链接让给猫。 */
  private claims(event: MouseEvent): boolean {
    if (event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return false;
    if (!this.hits(event.clientX, event.clientY) || !(event.target instanceof Element)) return false;
    if (event.target.closest("dialog, [role='dialog'], .site-header")) return false;
    const control = event.target.closest("a, button, input, textarea, select, label, summary, [role='button'], [role='tab']");
    return !control || control.getBoundingClientRect().height > this.scale * 0.9;
  }

  private setHot(hot: boolean): void {
    if (hot === this.hot) return;
    this.hot = hot;
    document.documentElement.style.cursor = hot ? "pointer" : "";
  }

  private listen(): void {
    window.addEventListener(
      "pointermove",
      (event) => {
        if (event.pointerType === "touch") return;
        this.pointer = { x: event.clientX, y: event.clientY };
        this.setHot(this.claims(event));
        if (this.hot || !this.mind.asleep) this.mind.rouse();
        this.wake();
      },
      { passive: true },
    );
    window.addEventListener(
      "pointerdown",
      (event) => {
        this.pressed = this.claims(event) ? { x: event.clientX, y: event.clientY } : null;
        // 首屏粒子舞台也监听按下:点猫时不触发
        if (this.pressed) event.stopPropagation();
      },
      true,
    );
    window.addEventListener(
      "click",
      (event) => {
        const { pressed } = this;
        this.pressed = null;
        if (!pressed || Math.hypot(event.clientX - pressed.x, event.clientY - pressed.y) > 8) return;
        event.preventDefault();
        event.stopPropagation();
        this.open();
      },
      true,
    );
    window.addEventListener("scroll", () => this.wake(), { passive: true });
    window.addEventListener("resize", () => {
      if (!this.following) this.settle();
      this.fit();
      this.wake();
    });
    window.addEventListener("theme-change", () => {
      this.palette = resolvePalette();
      this.wake();
    });
    document.addEventListener("visibilitychange", () => this.wake());
    for (const query of [this.hovering, this.reduced]) {
      query.addEventListener("change", () => {
        this.settle();
        this.wake();
      });
    }

    this.dock.addEventListener("click", () => this.open());
    this.toggle.addEventListener("click", () => {
      this.stay = !this.stay;
      remember(STAY_KEY, this.stay);
      this.settle();
      this.wake();
    });
    required(this.dialog, "[data-guide-close]").addEventListener("click", () => this.close());
    this.dialog.addEventListener("cancel", (event) => {
      event.preventDefault();
      this.close();
    });
    // 浏览器可能不经 cancel 直接关闭(连按 Esc)
    this.dialog.addEventListener("close", () => this.finish());
    this.dialog.addEventListener("keydown", (event) => {
      if (event.key === "ArrowLeft") this.links[0].focus();
      else if (event.key === "ArrowRight") this.links[1].focus();
      else return;
      event.preventDefault();
    });
    this.links.forEach((link, index) => {
      const side: Side = index === 0 ? 0 : 1;
      link.addEventListener("pointerenter", () => this.attend(side));
      link.addEventListener("pointerleave", () => this.attend(null));
      link.addEventListener("focus", () => {
        if (link.matches(":focus-visible")) this.attend(side);
      });
      link.addEventListener("blur", () => this.attend(null));
      link.addEventListener("click", (event) => {
        if (event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
        if (performance.now() - this.openedAt < GUARD_MS) event.preventDefault();
        else if (this.renderer && !this.reduced.matches) {
          event.preventDefault();
          this.leave(side);
        }
      });
    });
    // 从前进后退缓存回来时,页面还停在离场的那一刻
    window.addEventListener("pageshow", (event) => {
      if (event.persisted && this.dialog.open) this.dialog.close();
    });
  }

  private attend(side: Side | null): void {
    if (this.mode === "leaving") return;
    this.side = side;
    if (side === null) delete this.dialog.dataset.side;
    else this.dialog.dataset.side = String(side);
    this.wake();
  }

  // ── 引导 ──

  private open(): void {
    if (this.dialog.open) return;
    const { dialog, mind } = this;
    this.mode = "open";
    this.openedAt = performance.now();
    this.clock = this.flight = this.assemble = this.grow = 0;
    this.side = null;
    this.focus.fill(0);
    Object.assign(this.posture, { heading: mind.heading, yaw: mind.yaw, pitch: mind.pitch });
    this.setHot(false);
    this.hint.hidden = true;
    if (!this.met) {
      this.met = true;
      remember(MET_KEY, true);
    }
    this.radiate(mind.x, mind.y - this.scale * 0.36);
    dialog.showModal();
    // 模态对话框在顶层,画布要跟进去才画得到它上面;移动节点不丢 WebGL 上下文
    required(dialog, "[data-guide-stage]").append(this.canvas);
    this.fit();
    if (this.reduced.matches) this.flight = this.assemble = this.grow = 1;
    this.wake();
    loadActivity().then(
      (data) => this.useActivity(data),
      (error: unknown) => console.warn("[companion] activity", error),
    );
    this.loadRoom().catch((error: unknown) => console.warn("[companion] room", error));
  }

  /** 展开、收起与离场的光都以这一点为圆心 */
  private radiate(x: number, y: number): void {
    this.dialog.style.setProperty("--x", `${x}px`);
    this.dialog.style.setProperty("--y", `${y}px`);
  }

  private close(): void {
    if (this.mode !== "open") return;
    this.mode = "closing";
    this.attend(null);
    this.radiate(this.mind.x, this.mind.y - this.scale * 0.36);
    this.dialog.dataset.closing = "";
    if (this.renderer && !this.reduced.matches) this.wake();
    else window.setTimeout(() => this.finish(), 200);
  }

  private leave(side: Side): void {
    if (this.mode !== "open") return;
    this.attend(side);
    this.mode = "leaving";
    this.clock = 0;
    const [x, y] = this.places[side];
    this.radiate(x, y);
    this.dialog.dataset.leaving = String(side);
    this.wake();
    this.leaveTimer = window.setTimeout(() => {
      window.location.assign(this.links[side].href);
      // 跳转被取消时(按了停止)别卡在离场画面
      this.leaveTimer = window.setTimeout(() => this.finish(), 8000);
    }, LEAVE_MS);
  }

  /** 收起引导,回到平时;可重复调用。 */
  private finish(): void {
    if (this.mode === "roam") return;
    this.mode = "roam";
    window.clearTimeout(this.leaveTimer);
    const { dialog } = this;
    delete dialog.dataset.closing;
    delete dialog.dataset.leaving;
    delete dialog.dataset.side;
    if (dialog.open) dialog.close();
    this.root.prepend(this.canvas);
    this.flight = this.assemble = 0;
    this.scrollY = window.scrollY;
    this.mind.rouse();
    this.trail.reset(this.mind.x, this.mind.y);
    this.fit();
    this.wake();
  }

  private useActivity(data: ActivityPayload): void {
    this.renderer?.setDays(data.daily);
    this.hasDays = true;
    if (this.reduced.matches) this.grow = 1;
    const live = required<HTMLElement>(this.dialog, "[data-guide-live='0']");
    live.textContent = (live.dataset.template ?? "")
      .replace("{n}", formatCompactNumber(data.summary.last30d.commits))
      .replace("{d}", String(data.summary.currentStreak));
    this.wake();
  }

  private async loadRoom(): Promise<void> {
    const live = required<HTMLElement>(this.dialog, "[data-guide-live='1']");
    if (live.textContent) return;
    const response = await fetch(withBase("/api/room"));
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    const payload: RoomPayload = await response.json();
    const moods: Record<string, string> = JSON.parse(live.dataset.moods ?? "{}");
    live.textContent = moods[roomAt(payload, Date.now(), true).mood] ?? "";
  }

  // ── 画面 ──

  /** 画布尺寸:平时只有猫身边一块,引导时铺满视口。 */
  private fit(): void {
    const { renderer, canvas } = this;
    if (!renderer) return;
    const roam = this.mode === "roam";
    const width = roam ? BOX.width : window.innerWidth;
    const height = roam ? BOX.height : window.innerHeight;
    // 大屏铺满时限制总像素,高分屏不至于拖慢
    const dpr = Math.min(2, window.devicePixelRatio || 1, Math.sqrt(7e6 / (width * height)));
    canvas.style.width = `${width}px`;
    canvas.style.height = `${height}px`;
    if (!roam) canvas.style.transform = "none";
    renderer.resize(width, height, dpr);
    if (roam) return;
    this.figures.forEach((figure, i) => {
      const box = figure.getBoundingClientRect();
      const size = Math.min(box.width / 2.35, box.height / 1.7) * (i === 0 ? 1 : 1.12);
      this.places[i] = [box.left + box.width / 2, box.top + box.height * 0.8, size];
    });
    const seat = this.perch.getBoundingClientRect();
    this.seat = [seat.left + seat.width / 2, seat.bottom, seat.height / 0.8];
  }

  private wake(): void {
    if (this.raf || !this.renderer || document.hidden) return;
    this.last = 0;
    this.raf = requestAnimationFrame((now) => this.tick(now));
  }

  private tick(now: number): void {
    this.raf = 0;
    const { renderer, pose, mind } = this;
    if (!renderer || !pose || document.hidden) return;
    const idle = this.mode === "roam" && mind.settled && !this.hot && this.scatter === 0;
    // 坐着时动作很小,三十帧足够
    if (!idle || !this.last || now - this.last > 30) {
      const dt = this.last ? Math.min(0.05, (now - this.last) / 1000) : 1 / 60;
      this.last = now;
      if (!this.reduced.matches) this.time += dt;
      if (this.mode === "roam") this.roam(dt);
      else this.guide(dt);
      renderer.draw(this.frame(), pose);
    }
    // 静帧:只在事件触发时重画
    if (this.reduced.matches || (this.mode === "roam" && mind.still && this.scatter === 0)) return;
    if (!this.raf) this.raf = requestAnimationFrame((next) => this.tick(next));
  }

  private roam(dt: number): void {
    const { mind, pointer, following } = this;
    if (following) {
      const moved = this.scrollY - window.scrollY;
      if (moved !== 0) {
        // 猫站在页面上:页面滚动时它跟着走,再自己跑回来
        const y = clamp(mind.y + moved, -40, window.innerHeight + 70);
        this.trail.shift(y - mind.y);
        mind.y = y;
      }
    }
    this.scrollY = window.scrollY;
    const target = following && pointer ? { x: clamp(pointer.x, 60, window.innerWidth - 60), y: clamp(pointer.y, 120, window.innerHeight - 16) } : null;
    if (this.reduced.matches) mind.lid = 0;
    else mind.update(dt, target, pointer);
    this.trail.step(dt, mind.x, mind.y);
    // 猫自己走开、或页面滚走时,指针没动也不再算指着它
    if (this.hot && pointer && !this.hits(pointer.x, pointer.y)) this.setHot(false);
    this.scatter = Math.max(0, this.scatter - dt / 0.9);
    this.hover = damp(this.hover, this.hot ? 1 : 0, 10, dt);
    this.night = this.palette.dark ? 1 : 0;
    this.pose?.blend(mind.weights, mind.phase);

    this.canvas.style.transform = `translate(${Math.round(mind.x) - BOX.x}px, ${Math.round(mind.y) - BOX.y}px)`;
    const inviting = !this.met && mind.settled && this.scatter === 0 && (pointer !== null || !following);
    if (inviting) {
      const above = mind.y - this.scale * 0.95;
      const x = clamp(mind.x, 110, window.innerWidth - 110);
      this.hint.style.transform = `translate(${x}px, ${above > 60 ? above : mind.y + 40}px) translate(-50%, -100%)`;
    }
    this.hint.hidden = !inviting;
  }

  private guide(dt: number): void {
    const { mind, focus, posture, mode } = this;
    const still = this.reduced.matches;
    // 粒子还没拼成形之前不偏向任何一边:展开时指针总落在其中一半上
    const side = this.assemble > 0.72 || mode === "leaving" ? this.side : null;
    this.clock += dt;
    if (!still) {
      const back = mode === "closing";
      this.flight = clamp(this.flight + (back ? -dt / 0.62 : dt / 1.15), 0, 1);
      this.assemble = clamp(this.assemble + (back ? -dt / 0.5 : dt / 1.7), 0, 1);
      if (this.hasDays && this.assemble > 0.5) this.grow = clamp(this.grow + dt / 1.5, 0, 1);
    }
    const settledNight = mode === "closing" && !this.palette.dark ? smoothstep(0.1, 0.5, this.flight) : 1;
    this.night = still ? 1 : damp(this.night, settledNight, 14, dt);
    this.hover = damp(this.hover, 0, 8, dt);
    for (const i of [0, 1] as const) focus[i] = still ? Number(side === i) : damp(focus[i], side === i ? 1 : 0, 6, dt);

    mind.rouse();
    mind.update(dt, null, null);
    const [x, y, size] = this.seat;
    const lean = side === null ? 0 : side === 0 ? -1 : 1;
    let yaw = lean * 0.75;
    let pitch = lean === 0 ? 0 : 0.18;
    if (lean === 0 && this.pointer && !still) {
      yaw = clamp(Math.atan2(this.pointer.x - x, 320), -0.9, 0.9);
      pitch = clamp(Math.atan2(y - size * 0.55 - this.pointer.y, 420), -0.4, 0.45);
    }
    const running = mode === "leaving";
    const rate = still ? 1e3 : 7;
    posture.heading = damp(posture.heading, running ? lean * 1.35 : lean * 0.38, running ? 14 : rate, dt);
    posture.yaw = damp(posture.yaw, running ? 0 : yaw, rate, dt);
    posture.pitch = damp(posture.pitch, running ? 0 : pitch, rate, dt);

    const weights: Weights = { ...mind.weights };
    if (running) {
      const go = smoothstep(0, 0.14, this.clock);
      mind.phase.run += dt * 3.6;
      Object.assign(weights, { sit: 1 - go, run: go });
    } else if (mode === "open") {
      // 被点到的一瞬先跃起,散开后再落成坐姿
      const airborne = 1 - smoothstep(0.35, 0.6, this.clock);
      if (!still) Object.assign(weights, { leap: airborne, sit: 1 - airborne });
    }
    this.pose?.blend(weights, mind.phase);
    if (mode === "closing" && this.flight === 0 && this.assemble === 0) this.finish();
  }

  private frame(): Frame {
    const { mind, palette, night, posture, places, seat } = this;
    const roam = this.mode === "roam";
    const [r, g, b] = palette.accent;
    const accent = [r / 255, g / 255, b / 255].map((value, i) => value + (DARK_ACCENT[i] - value) * night);
    let to = seat;
    const dive: [number, number] = [0, 0];
    if (this.mode === "leaving" && this.side !== null) {
      const progress = clamp((this.clock * 1000) / LEAVE_MS, 0, 1);
      const [x, y, size] = places[this.side];
      const run = smoothstep(0, 0.85, progress);
      // 小屋的门在中心偏左;楼群从正前方跑进去
      const goal = this.side === 1 ? x - size * 0.4 : x;
      to = [seat[0] + (goal - seat[0]) * run, seat[1] + (y + size * 0.12 - seat[1]) * run, seat[2] * (1 - 0.6 * run)];
      dive[this.side] = smoothstep(0.45, 1, progress);
    }
    const pointer = this.pointer ?? { x: -1e4, y: -1e4 };
    const push = roam ? this.hover * 0.3 : this.mode === "open" && !this.reduced.matches ? smoothstep(0.7, 1, this.assemble) * 0.9 : 0;
    const sway = Math.sin(this.time * 0.4) * 0.06;
    const tilt = roam || this.reduced.matches ? 0 : clamp((pointer.x / window.innerWidth - 0.5) * 0.3, -0.15, 0.15);
    return {
      time: this.time,
      origin: roam ? [Math.round(mind.x) - BOX.x, Math.round(mind.y) - BOX.y] : [0, 0],
      accent: [accent[0], accent[1], accent[2]],
      pointer: [pointer.x, pointer.y, push],
      night,
      festive: palette.festive,
      from: [mind.x, mind.y, this.scale],
      to,
      flight: this.flight,
      scatter: this.scatter * this.scatter,
      fade: dive[0] + dive[1] > 0 ? 1 - Math.max(...dive) : 1,
      heading: roam ? mind.heading : posture.heading,
      look: roam ? [mind.yaw, mind.pitch] : [posture.yaw, posture.pitch],
      lid: Math.max(mind.lid, this.hover * 0.3),
      hover: this.hover,
      trail: this.trail.offsets,
      scenery: roam
        ? null
        : {
            places,
            spin: [0.5 + sway + tilt, -0.42 + sway + tilt],
            focus: this.focus,
            dive,
            assemble: this.assemble,
            grow: this.grow,
          },
    };
  }
}

export async function mountCompanion(root: HTMLElement): Promise<void> {
  await new Companion(root).awaken();
}
