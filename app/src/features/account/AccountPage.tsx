// 账户页：资料、套餐、云同步入口、安全、登录设备、退出与注销。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { LOCAL_HOST_ID } from "../../bridge";
import { t } from "../../i18n";
import type { AgentSessionDto } from "../../shared/protocol";
import { HostScoped, OfflineNotice, router, toast, usePageActive, usePageHost } from "../../shell";
import { Banner, Button, EmptyState, Page, Section, Skeleton } from "../../ui";
import { CloudSection, DevicesSection, LeaveSection, SecuritySection } from "./AccountSections";
import { ended, endedText } from "./expiry";
import { accountErrorText, isCurrentHost } from "./form";
import { PlanSection } from "./PlanSection";
import { ProfileSection } from "./ProfileSection";

export function AccountPage(): JSX.Element {
  return <HostScoped>{() => <Account />}</HostScoped>;
}

function Account(): JSX.Element {
  const host = usePageHost();
  const { data, rpc } = host;
  const active = usePageActive();
  const refreshing = signal(false);
  const signedIn = () => Boolean(data.agentField("session"));

  const refresh = async () => {
    await Promise.all([rpc.agent.auth.refreshProfile(), rpc.agent.device.list()]);
  };
  // 每次回到这一页都取最新的套餐与设备；失败时仍显示已有内容，下拉刷新会说明原因。
  effect(() => {
    if (active() && signedIn() && !data.readonly()) untracked(() => void refresh().catch(() => null));
  });
  const pull = async () => {
    if (refreshing()) return;
    refreshing.set(true);
    try {
      await refresh();
    } catch (error) {
      if (isCurrentHost(host)) toast.show({ tone: "error", text: accountErrorText(error) });
    } finally {
      refreshing.set(false);
    }
  };

  return (
    <Page
      title={t("settingsCatAccount")}
      variant="pushed"
      refreshing={refreshing()}
      onRefresh={signedIn() && !data.readonly() ? () => void pull() : undefined}
    >
      <If when={data.readonly() && data.agentField("session") !== undefined}>
        <OfflineNotice />
      </If>
      <If when={data.agentField("session") === undefined}>
        <Placeholder />
      </If>
      <If when={data.agentField("session") === null}>
        <SignedOut />
      </If>
      <If when={data.agentField("session")}>{(current) => <SignedIn session={current()} />}</If>
    </Page>
  );
}

function SignedIn(props: { session: AgentSessionDto }): JSX.Element {
  return (
    <>
      <ProfileSection session={props.session} />
      <PlanSection session={props.session} />
      <CloudSection />
      <SecuritySection user={props.session.user} />
      <DevicesSection session={props.session} />
      <LeaveSection />
    </>
  );
}

function SignedOut(): JSX.Element {
  const host = usePageHost();
  return (
    <>
      <If when={ended()}>
        {(why) => <Banner tone="warning" title={t("mobileSessionRevokedTitle")} message={endedText(why().reason)} />}
      </If>
      <EmptyState
        icon="user-round"
        title={host.hostId === LOCAL_HOST_ID ? t("appAccountSignedOut") : t("appAccountSignedOutOn", { host: host.name() })}
        message={t("accountHeroSubtitle")}
      />
      <Button
        block
        label={t("accountLogin")}
        disabled={host.data.readonly()}
        onPress={() => router.present({ name: "signIn" })}
        testID="account-sign-in"
      />
    </>
  );
}

function Placeholder(): JSX.Element {
  return (
    <Section title={t("settingsCatAccount")}>
      <View class="flex-row items-center gap-4 p-4">
        <Skeleton width={64} height={64} />
        <View class="flex-1 gap-2">
          <Skeleton width="50%" height={20} />
          <Skeleton width="70%" />
        </View>
      </View>
    </Section>
  );
}
