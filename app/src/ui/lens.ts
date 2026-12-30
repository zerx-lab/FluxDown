// 跟手的选中底块：底部栏的透镜与分段选择的滑块共用。横坐标都从容器的左边算起。
// 位置、浮起与拉伸都是动画值，在界面线程逐帧算，脚本再忙也不掉帧。
import type { GestureResponderEvent, PanEvent } from "nsh";
import { Animated, computed, createAnimatedValue, effect, reduceMotion, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { duration, easeOut, lensLift, lensSpring } from "../theme/tokens";

/** 拖出两端时最多再走多远（点）。 */
const OVERDRAG = 8;
/** 每秒划过这么多点时拉伸到最大。 */
const FAST = 2400;
const MAX_STRETCH = 0.12;

/** 一项在容器里的位置。 */
interface Slot {
  center: number;
  width: number;
}

export interface LensOptions {
  keys: () => readonly string[];
  selected: () => string;
  /** 拖到某一项松手，或手抖了一下的轻点；后一种可能就是当前项。 */
  onSelect: (key: string) => void;
  /** 换项时先浮起再落下；否则只在拖动时浮起。 */
  hops: boolean;
}

export function createLens(options: LensOptions) {
  const slots = signal<Readonly<Record<string, Slot>>>({});
  const shown = signal(false);
  /** 手指的位置，拖动时由系统直接写。 */
  const finger = createAnimatedValue(0);
  /** 底块还差手指多远：从当前项追上来，之后不变。 */
  const lag = createAnimatedValue(0);
  /** 0 贴着容器，1 完全浮起。 */
  const raised = createAnimatedValue(0);
  const stretch = createAnimatedValue(0);

  let left = 0;
  /** 每次按下、松手或换项都换一个号，旧动画结束时据此知道自己已作废。 */
  let turn = 0;
  let touching = false;
  let dragging = false;
  /** `lag` 停在 0 以外，松手时要一起收回。 */
  let trailing = false;
  /** 底块停着的那一项；还在动时是 null。 */
  let restingAt: string | null = null;
  /** 正在去或已经到的那一项。 */
  let goal = untracked(options.selected);
  /** 手指所在或松手要去的那一项，以及这次拖动有没有换过。 */
  const over = signal(goal);
  let crossed = false;
  let last = { x: 0, at: 0 };

  /** 量好了的各项，从左到右。 */
  const row = computed(() => {
    const placed = slots();
    return options
      .keys()
      .flatMap((key) => (placed[key] ? [{ key, ...placed[key] }] : []))
      .sort((a, b) => a.center - b.center);
  });
  const nearest = (x: number): string => {
    const [first, ...rest] = untracked(row);
    if (!first) return untracked(options.selected);
    return rest.reduce((best, slot) => (Math.abs(slot.center - x) < Math.abs(best.center - x) ? slot : best), first).key;
  };
  const centerOf = (key: string): number => untracked(slots)[key]?.center ?? 0;

  const free = finger.add(lag);
  /** 拖过两端时越拉越沉。 */
  const center = computed(() => {
    const first = row()[0]?.center ?? 0;
    const end = Math.max(first + 1, row().at(-1)?.center ?? 0);
    return free.interpolate({
      inputRange: [first - 120, first, end, end + 120],
      outputRange: [first - OVERDRAG, first, end, end + OVERDRAG],
    });
  });

  const land = async (key: string, velocity = 0) => {
    const mine = ++turn;
    goal = key;
    over.set(key);
    restingAt = null;
    if (untracked(reduceMotion)) {
      finger.set(centerOf(key));
      lag.set(0);
      trailing = false;
      restingAt = key;
      return;
    }
    shown.set(true);
    void stretch.spring(0, lensSpring);
    if (trailing) void lag.spring(0, lensSpring);
    trailing = false;
    // 轻点时手指离开得早，也先浮起来再落下。
    const fall = options.hops
      ? Animated.sequence([
          Animated.timing(raised, { toValue: 1, duration: duration.fast, easing: easeOut }),
          Animated.timing(raised, { toValue: 0, duration: duration.slow, easing: "easeInOut" }),
        ]).start()
      : raised.spring(0, lensLift);
    await Promise.all([finger.spring(centerOf(key), { ...lensSpring, velocity }), fall]);
    if (mine !== turn) return;
    shown.set(false);
    restingAt = key;
    // 松手的那一项最终没有被选中：回到真正选中的。
    const selected = untracked(options.selected);
    if (selected !== key) void land(selected);
  };

  const raise = () => {
    if (untracked(reduceMotion)) return;
    shown.set(true);
    void raised.spring(1, lensLift);
  };

  effect(() => {
    const selected = options.selected();
    untracked(() => {
      if (!touching && selected !== goal) void land(selected);
    });
  });

  return {
    finger,
    raised,
    stretch,
    shown,
    over,
    settled: raised.mul(-1).add(1),
    get center() {
      return center();
    },
    /** 这一项的中点；还没量好时为 null。 */
    centerOf: (key: string): number | null => slots()[key]?.center ?? null,
    /** 各项都量好了，可以按位置画。 */
    placed: () => row().length > 0 && row().length === options.keys().length,
    /** 各项宽度不同时取平均。 */
    width: () => (row().length === 0 ? 0 : row().reduce((sum, slot) => sum + slot.width, 0) / row().length),
    /** 底块正对着这一项是 1，到了相邻项是 0。 */
    nearness(key: string) {
      const at = row().findIndex((slot) => slot.key === key);
      if (at < 0) return free.interpolate({ inputRange: [0, 1], outputRange: key === options.selected() ? [1, 1] : [0, 0] });
      const around = row().slice(Math.max(0, at - 1), at + 2);
      if (around.length < 2) return free.interpolate({ inputRange: [0, 1], outputRange: [1, 1] });
      return free.interpolate({
        inputRange: around.map((slot) => slot.center),
        outputRange: around.map((slot) => (slot.key === key ? 1 : 0)),
      });
    },
    /** 容器的左边在屏幕上的位置。 */
    placeBar(x: number) {
      left = x;
    },
    placeItem(key: string, slot: Slot) {
      slots.update((placed) => ({ ...placed, [key]: slot }));
      // 转屏、换语言后各项挪了位置：停着的底块跟过去，不放动画。
      if (key === goal && !touching && !untracked(shown)) {
        finger.set(slot.center);
        restingAt = key;
      }
    },
    /** 按下就追向手指。会随内容滚动的容器不接它，等拖动开始再动。 */
    async press(event: GestureResponderEvent) {
      if (event.touches.length > 1) return;
      const mine = ++turn;
      const x = event.pageX - left;
      touching = true;
      crossed = false;
      over.set(goal);
      last = { x, at: event.timestamp };
      const from = restingAt === null ? (await Promise.all([finger.getValue(), lag.getValue()])).reduce((a, b) => a + b) : centerOf(restingAt);
      if (mine !== turn || dragging) return;
      restingAt = null;
      finger.set(x);
      lag.set(from - x);
      if (untracked(reduceMotion)) lag.set(0);
      else void lag.spring(0, lensSpring);
      raise();
    },
    /** 没有拖动的一次触摸结束。点中的项随后由 `onPress` 选中。 */
    lift(event: GestureResponderEvent) {
      if (!touching || dragging) return;
      touching = false;
      void land(nearest(event.pageX - left));
    },
    startDrag({ origin, translation, value }: PanEvent) {
      if (!touching) {
        // 没有先按下：系统从底块原来的位置开始写 `finger`，差手指的那一段由 `lag` 补上。
        const x = origin.x + translation.x - left;
        const behind = x - (value?.x ?? centerOf(goal) + translation.x);
        crossed = false;
        trailing = true;
        over.set(goal);
        if (untracked(reduceMotion)) lag.set(behind);
        else void lag.spring(behind, lensSpring);
      }
      dragging = true;
      touching = true;
      restingAt = null;
      turn += 1;
      raise();
    },
    drag(event: GestureResponderEvent) {
      if (!dragging) return;
      const x = event.pageX - left;
      const elapsed = event.timestamp - last.at;
      if (elapsed > 0 && !untracked(reduceMotion)) {
        const speed = (Math.abs(x - last.x) / elapsed) * 1000;
        // 手指一停就不再有移动事件，所以每次拉伸后面都接着回弹。
        void Animated.sequence([
          Animated.timing(stretch, { toValue: Math.min(1, speed / FAST) * MAX_STRETCH, duration: duration.fast, easing: easeOut }),
          Animated.spring(stretch, { toValue: 0, ...lensSpring }),
        ]).start();
      }
      last = { x, at: event.timestamp };
      const key = nearest(x);
      if (key === untracked(over)) return;
      over.set(key);
      crossed = true;
      Haptics.selection();
    },
    endDrag({ cancelled, origin, translation, velocity }: PanEvent) {
      dragging = false;
      touching = false;
      const selected = untracked(options.selected);
      const key = cancelled ? selected : nearest(origin.x + translation.x - left);
      void land(key, velocity.x);
      // 手抖了一下的轻点也算点按；拖出去又拖回原处则什么都不做。
      if (!cancelled && (key !== selected || !crossed)) options.onSelect(key);
    },
  };
}
