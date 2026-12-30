// 外观：颜色模式、主题色、字号、界面布局与文件图标。改动立即用到整个界面。
import type { JSX } from "nsh";
import { fontScale, View } from "nsh";
import { t } from "../../../i18n";
import { usePageHost } from "../../../shell";
import { appearance, COLOR_SCHEMES, type ColorScheme } from "../../../store";
import { ACCENT_SCHEME_KEY } from "../../../theme";
import { FileIcon, Page, Row, Section, Segmented } from "../../../ui";
import { onThisPhone } from "../../downloads/actions/files";
import { HostPart } from "../HostSettings";
import { saveError } from "../services/text";
import { AccentPicker } from "./AccentPicker";
import { SettingItem } from "./focus";
import { HostToggle, lines, type ListOption, OptionList, Problem, useSyncNote } from "./rows";

export const THEME_MODE = "appearance.theme_mode";
export const ICON_PACK = "appearance.file_icon_pack";
export const STATUS_FILTER = "ui.show_sidebar_status";
/** 字号跟随系统，没有对应的偏好。 */
export const TEXT_SIZE = "text_size";

const MODES: Record<ColorScheme, () => string> = {
  system: () => t("themeModeSystem"),
  light: () => t("themeModeLight"),
  dark: () => t("themeModeDark"),
};

/** 设置首页右侧显示的当前值。 */
export const themeValue = (): string => MODES[appearance.colorScheme()]();

/** 「系统」图标只有电脑上有，手机上用「简约」代替；不认识的图标包用默认的，与 `setFileIconPack` 一致。 */
const PACKS = ["builtin:zerx-color", "builtin:lucide", "builtin:material", "builtin:catppuccin", "builtin:thunder"] as const;
type Pack = (typeof PACKS)[number];

const packOptions = (): ListOption<Pack>[] => [
  { id: "builtin:zerx-color", label: t("fileIconPackZerx") },
  { id: "builtin:lucide", label: t("fileIconPackLucide") },
  { id: "builtin:material", label: t("fileIconPackMaterial") },
  { id: "builtin:catppuccin", label: t("fileIconPackCatppuccin") },
  { id: "builtin:thunder", label: t("fileIconPackThunder") },
];

const shownPack = (): Pack => {
  const chosen = appearance.fileIconPack();
  return PACKS.find((pack) => pack === chosen) ?? (chosen === "builtin:system" ? "builtin:lucide" : "builtin:zerx-color");
};

export function AppearancePage(): JSX.Element {
  return (
    <Page title={t("setPageAppearance")} variant="pushed">
      <HostPart>{() => <Look />}</HostPart>
      <SettingItem id={TEXT_SIZE}>
        <Section title={t("setSecText")}>
          <Row
            title={t("mobileSystemTextSize")}
            description={t("mobileSystemTextSizeDesc")}
            value={`${Math.round(fontScale() * 100)}%`}
            testID="text-size"
          />
        </Section>
      </SettingItem>
      <Section title={t("setSubLayout")}>
        <HostToggle name={STATUS_FILTER} title={t("appStatusFilter")} description={t("appStatusFilterDetail")} />
      </Section>
      <HostPart>{() => <IconPacks />}</HostPart>
    </Page>
  );
}

/** 本机存一份，也交给当前主机，那边的界面会跟着变；断开时照样能改，连上后再补发。 */
function Look(): JSX.Element {
  const host = usePageHost();
  const synced = useSyncNote(THEME_MODE, ACCENT_SCHEME_KEY, ICON_PACK);
  const reach = () =>
    lines(onThisPhone() ? undefined : t("appAppearanceOnHost", { host: host.name() }), synced());
  return (
    <>
      <SettingItem id={THEME_MODE}>
        <Section title={t("setThemeMode")} description={reach()} plain>
          <Segmented
            options={COLOR_SCHEMES.map((scheme) => ({ key: scheme, label: MODES[scheme]() }))}
            selected={appearance.colorScheme()}
            onSelect={(scheme) => appearance.setColorScheme(scheme)}
            accessibilityLabel={t("setThemeMode")}
          />
          <Problem text={saveError(host, THEME_MODE)} />
        </Section>
      </SettingItem>
      <AccentPicker />
    </>
  );
}

function IconPacks(): JSX.Element {
  const host = usePageHost();
  return (
    <SettingItem id={ICON_PACK}>
      <OptionList
        title={t("setFileIconPack")}
        lead={<IconPreview />}
        options={packOptions()}
        selected={shownPack()}
        onSelect={(pack) => appearance.setFileIconPack(pack)}
        error={saveError(host, ICON_PACK)}
        testID="icon-pack"
      />
    </SettingItem>
  );
}

/** 覆盖几个大类，换图标包时一眼看出差别。 */
const SAMPLES = ["video.mp4", "music.flac", "photo.jpg", "document.pdf", "archive.zip", "installer.apk"];

function IconPreview(): JSX.Element {
  return (
    <View class="flex-row flex-wrap items-center justify-between gap-2 px-4 py-4" accessibilityElementsHidden testID="icon-preview">
      <Each of={SAMPLES}>{(name) => <FileIcon name={name()} />}</Each>
    </View>
  );
}
