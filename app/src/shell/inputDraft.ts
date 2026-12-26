// 界面层「离开才保存」的输入框用的草稿：由页面保管，离开后没保存的用提示条说明。
import { untracked } from "nsh";
import { t } from "../i18n";
import { hosts, session } from "../store";
import type { UseFieldDraft } from "../ui";
import { PageHostScope } from "./HostScoped";
import { usePageDraft } from "./page";
import { toast } from "./toast";

export const useInputDraft: UseFieldDraft = (key, save) => {
  const hostId = PageHostScope()?.hostId ?? untracked(() => session.hostId());
  const draft = usePageDraft(key, save);
  return {
    ...draft,
    tell: (name, reason) =>
      toast.show({
        tone: "error",
        text: untracked(() => t("appHostSetLeftUnsaved", { host: hosts.name(hostId), name, reason })),
      }),
  };
};
