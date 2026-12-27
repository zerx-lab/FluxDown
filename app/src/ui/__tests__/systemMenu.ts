// 无头环境里没有系统菜单：读出交给系统的条目，再替系统报告选中。
// 只管点按弹出的菜单。长按菜单的系统组件没有大小，无头环境当它不在屏幕上，要在模拟器上测。
import type { MenuButtonItem } from "nsh/base";
import type { App } from "nsh/test";

interface MenuProps {
  items: MenuButtonItem[];
  disabled: boolean;
  title: string | null;
  accessibilityLabel?: string | null;
  accessibilityHint?: string | null;
}

export interface SystemMenu {
  props: () => MenuProps;
  /** 选中 `id` 这一项。 */
  select: (id: string) => Promise<void>;
}

const NAME = "nsh/menu-button";
const LAST_VIEW = 20_000;

/** `scope` 里（缺省整个界面）的第一个系统菜单。系统组件没有可以选中的名称，按视图编号逐个找。 */
export function systemMenu(app: App, scope?: string): SystemMenu {
  for (let view = 1; view < LAST_VIEW; view += 1) {
    const selector = scope === undefined ? `view:${view}` : `${scope} >> view:${view}`;
    if (nativeName(app, selector) !== NAME) continue;
    return {
      props: () => app.nativeProps(selector)?.props as MenuProps,
      select: (id) => app.nativeEvent(selector, "select", id),
    };
  }
  throw new Error(`${scope ?? "界面"} 里没有系统菜单`);
}

function nativeName(app: App, selector: string): string | undefined {
  try {
    return app.nativeProps(selector)?.name;
  } catch {
    // 这个编号的视图不是系统组件。
    return undefined;
  }
}
