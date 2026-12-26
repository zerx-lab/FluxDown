// 动效与字号令牌（DESIGN §2.2、§12）。颜色、圆角、字号档在 `nsh.json`。
import { Easing } from "nsh";

/** 毫秒。类名里对应 `duration-120` / `duration-200` / `duration-320`。 */
export const duration = { fast: 120, base: 200, slow: 320 } as const;

/** 与 Tailwind 的 `ease-out` 同一条曲线。 */
export const easeOut = Easing.bezier(0, 0, 0.2, 1);

/** 跟手元素：临界阻尼（damping = 2 × √stiffness），不过冲。 */
export const spring = { stiffness: 400, damping: 40, mass: 1 } as const;

/** 底部栏的透镜：滑到另一项时微微过冲（阻尼比约 0.85），浮起更快更脆。 */
export const lensSpring = { stiffness: 380, damping: 33, mass: 1 } as const;
export const lensLift = { stiffness: 700, damping: 40, mass: 1 } as const;

/** 大字号角色的放大上限。 */
export const maxFontScale = { metric: 1.3, title: 1.3 } as const;

/** 系统字号达到这个倍数，行内左右两列改为上下两行。 */
export const stackedFontScale = 1.35;

/** 宽度达到这个值进入平板布局；与 `nsh.json` 的 `wide:` 断点一致。 */
export const wideWidth = 720;

/** 手机横屏（DESIGN §3.2）：比 `shortHeight` 矮，又不比 `landscapeWidth` 窄。 */
export const shortHeight = 480;
export const landscapeWidth = 560;

/** 键盘弹出后剩余高度低于它（按标准字号计）时，标题与操作区给正在输入的内容让位。 */
export const typingHeight = 300;

/** 最小触控边长。 */
export const touchSize = 48;
