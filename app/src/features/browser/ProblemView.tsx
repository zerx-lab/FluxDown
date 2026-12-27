// 网页打不开、证书有问题、网页进程停止时的整页说明。
import type { JSX } from "nsh";
import { network, Scroll, signal, View } from "nsh";
import { type MessageKey, t } from "../../i18n";
import { Button, EmptyState, type EmptyStateProps, PAGE_COLUMN, PAGE_MARGIN, Text } from "../../ui";
import { siteOf } from "./address";
import type { PageProblem } from "./component";
import { send } from "./tabs";

/** 外壳给出的证书问题代号。 */
const CERTIFICATE: Record<string, MessageKey> = {
  expired: "appWebCertExpired",
  notYetValid: "appWebCertNotYetValid",
  hostMismatch: "appWebCertHostMismatch",
  untrusted: "appWebCertUntrusted",
  dateInvalid: "appWebCertDateInvalid",
};

type Explained = Pick<EmptyStateProps, "icon" | "title" | "message">;

function explain(problem: PageProblem): Explained {
  const site = siteOf(problem.url) || problem.url;
  switch (problem.code) {
    case "certificate":
      return {
        icon: "shield-alert",
        title: t("appWebCertTitle", { site }),
        message: `${t(CERTIFICATE[problem.message] ?? "appWebCertInvalid")}\n${t("appWebCertRisk")}`,
      };
    case "crashed":
      return { icon: "circle-alert", title: t("appWebStopped"), message: t("appWebStoppedDetail") };
    case "http":
      return { icon: "circle-alert", title: t("appWebHttp", { site }), message: t("appWebHttpDetail", { code: problem.message }) };
    default:
      if (!network().online) return { icon: "wifi-off", title: t("appWebOffline"), message: t("appWebOfflineDetail") };
  }
  switch (problem.code) {
    case "dns":
      return { icon: "globe", title: t("appWebDns", { site }), message: t("appWebDnsDetail") };
    case "timeout":
      return { icon: "clock", title: t("appWebTimeout", { site }), message: t("appWebTimeoutDetail") };
    case "connect":
      return { icon: "globe", title: t("appWebConnect", { site }), message: t("appWebConnectDetail") };
    default:
      return { icon: "circle-alert", title: t("appWebOther"), message: problem.text ?? t("appWebOtherDetail") };
  }
}

export interface ProblemViewProps {
  tabId: string;
  problem: PageProblem;
  onBack: () => void;
}

export function ProblemView(props: ProblemViewProps): JSX.Element {
  const expanded = signal(false);
  const unsafe = () => props.problem.code === "certificate";
  const action = () =>
    unsafe()
      ? { label: t("back"), onPress: () => props.onBack() }
      : { label: t("btGuardReload"), onPress: () => send(props.tabId, "reload") };
  return (
    <View class="absolute inset-0 bg-background" testID="web-problem">
      <Scroll class="flex-1">
        <View class={`items-center pb-8 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
          <EmptyState {...explain(props.problem)} actions={[action()]} />
          <If when={props.problem.code !== "crashed"}>
            <Button
              variant="ghost"
              size="sm"
              label={t("detail")}
              icon={expanded() ? "chevron-up" : "chevron-down"}
              onPress={() => expanded.update((open) => !open)}
            />
          </If>
          <If when={expanded()}>
            <View class="items-center gap-3 self-stretch pt-2">
              <Text variant="meta" tone="muted" align="center" selectable class="self-stretch">
                {props.problem.url}
              </Text>
              <If when={unsafe()}>
                <Button
                  variant="secondary"
                  label={t("appWebProceed")}
                  onPress={() => send(props.tabId, "proceedCertificate")}
                  testID="web-proceed"
                />
              </If>
            </View>
          </If>
        </View>
      </Scroll>
    </View>
  );
}
