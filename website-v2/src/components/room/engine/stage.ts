/**
 * 舞台:加载、输入与渲染循环。
 *
 * - 拖动环顾,滚轮 / 双指凑近,点东西走过去或动手;按住纸拖动 = 拿起来,松手 = 扔出去。
 * - 标签页隐藏时停帧;持续掉帧逐级降低像素比;暂停 / 减少动态效果时只在有变化时画一帧。
 */
import { Box3, HalfFloatType, MathUtils, PCFShadowMap, Plane, Quaternion, Raycaster, Vector2, Vector3, WebGLRenderTarget, WebGLRenderer, type BufferAttribute } from "three";
import type { RoomFrame, RoomPayload, RoomTarget } from "@/lib/room";
import { loadAssets, type AssetSource } from "./assets";
import { Eye } from "./eye";
import type { CatDoing } from "./cat";
import type { Music } from "./music";
import type { PageCopy } from "./paper-art";
import type { Arrangement, ThrowResult } from "./papers";
import { KEY_AT } from "./person";
import { SPOTS, ROOM, type SpotName } from "./space";
import type { OutsideAction } from "./terminal";
import type { PlantState } from "./watering";
import { World } from "./world";

const CLICK_SLOP = 6;
/** 读纸时纸离眼睛最近与最远的距离(米):空处小就举远一点,再远会碰到家具 */
const READING = 0.47;
const READING_FAR = 1;
/** 纸与卡片的间隔(像素) */
const PAGE_GAP = 12;
const FLOOR = new Plane(new Vector3(0, 1, 0), 0);
/** 键帽编号:与建模时逐行放键的顺序一致 */
const CAPS = new Map<string, number>([
  ...[..."`1234567890-="].map((c, i): [string, number] => [c, i]),
  ["Backspace", 13],
  ...[..."qwertyuiop[]\\"].map((c, i): [string, number] => [c, 15 + i]),
  ...[..."asdfghjkl;'"].map((c, i): [string, number] => [c, 29 + i]),
  ["Enter", 40],
  ...[..."zxcvbnm,./"].map((c, i): [string, number] => [c, 42 + i]),
  ["ArrowUp", 53],
  [" ", 57],
]);

/** 点它就走过去看 */
const WALK_TO: Partial<Record<RoomTarget["kind"], SpotName>> = { desk: "seat", window: "window", board: "board", pr: "shelf", person: "wall", release: "door", runs: "shelf" };
/** 从清单点名时,东西不在眼前就先走到这儿;纸会自己到手上,不用走 */
const SEEN_FROM: Partial<Record<RoomTarget["kind"], SpotName>> = { ...WALK_TO, bin: "floor", cups: "room" };
/** 走到花盆边的路上先等这么久(秒),人快站定时水壶才伸过去 */
const ARRIVE = 1.1;
/** 标注文字与圆点的间隔(像素) */
const PIN_GAP = { x: 10, y: 12 } as const;

export interface StageOptions {
  canvas: HTMLCanvasElement;
  /** 跟随目标的标注节点(圆点) */
  pin: HTMLElement;
  /** 圆点旁的文字 */
  label: HTMLElement;
  /** 顶栏、底栏与抽屉之间空出来的区域:标注只待在这里面 */
  free: HTMLElement;
  payload: RoomPayload;
  frame: RoomFrame;
  copy: PageCopy;
  source: AssetSource;
  still: boolean;
  onHover(target: RoomTarget | null): void;
  onSelect(target: RoomTarget | null): void;
  onThrow(result: ThrowResult): void;
  /** 纸的摆法变了:按钮与终端命令都会触发 */
  onArrange(arrangement: Arrangement): void;
  onSpot(spot: SpotName): void;
  /** 正指着猫时,它在做的事变了 */
  onCat(doing: CatDoing): void;
  /** 植物渴着、正在喝、喝饱了 */
  onPlant(state: PlantState): void;
  /** 在点阵屏上拖动:跳到第几天 */
  onDay(day: number): void;
  onAction(action: Exclude<OutsideAction, { do: "stand" }>): void;
  /** 显卡收走画面后又还了回来:贴图已经没了,需要整个重建 */
  onRestored(): void;
}

export class Stage {
  private readonly raycaster = new Raycaster();
  private readonly eye = new Eye();
  private readonly abort = new AbortController();
  private readonly resizer: ResizeObserver;
  private readonly fitter: ResizeObserver;
  private readonly pointers = new Map<number, { x: number; y: number }>();
  private readonly cursor = new Vector2(2, 2);
  private readonly spotPoint = new Vector3();
  private readonly projected = new Vector3();
  private readonly page = { at: new Vector3(), turn: new Quaternion() };
  private readonly handTurn = new Quaternion();
  /** 画布尺寸(CSS 像素) */
  private readonly view = { w: 0, h: 0 };
  /** 以下两项只在内容或布局变化时量,逐帧摆放不碰布局 */
  private readonly free = { left: 0, top: 0, right: 0, bottom: 0 };
  private readonly label = { w: 0, h: 0 };
  /** 读纸时留给纸的区域:`free` 去掉卡片 */
  private readonly clear = { left: 0, top: 0, right: 0, bottom: 0 };
  private card: HTMLElement | null = null;
  /** 纸的尺寸(米):x 宽,z 高 */
  private readonly sheet: Vector3;
  /** 举纸的位置,相对眼睛:右、上、前(米) */
  private readonly hold = new Vector3(0, 0, READING);
  /** 布局或视角变了,举纸的位置要重算 */
  private unfit = true;
  /** 标注指着的位置(画布像素) */
  private readonly tip = new Vector2();
  /** 上方放不下时,文字挂在圆点下面 */
  private below = false;
  private travelled = 0;
  private moved = false;
  private carry: Plane | null = null;
  private scrubbing = false;
  private pinned: RoomTarget | null = null;
  private hovered: RoomTarget | null = null;
  private catDoing: CatDoing | null = null;
  private reading: number | null = null;
  /** 像素比上限,掉帧时下调 */
  private ratio: number;
  /** 渲染像素总数上限 */
  private readonly budget: number;
  /** 着色器备好之前、画面被显卡收走之后都不画 */
  private stopped = true;
  /** 画布尺寸变了:改尺寸会清空画布,留到下一帧开头改,改完马上画 */
  private resized = false;
  private handle = 0;
  private last = 0;
  private slow = 0;
  /** 静止模式下还要补画的帧数:等缓动与贴图就位 */
  private pending = 4;

  private constructor(
    private readonly options: StageOptions,
    private readonly renderer: WebGLRenderer,
    readonly world: World,
    private still: boolean,
    compact: boolean,
  ) {
    this.ratio = Math.min(compact ? 1.5 : 2, window.devicePixelRatio || 1);
    this.budget = compact ? 1_400_000 : 3_700_000;
    const corners = world.papers.mesh.geometry.getAttribute("position") as BufferAttribute;
    this.sheet = new Box3().setFromBufferAttribute(corners).getSize(new Vector3());
    this.resizer = new ResizeObserver(() => {
      this.resized = true;
      this.invalidate();
    });
    this.resizer.observe(options.canvas);
    this.fitter = new ResizeObserver(() => this.measure());
    this.fitter.observe(options.label);
    this.fitter.observe(options.free);
    this.resize();
    this.eye.update(1, true);
    this.listen();
  }

  /**
   * 加载素材并备好第一帧。`signal` 管到舞台销毁为止。
   * 没有 WebGL2 时抛出 `cause` 为 "webgl" 的错误,其余失败都可以重试。
   */
  static async create(options: StageOptions, signal: AbortSignal): Promise<Stage> {
    const { canvas } = options;
    const compact = window.matchMedia("(pointer: coarse)").matches || (navigator.hardwareConcurrency ?? 8) <= 4;
    let renderer: WebGLRenderer;
    try {
      renderer = new WebGLRenderer({ canvas, antialias: false, alpha: false, depth: false, stencil: false, powerPreference: "high-performance" });
    } catch (error) {
      throw new Error(`WebGL2 unavailable: ${String(error)}`, { cause: "webgl" });
    }
    let stage: Stage | null = null;
    canvas.addEventListener(
      "webglcontextlost",
      (event) => {
        // 不拦下默认行为,浏览器就不会再把画面还回来
        event.preventDefault();
        stage?.halt();
      },
      { signal },
    );
    canvas.addEventListener("webglcontextrestored", () => options.onRestored(), { signal });
    try {
      renderer.shadowMap.enabled = true;
      renderer.shadowMap.type = PCFShadowMap;
      const assets = await loadAssets(renderer, options.source, compact);
      signal.throwIfAborted();
      const world = new World(
        renderer,
        assets,
        options.payload,
        options.frame,
        options.copy,
        {
          onThrow: options.onThrow,
          onArrange: options.onArrange,
          onPlant: options.onPlant,
          onAction: (action) => {
            if (action.do === "open") options.onAction(action);
            else if (action.do === "stand") stage?.go("room");
            else options.onAction({ do: action.do });
          },
        },
        compact ? { shadow: 512, samples: 2, shadowEvery: 2 } : { shadow: 1024, samples: 4, shadowEvery: 1 },
      );
      world.apply(options.payload, options.frame, true);
      if (!options.still) world.playReveal();
      stage = new Stage(options, renderer, world, options.still, compact);
      await stage.warm(signal);
      return stage;
    } catch (error) {
      if (stage) stage.dispose();
      else renderer.dispose();
      throw error;
    }
  }

  /** 编译着色器并在幕后画出第一帧,之后才开始循环:进度条走完时画面已经在了。 */
  private async warm(signal: AbortSignal): Promise<void> {
    const { world, renderer } = this;
    const { camera } = this.eye;
    // 场景画进离屏目标,色彩空间与直接上屏不同;编译时得挂着同类目标,否则编出来的用不上
    const target = new WebGLRenderTarget(1, 1, { type: HalfFloatType });
    renderer.setRenderTarget(target);
    const compiled = renderer.compileAsync(world.scene, camera);
    renderer.setRenderTarget(null);
    target.dispose();
    await compiled;
    signal.throwIfAborted();
    // 阴影与后期的着色器要真画一遍才会编译;低配档隔一帧才更新阴影,所以画两遍
    const dt = 1 / 60;
    for (let i = 0; i < 2; i++) {
      this.focus(dt);
      world.update(dt, this.still, camera, (renderer.getPixelRatio() * this.view.h) / 900);
      world.render(camera);
    }
    this.stopped = renderer.getContext().isContextLost();
    this.invalidate();
  }

  private halt(): void {
    this.stopped = true;
    cancelAnimationFrame(this.handle);
    this.handle = 0;
  }

  // ── 对外操作 ──

  apply(payload: RoomPayload, frame: RoomFrame): void {
    const { dev } = this.world;
    const before = dev.current;
    this.world.apply(payload, frame, this.still);
    // 他转了椅子:站在他面前的人跟着挪到正脸
    if (this.eye.spot === "him" && dev.current !== before) this.eye.go("him", dev.portrait());
    this.invalidate();
  }

  setStill(still: boolean): void {
    this.still = still;
    this.invalidate();
  }

  setPin(target: RoomTarget | null): void {
    this.pinned = target;
    this.world.setHover(target);
    this.invalidate();
  }

  /** 把一张纸拿到眼前读;null 放回去。`card` 是同时出现的卡片,纸要让开它。 */
  read(n: number | null, card: HTMLElement | null): void {
    this.reading = n;
    if (this.card) this.fitter.unobserve(this.card);
    this.card = card;
    if (card) {
      this.fitter.observe(card);
      // 观察器要到这一帧画完才报,先量一次,纸才不会往错的地方飞
      this.measure();
    }
    if (n === null) this.world.papers.read(null);
    else this.world.sound.paper();
    this.invalidate();
  }

  arrange(arrangement: Arrangement): void {
    this.world.arrange(arrangement);
    this.invalidate();
  }

  go(name: SpotName): void {
    if (name === "cat") {
      // 蹲到它面前;它会转过来看人
      const { x, z } = this.world.cat.position;
      const side = x > 0.4 ? -1 : 1;
      // 再往后就蹲进矮柜里了
      const at = new Vector3(MathUtils.clamp(x + side * 0.72, 0.3 - ROOM.x, ROOM.x - 0.3), 0.52, Math.min(1.55, z + 0.86));
      this.eye.go("cat", { ...SPOTS.cat, at, look: new Vector3(x, 0.22, z) });
    } else if (name === "him") {
      const { dev } = this.world;
      const spot = dev.portrait();
      this.eye.go("him", spot);
      // 睡着就让他睡,醒着就抬头看过来
      if (dev.current !== "sleeping") dev.notify(spot.at, 6, true);
    } else this.eye.go(name);
    this.world.cat.visit(name === "cat" ? this.eye.destination : null);
    this.world.sit(name === "seat");
    this.options.onSpot(name);
    this.invalidate();
  }

  /** 目标在窗口里的位置;不在画面里时为 null。 */
  locate(target: RoomTarget): { x: number; y: number } | null {
    if (!this.inView(target)) return null;
    const { left, top } = this.options.canvas.getBoundingClientRect();
    return { x: left + (this.projected.x * 0.5 + 0.5) * this.view.w, y: top + (0.5 - this.projected.y * 0.5) * this.view.h };
  }

  /** 从清单里点名看一样东西:先走到看得见它的地方,再和在画面上点它一样。 */
  visit(target: RoomTarget): void {
    const spot = SEEN_FROM[target.kind];
    if (spot && !this.inView(target)) this.go(spot);
    this.act(target);
  }

  /** 输入法正在拼的内容:先显示在提示符后,不算输入。 */
  compose(text: string): void {
    const { terminal, screens, dev } = this.world;
    if (text.length > terminal.composing.length) dev.strike(CAPS.get(text.slice(-1).toLowerCase()) ?? 57);
    terminal.composing = text;
    screens.touch();
    this.invalidate();
  }

  /** 上屏的文字:普通按键、输入法选字与粘贴都走这里。 */
  insert(text: string): void {
    this.world.terminal.composing = "";
    for (const char of text) this.type(char);
    this.world.screens.touch();
    this.invalidate();
  }

  /** 坐着时的键盘输入;返回是否已处理。 */
  type(key: string): boolean {
    const cap = CAPS.get(key.length === 1 ? key.toLowerCase() : key);
    if (cap !== undefined && cap < KEY_AT.length) this.world.dev.strike(cap);
    const used = this.world.terminal.key(key);
    this.world.screens.touch();
    this.invalidate();
    return used;
  }

  get music(): Music {
    return this.world.sound.music;
  }

  setSound(on: boolean): void {
    this.world.sound.toggle(on);
  }

  greet(): void {
    // 坐在他的位置上看不到他:先起身走到他面前,他会抬头看过来
    if (this.eye.spot === "seat") {
      this.go("him");
      return;
    }
    this.world.greet(this.eye.camera.position);
    this.invalidate();
  }

  dispose(): void {
    this.abort.abort();
    this.halt();
    this.resizer.disconnect();
    this.fitter.disconnect();
    this.world.dispose();
    this.renderer.dispose();
  }

  // ── 循环 ──

  private invalidate(): void {
    this.pending = Math.max(this.pending, 3);
    if (this.handle === 0 && !this.stopped && !document.hidden) this.handle = requestAnimationFrame(this.tick);
  }

  private readonly tick = (now: number): void => {
    this.handle = 0;
    const elapsed = now - this.last;
    this.last = now;
    // 停帧恢复后的第一帧间隔可能极大
    const dt = Math.min(elapsed / 1000, 0.05);
    this.watchPace(elapsed);
    if (this.resized) this.resize();
    const { camera } = this.eye;
    const moving = this.eye.update(dt, this.still);
    if (this.moved || moving) this.point();
    if (this.reading !== null) {
      if (this.unfit) this.fitPage();
      World.facing(camera, this.hold.z, this.page);
      this.page.at.set(this.hold.x, this.hold.y, -this.hold.z).applyMatrix4(camera.matrixWorld);
      this.world.papers.read(this.reading, this.page.at, this.page.turn);
    }
    if (this.eye.spot === "cat") this.eye.follow(this.world.cat.body[2][0].getWorldPosition(this.spotPoint), this.still ? Infinity : dt);
    this.focus(dt);
    this.world.update(dt, this.still, camera, (this.renderer.getPixelRatio() * this.view.h) / 900);
    this.world.post.gain = this.eye.gain;
    this.world.render(camera);
    this.placePin();
    const doing = this.hovered?.kind === "cat" ? this.world.cat.doing : null;
    if (doing !== this.catDoing) {
      this.catDoing = doing;
      if (doing) this.options.onCat(doing);
    }
    if (this.pending > 0) this.pending -= 1;
    // 回调里可能已经约了下一帧,再约就成了两条循环
    if (this.handle === 0 && (!this.still || moving || this.pending > 0) && !document.hidden) this.handle = requestAnimationFrame(this.tick);
  };

  /** 对焦:读纸时背景虚化;看人看猫时焦点锁在脸上,光标扫过别处也不挪;全景基本清晰。 */
  private focus(dt: number): void {
    const { post } = this.world;
    const { camera, spot } = this.eye;
    let distance = this.eye.reach;
    let aperture = spot === "room" ? 0.0016 : 0.0042;
    if (this.reading !== null) {
      distance = this.hold.z;
      aperture = 0.011;
    } else if (spot === "him" || spot === "cat") {
      const face = spot === "him" ? this.world.dev.head : this.world.cat.body[2][0].getWorldPosition(this.projected);
      distance = face.distanceTo(camera.position);
      aperture = 0.0022;
    } else if (this.pinned && this.world.anchor(this.pinned, this.projected)) distance = this.projected.distanceTo(camera.position);
    const ease = this.still ? 1 : 1 - Math.exp(-dt * 5);
    post.focus += (distance - post.focus) * ease;
    post.aperture += (aperture - post.aperture) * ease;
  }

  /** 连续 45 帧都慢于约 40 fps,就把像素比降一档。 */
  private watchPace(elapsed: number): void {
    if (elapsed > 200) return;
    this.slow = elapsed > 25 ? this.slow + 1 : Math.max(0, this.slow - 2);
    const now = this.renderer.getPixelRatio();
    if (this.slow < 45 || now <= 0.75) return;
    this.slow = 0;
    this.ratio = Math.max(0.75, now - 0.25);
    this.resized = true;
  }

  private resize(): void {
    this.resized = false;
    const { clientWidth: w, clientHeight: h } = this.options.canvas;
    if (w === 0 || h === 0) return;
    this.view.w = w;
    this.view.h = h;
    // 4K / 5K 屏按像素总量封顶:画面有颗粒与景深,再高也看不出差别
    const ratio = Math.min(this.ratio, Math.sqrt(this.budget / (w * h)));
    this.renderer.setPixelRatio(ratio);
    this.renderer.setSize(w, h, false);
    this.world.post.setSize(Math.round(w * ratio), Math.round(h * ratio));
    this.eye.reset(w / h);
    this.unfit = true;
  }

  // ── 指向 ──

  private point(): void {
    this.moved = false;
    if (Math.abs(this.cursor.x) > 1 || Math.abs(this.cursor.y) > 1) {
      this.world.setFloor(null, false);
      this.setHovered(null);
      return;
    }
    this.raycaster.setFromCamera(this.cursor, this.eye.camera);
    const { ray } = this.raycaster;
    if (this.carry) {
      const to = ray.intersectPlane(this.carry, this.spotPoint);
      if (to) this.world.papers.drag(to, this.handTurn.copy(this.page.turn));
      return;
    }
    const target = this.reading === null ? this.world.pick(ray) : null;
    const ground = ray.intersectPlane(FLOOR, this.spotPoint);
    const onFloor = ground !== null && Math.abs(ground.x) < ROOM.x - 0.1 && Math.abs(ground.z) < ROOM.z - 0.1 && this.reading === null;
    this.world.setFloor(onFloor && (!target || target.kind === "issue") ? ground : null, !target);
    if (target?.kind === "board" && this.world.anchor(target, this.projected)) {
      const along = ray.intersectPlane(BOARD_PLANE, this.projected);
      const day = along ? this.world.board.dayAt(along) : null;
      this.world.board.hover(day);
      if (this.scrubbing && day !== null) this.options.onDay(day);
    } else this.world.board.hover(null);
    this.world.watch(target?.kind === "dev" ? this.eye.camera.position : null);
    if (target?.kind === "cat") this.world.cat.pet();
    this.setHovered(target);
  }

  private setHovered(target: RoomTarget | null): void {
    const same = target?.kind === this.hovered?.kind && (target && "n" in target ? target.n : 0) === (this.hovered && "n" in this.hovered ? this.hovered.n : 0);
    if (same) return;
    this.hovered = target;
    this.options.canvas.style.cursor = target ? (target.kind === "issue" ? "grab" : "pointer") : "";
    this.options.onHover(target);
  }

  /** 目标是否在画面里;投影结果留在 `projected`。 */
  private inView(target: RoomTarget): boolean {
    if (!this.world.anchor(target, this.projected)) return false;
    const { x, y, z } = this.projected.project(this.eye.camera);
    return z < 1 && Math.abs(x) < 1 && Math.abs(y) < 1.1;
  }

  private placePin(): void {
    const visible = this.pinned !== null && this.reading === null && this.inView(this.pinned);
    this.options.pin.hidden = !visible;
    if (!visible) return;
    this.tip.set((this.projected.x * 0.5 + 0.5) * this.view.w, (0.5 - this.projected.y * 0.5) * this.view.h);
    this.fitPin();
  }

  /** 观察器回调里布局已经算好,此时读取不会触发重排;随后立刻摆正,不会闪一帧。 */
  private measure(): void {
    const { canvas, free, label } = this.options;
    const origin = canvas.getBoundingClientRect();
    const area = free.getBoundingClientRect();
    this.free.left = area.left - origin.left;
    this.free.top = area.top - origin.top;
    this.free.right = area.right - origin.left;
    this.free.bottom = area.bottom - origin.top;
    this.label.w = label.offsetWidth;
    this.label.h = label.offsetHeight;
    this.fitPin();
    if (this.reading === null) return;
    const { card, clear, sheet } = this;
    Object.assign(clear, this.free);
    // 抽屉盖住底部时卡片不显示,也就不用让
    if (card && card.offsetWidth > 0) {
      // 用 offset 而不是边框矩形:卡片入场时还在平移
      const right = this.free.left + card.offsetLeft - free.offsetLeft - PAGE_GAP;
      const bottom = this.free.top + card.offsetTop - free.offsetTop - PAGE_GAP;
      // 纸放在卡片旁边还是上面:哪边放得下更大的就去哪边
      const shape = sheet.z / sheet.x;
      const beside = Math.min(area.height, (right - clear.left) * shape);
      const above = Math.min(bottom - clear.top, area.width * shape);
      if (beside > above) clear.right = right;
      else clear.bottom = bottom;
    }
    this.unfit = true;
    this.invalidate();
  }

  /** 整张纸都落在留给它的区域里,并尽量靠近画面中央。算好后不随缩放重算:凑近仍能把纸放大。 */
  private fitPage(): void {
    const { clear, sheet, hold, view } = this;
    // 1 米远处每米多少像素
    const scale = view.h / (2 * Math.tan(MathUtils.degToRad(this.eye.camera.fov) / 2));
    const tall = Math.max(1, Math.min(clear.bottom - clear.top, ((clear.right - clear.left) * sheet.z) / sheet.x));
    const z = MathUtils.clamp((sheet.z * scale) / tall, READING, READING_FAR);
    const halfW = (sheet.x * scale) / z / 2;
    const halfH = (sheet.z * scale) / z / 2;
    const x = MathUtils.clamp(view.w / 2, clear.left + halfW, clear.right - halfW);
    const y = MathUtils.clamp(view.h / 2, clear.top + halfH, clear.bottom - halfH);
    hold.set(((x - view.w / 2) * z) / scale, ((view.h / 2 - y) * z) / scale, z);
    // 走动时视角还在变,到站后再算一次
    this.unfit = this.eye.travelling;
  }

  /** 圆点与文字都收在空出来的区域里:文字沿水平方向让位,顶上放不下就挂到下面。 */
  private fitPin(): void {
    const { free, label } = this;
    const { pin, label: text } = this.options;
    const x = MathUtils.clamp(this.tip.x, free.left, free.right);
    const y = MathUtils.clamp(this.tip.y, free.top, free.bottom);
    const left = Math.max(free.left, Math.min(x + PIN_GAP.x, free.right - label.w));
    const above = y - PIN_GAP.y - label.h;
    // 留一段回差:镜头微微晃动时不来回翻
    if (above < free.top) this.below = true;
    else if (above > free.top + PIN_GAP.y) this.below = false;
    const top = this.below ? Math.min(y + PIN_GAP.y, free.bottom - label.h) : above;
    pin.style.transform = `translate(${x.toFixed(1)}px, ${y.toFixed(1)}px)`;
    text.style.transform = `translate(${(left - x).toFixed(1)}px, ${(top - y).toFixed(1)}px)`;
  }

  // ── 输入 ──

  private tap(target: RoomTarget | null): void {
    // 手里举着纸时,点哪儿都是先放下
    if (target && this.reading === null) this.act(target);
    else this.options.onSelect(null);
  }

  private act(target: RoomTarget): void {
    const { world, options } = this;
    switch (target.kind) {
      case "lamp":
      case "pendant":
        world.toggle(target.kind);
        break;
      case "strip":
        world.cycleStrip();
        break;
      case "curtain":
        world.toggleCurtain();
        break;
      case "plant":
        if (this.eye.spot !== "plant") this.go("plant");
        world.water(this.eye.destination, this.eye.travelling ? ARRIVE : 0, this.still);
        break;
      case "cups":
        world.serve();
        options.onSelect(target);
        break;
      case "cat":
        world.greetCat();
        options.onSelect(target);
        break;
      case "dev":
        if (this.eye.spot === "him") this.greet();
        else this.go("him");
        options.onSelect(target);
        break;
      default: {
        const spot = WALK_TO[target.kind];
        if (spot && spot !== this.eye.spot) this.go(spot);
        options.onSelect(target);
      }
    }
    this.invalidate();
  }

  private release(): void {
    if (!this.carry) return;
    // 最后一次移动可能还没轮到画帧:先让手跟上光标再判断瞄着谁
    if (this.moved) this.point();
    this.carry = null;
    if (this.world.release(this.travelled < CLICK_SLOP, this.still)) this.world.sound.paper(1.4);
  }

  private listen(): void {
    const { canvas } = this.options;
    const { signal } = this.abort;
    const locate = (event: PointerEvent) => {
      const rect = canvas.getBoundingClientRect();
      this.cursor.set(((event.clientX - rect.left) / rect.width) * 2 - 1, 1 - ((event.clientY - rect.top) / rect.height) * 2);
      this.moved = true;
    };
    canvas.addEventListener(
      "pointerdown",
      (event) => {
        if (event.button !== 0) return;
        if (this.pointers.size === 0) this.travelled = 0;
        this.pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
        canvas.setPointerCapture(event.pointerId);
        locate(event);
        this.point();
        if (this.pointers.size > 1) this.release();
        else if (this.hovered?.kind === "board") this.scrubbing = true;
        else if (this.hovered?.kind === "issue" && this.reading === null) this.grab(this.hovered.n);
        this.invalidate();
      },
      { signal },
    );
    canvas.addEventListener(
      "pointermove",
      (event) => {
        locate(event);
        const from = this.pointers.get(event.pointerId);
        if (event.pointerType === "mouse") this.eye.peek(this.cursor.x, this.cursor.y);
        this.invalidate();
        if (!from) return;
        const dx = event.clientX - from.x;
        const dy = event.clientY - from.y;
        const other = [...this.pointers].find(([id]) => id !== event.pointerId)?.[1];
        if (other) {
          const before = Math.hypot(from.x - other.x, from.y - other.y);
          const after = Math.hypot(event.clientX - other.x, event.clientY - other.y);
          if (after > 0) this.eye.lean(before / after);
          this.travelled = CLICK_SLOP;
        } else {
          this.travelled += Math.hypot(dx, dy);
          if (!this.carry && !this.scrubbing) {
            // 抓着画面转:拖多少像素就转过多少像素对应的角度
            const perPixel = (this.eye.camera.fov * Math.PI) / 180 / canvas.clientHeight;
            this.eye.rotate(dx * perPixel, dy * perPixel);
          }
        }
        this.pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
      },
      { signal },
    );
    const end = (event: PointerEvent, cancelled: boolean) => {
      if (!this.pointers.delete(event.pointerId) || this.pointers.size > 0) return;
      const target = this.hovered;
      this.release();
      if (this.scrubbing && this.travelled >= CLICK_SLOP) this.scrubbing = false;
      else if (!cancelled && this.travelled < CLICK_SLOP) this.tap(target);
      this.scrubbing = false;
      // 触屏没有悬停:手指离开就不再指着什么
      if (event.pointerType !== "mouse") this.cursor.set(2, 2);
      this.moved = true;
      this.invalidate();
    };
    canvas.addEventListener("pointerup", (event) => end(event, false), { signal });
    canvas.addEventListener("pointercancel", (event) => end(event, true), { signal });
    canvas.addEventListener(
      "pointerleave",
      () => {
        if (this.pointers.size > 0) return;
        this.cursor.set(2, 2);
        this.moved = true;
        this.eye.peek(0, 0);
        this.invalidate();
      },
      { signal },
    );
    canvas.addEventListener(
      "wheel",
      (event) => {
        event.preventDefault();
        this.eye.lean(Math.exp(Math.max(-60, Math.min(60, event.deltaY)) * 0.0022));
        this.invalidate();
      },
      { signal, passive: false },
    );
    canvas.addEventListener(
      "keydown",
      (event) => {
        if (event.metaKey || event.ctrlKey || event.altKey) return;
        const turn = { ArrowLeft: [0.12, 0], ArrowRight: [-0.12, 0], ArrowUp: [0, 0.08], ArrowDown: [0, -0.08] }[event.key];
        if (turn) this.eye.rotate(turn[0], turn[1]);
        else if (event.key === "+" || event.key === "=") this.eye.lean(0.9);
        else if (event.key === "-") this.eye.lean(1.1);
        else return;
        event.preventDefault();
        this.moved = true;
        this.invalidate();
      },
      { signal },
    );
    document.addEventListener("visibilitychange", () => this.invalidate(), { signal });
  }

  private grab(n: number): void {
    const { papers, sound } = this.world;
    const item = papers.items.get(n);
    if (!item || !papers.grab(n)) return;
    const { camera } = this.eye;
    World.facing(camera, READING, this.page);
    // 拖动平面正对镜头并往身前收:像从地上捡起来。离眼睛不超过 1 米,再远会从他和屏幕里穿过去
    const near = item.at.clone().lerp(camera.position, Math.max(0.28, 1 - 1 / item.at.distanceTo(camera.position)));
    this.carry = new Plane().setFromNormalAndCoplanarPoint(camera.getWorldDirection(new Vector3()).negate(), near);
    this.world.setFloor(null, false);
    sound.paper(0.7);
  }
}

const BOARD_PLANE = new Plane(new Vector3(0, 0, 1), 2.262);
