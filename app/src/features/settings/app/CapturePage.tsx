// 下载接管：浏览器与别的应用怎样把下载交过来。登记为外部下载器、磁贴与读剪贴板只有安卓有。
// 收到后怎样处理在「下载任务」页。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { native } from "../../../bridge";
import { t } from "../../../i18n";
import { reasonOf } from "../../../shell";
import { Page, Row, Section } from "../../../ui";
import { openSystemSettings } from "./device";
import { SettingItem } from "./focus";
import { PrefSwitch } from "./rows";

export const READ_CLIPBOARD = "mobile.clipboard_on_new";
/** 由系统管理、没有对应偏好的两项。 */
export const DEFAULT_LINKS = "default_links";
export const TILE = "quick_settings_tile";

export function CapturePage(): JSX.Element {
  return (
    <Page title={t("setPageCapture")} variant="pushed">
      <Browsers />
      <Shortcuts />
    </Page>
  );
}

function Browsers(): JSX.Element {
  return (
    <Section title={t("setSecBrowser")}>
      <Row title={t("appCaptureExtension")} description={t("appCaptureExtensionDetail")} />
      <Row title="Firefox" description={t("appCaptureFirefoxDetail")} />
      <Row title={t("appCaptureShare")} description={t("appCaptureShareDetail")} />
      <SettingItem id={DEFAULT_LINKS}>
        <Row
          title={t("appCaptureDefault")}
          description={t("appCaptureDefaultDetail")}
          accessory="external"
          onPress={() => void openSystemSettings("defaultLinks")}
          testID="capture-default"
        />
      </SettingItem>
    </Section>
  );
}

function Shortcuts(): JSX.Element {
  return (
    <Section title={t("setSecClipboard")}>
      <PrefSwitch
        name={READ_CLIPBOARD}
        initial={false}
        title={t("appCaptureClipboard")}
        description={t("appCaptureClipboardDetail")}
      />
      <TileRow />
    </Section>
  );
}

/** 系统支持时直接请求添加；旧系统，或用户没有同意时，写出手动添加的步骤。 */
function TileRow(): JSX.Element {
  const state = signal<"idle" | "asking" | "added" | "manual">("idle");
  const failure = signal<string | null>(null);
  const add = async () => {
    if (untracked(state) === "asking") return;
    state.set("asking");
    failure.set(null);
    try {
      const { result } = await native.tile.request();
      state.set(result === "added" || result === "alreadyAdded" ? "added" : "manual");
    } catch (error) {
      failure.set(reasonOf(error));
      state.set("manual");
    }
  };
  const detail = () => {
    const name = t("appTileDownloadCopied");
    return state() === "manual" ? t("appCaptureTileManual", { name }) : t("appCaptureTileDetail");
  };
  return (
    <SettingItem id={TILE}>
      <Row
        title={t("appCaptureTile")}
        description={detail()}
        value={state() === "added" ? t("appCaptureTileAdded") : undefined}
        accessory="none"
        busy={state() === "asking"}
        error={failure()}
        onPress={state() === "added" ? undefined : () => void add()}
        testID="capture-tile"
      />
    </SettingItem>
  );
}
