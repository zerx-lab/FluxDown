// 局域网权限被拒、查找没能开始时的说明；一切正常时不占位置。
import type { JSX } from "nsh";
import { effect, signal } from "nsh";
import { launch, native } from "../../bridge";
import { t } from "../../i18n";
import { Banner, type BannerProps } from "../../ui";
import type { Discovery } from "./discovery";

function deniedBanner(): BannerProps {
  return {
    tone: "warning",
    title: t("appLanDenied"),
    message: t(launch.platform === "ios" ? "mobileDiagLocalNetHint" : "appLanDeniedAndroid"),
    actions: [
      { label: t("doctorActionOpenSettings"), icon: "settings", onPress: () => void native.system.openSettings({ page: "app" }) },
    ],
  };
}

export function LocalNetworkNotice(props: { discovery: Discovery }): JSX.Element {
  const banner = (): BannerProps | null => {
    switch (props.discovery.state()) {
      case "searching":
        return null;
      case "denied":
        return deniedBanner();
      case "failed":
        return {
          tone: "warning",
          title: t("appLanFailed"),
          message: t("appLanFailedHint"),
          actions: [{ label: t("mobileRetry"), icon: "refresh-cw", onPress: props.discovery.retry }],
        };
    }
  };
  return <If when={banner()}>{(shown) => <Banner {...shown()} />}</If>;
}

/** 有主机连不上时检查局域网权限：被拒就说明，连不上未必是主机的问题。 */
export function LocalNetworkDenied(props: { unreachable: boolean }): JSX.Element {
  const denied = signal(false);
  effect(() => {
    if (!props.unreachable) {
      denied.set(false);
      return;
    }
    let left = false;
    void native.permission.status({ name: "localNetwork" }).then(({ state }) => {
      if (!left) denied.set(state === "denied");
    });
    return () => {
      left = true;
    };
  });
  return (
    <If when={denied()}>
      <Banner {...deniedBanner()} />
    </If>
  );
}
