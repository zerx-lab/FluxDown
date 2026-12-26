/**
 * 被碰一下就荡起来的东西(叶子、窗帘、照片):带阻尼的弹簧。
 * 位移始终连续,从静止荡起再停下;不能写成「频率随力度变的 sin(时间 × 频率)」——
 * 力度衰减时相位会乱跳,页面开得越久抖得越厉害。
 */
export class Swing {
  /** 当前位移,约在 -1..1;可直接当 uniform 用 */
  value = 0;
  private velocity = 0;

  /** `rate`:每秒弧度;`damping`:每秒衰减率 */
  constructor(
    private readonly rate: number,
    private readonly damping: number,
  ) {}

  /** 碰一下。还在荡时再碰不叠加,光标来回蹭不会越荡越大。 */
  nudge(): void {
    if (Math.abs(this.value) + Math.abs(this.velocity) / this.rate < 0.3) this.velocity += this.rate;
  }

  /** `rest`:弹簧此刻的平衡位置;匀速拖着走时偏在一边,停下后荡回来 */
  update(dt: number, still: boolean, rest = 0): void {
    if (still) {
      this.value = this.velocity = 0;
      return;
    }
    this.velocity -= (this.rate * this.rate * (this.value - rest) + 2 * this.damping * this.velocity) * dt;
    this.value += this.velocity * dt;
  }
}
