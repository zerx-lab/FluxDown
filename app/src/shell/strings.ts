// 组件自带文字的翻译，随语言更新。
import { computed } from "nsh";
import { t } from "../i18n";
import type { UiStrings } from "../ui";

export const componentStrings = computed<UiStrings>(() => ({
  close: t("close"),
  cancel: t("cancel"),
  back: t("back"),
  clear: t("backdropImageClear"),
  search: t("mobileSearchTitle"),
  noMatches: t("appNoMatches"),
  done: t("mobileViewDone"),
  selectAll: t("selectAll"),
  deselectAll: t("deselectAll"),
  moreActions: t("moreActions"),
  details: t("detail"),
  increase: t("mobileStepIncrease"),
  decrease: t("mobileStepDecrease"),
  unit: t("appUnit"),
  timeUnset: t("queueScheduleTimeUnset"),
  setTime: (time: string) => t("appQueueSetTime", { time }),
  hour: t("scheduleHourLabel"),
  minute: t("scheduleMinuteLabel"),
  numberMissing: t("appHostSetNumberEmpty"),
  outOfRange: (min: string, max: string | null) =>
    max === null ? t("appHostSetNumberMin", { min }) : t("appHostSetNumberRange", { min, max }),
  showSecret: t("appShowContent"),
  hideSecret: t("appHideContent"),
  reorder: t("mobileGeneralReorder"),
  moveUp: t("mobileGeneralMoveUp"),
  moveDown: t("mobileGeneralMoveDown"),
  resizeSheet: t("appResizeSheet"),
  loading: t("mobileLoading"),
  hasUpdates: t("appHasUpdates"),
}));
