// 按下与勾选的反馈，各控件共用。只写变化，底色由控件自己给；iOS 的系统玻璃自带按压，不用它。

const press = "transition ease-spring-[600,32] motion-reduce:active:scale-100";

/** 按下缩一点，松手弹回。 */
export const PRESS = `${press} active:scale-[0.96]`;
/** 占满一行的按钮：同样的比例会缩掉太多。 */
export const PRESS_WIDE = `${press} active:scale-[0.98]`;
/** 只有一个图标、没有底色的按钮：缩得多一点才看得出来。 */
export const PRESS_ICON = `${press} active:scale-[0.9]`;

/** 勾选标记弹出来；外层是带 `group` 的勾选框。 */
export const CHECK_POP =
  "scale-50 text-primary-foreground opacity-0 transition ease-spring-[600,28] group-checked:scale-100 group-checked:opacity-100 motion-reduce:scale-100 motion-reduce:transition-none";
