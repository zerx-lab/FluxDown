// 写这一页所属主机的设置。没有保存成功时，界面还在就写在行内，已经离开就用提示条说明。
import { cleanup, untracked } from "nsh";
import { t } from "../../../i18n";
import type { JsonValue } from "../../../shared/protocol";
import { reasonOf, toast, usePageHost } from "../../../shell";

export interface Saver {
  /** 用提示条说明哪一项没有保存、为什么。 */
  tell(title: string, reason: string): void;
  /** 界面已经不在时才提示；还在时由调用处写在行内。 */
  tellIfGone(title: string, reason: string): void;
  /** 写一个键，返回是否保存成功；还在界面上时原因见 `settings.error`。 */
  set(name: string, title: string, value: JsonValue): Promise<boolean>;
}

/** 在组件体内调用。`open` 由面板给出：是否还开着，正在退场的不算。 */
export function useSaver(open: () => boolean = () => true): Saver {
  const host = usePageHost();
  let gone = false;
  cleanup(() => {
    gone = true;
  });
  const tell = (title: string, reason: string) =>
    toast.show({ tone: "error", text: t("appHostSetLeftUnsaved", { host: host.name(), name: title, reason }) });
  const tellIfGone = (title: string, reason: string) => {
    if (gone || !untracked(open)) tell(title, reason);
  };
  return {
    tell,
    tellIfGone,
    set: async (name, title, value) => {
      const saved = await host.settings.set(name, value);
      if (!saved) {
        const error = untracked(() => host.settings.error(name));
        tellIfGone(title, error === null ? t("localServiceConflict") : reasonOf(error, host.name()));
      }
      return saved;
    },
  };
}
