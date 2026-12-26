// 配对面板与来电面板共用的小件：短码、倒计时、平台名称与图标。
import type { Accessor, JSX } from "nsh";
import { cleanup, signal, View } from "nsh";
import { t } from "../../i18n";
import { secondsUntil } from "../../shared/settings";
import type { IconName } from "../../ui";
import { Spinner, Text } from "../../ui";
import { groupDigits, spellDigits } from "./text";

/** 距截止时刻的秒数，每秒更新；在组件体内调用。 */
export function useSecondsLeft(deadline: () => number): Accessor<number> {
  const now = signal(Date.now());
  const timer = setInterval(() => now.set(Date.now()), 500);
  cleanup(() => clearInterval(timer));
  return () => secondsUntil(deadline(), now());
}

/** 双方要核对的数字。 */
export function Digits(props: { sas: string }): JSX.Element {
  return (
    <View class="items-center self-stretch rounded-container bg-muted px-4 py-6">
      <Text variant="metric" align="center" accessibilityLabel={spellDigits(props.sas)} testID="pairing-digits">
        {groupDigits(props.sas)}
      </Text>
    </View>
  );
}

export function Progress(props: { text: string; detail?: string }): JSX.Element {
  return (
    <View class="flex-row items-center gap-3 self-stretch py-2" accessibilityLiveRegion="polite">
      <Spinner size={24} tone="primary" accessibilityLabel={null} />
      <View class="min-w-0 flex-1 gap-0.5">
        <Text weight="medium">{props.text}</Text>
        <If when={props.detail}>
          {(detail) => (
            <Text variant="meta" tone="muted" numeric>
              {detail()}
            </Text>
          )}
        </If>
      </View>
    </View>
  );
}

export function TimeLeft(props: { deadline: number }): JSX.Element {
  const seconds = useSecondsLeft(() => props.deadline);
  return (
    <Text variant="meta" tone="muted" align="center" numeric>
      {t("appPairTimeLeft", { n: seconds() })}
    </Text>
  );
}

const PLATFORMS: Record<string, () => string> = {
  windows: () => t("accountDevicePlatformWindows"),
  macos: () => t("accountDevicePlatformMacos"),
  linux: () => t("accountDevicePlatformLinux"),
  // 服务端版（NAS、Docker）在配对名册里报的平台。
  server: () => t("appPlatformServer"),
  android: () => t("accountDevicePlatformAndroid"),
  ios: () => t("accountDevicePlatformIos"),
  web: () => t("accountDevicePlatformWeb"),
};

/** 认不出的平台原样显示。 */
export const platformName = (platform: string): string => PLATFORMS[platform.toLowerCase()]?.() ?? platform;

export function platformIcon(platform: string | null | undefined): IconName {
  switch ((platform ?? "").toLowerCase()) {
    case "android":
    case "ios":
      return "smartphone";
    case "linux":
    case "server":
      return "server";
    case "web":
      return "globe";
    default:
      return "monitor";
  }
}
