// 设置首页的账户卡：登录状态、套餐、同步。账户属于当前主机，连着别的主机时写出它的名字。
import type { JSX } from "nsh";
import { View } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { fmt, t } from "../../../i18n";
import type { AgentSessionDto } from "../../../shared/protocol";
import { syncPhase } from "../../../shared/sync";
import { router } from "../../../shell";
import { agentField, hosts, session } from "../../../store";
import { Card, Icon, type IconName, Row, Skeleton, Text, type TextTone } from "../../../ui";
import { Avatar } from "../../account/Avatar";
import { displayName, membershipOf } from "../../account/model";

const AVATAR_SIZE = 48;

export function AccountCard(): JSX.Element {
  /** 还没有数据为 undefined；没登录为 null。 */
  const account = () => agentField("session");
  return (
    <If when={account() !== undefined} else={<Loading />}>
      <If when={account()} else={<SignedOut />}>
        {(current) => <SignedIn session={current()} />}
      </If>
    </If>
  );
}

/** 连不上主机时，原因与重试在页首横幅里，这里不占位。 */
function Loading(): JSX.Element {
  return (
    <If when={session.error() === null}>
      <Card>
        <View class="flex-row items-center gap-3 p-4">
          <Skeleton width={AVATAR_SIZE} height={AVATAR_SIZE} />
          <View class="flex-1 gap-2">
            <Skeleton width="50%" height={20} />
            <Skeleton width="70%" />
          </View>
        </View>
      </Card>
    </If>
  );
}

const remoteHost = (): string | null => (session.hostId() === LOCAL_HOST_ID ? null : hosts.name(session.hostId()));

function SignedOut(): JSX.Element {
  const title = () => {
    const host = remoteHost();
    return host === null ? t("appSettingsSignIn") : t("appSettingsSignInOn", { host });
  };
  return (
    <Card>
      <Row
        title={title()}
        description={t("appSettingsSignInHint")}
        icon="user-round"
        readOnly={session.readonly()}
        onPress={() => router.present({ name: "signIn" })}
        testID="settings-sign-in"
      />
    </Card>
  );
}

interface SyncLook {
  icon: IconName;
  text: string;
  tone: TextTone;
}

function syncLook(): SyncLook {
  const sync = agentField("sync");
  switch (sync === undefined ? "off" : syncPhase(sync)) {
    case "off":
      return { icon: "cloud-off", text: t("appSettingsSyncOff"), tone: "muted" };
    case "halted":
      return { icon: "triangle-alert", text: t("appSyncHalted"), tone: "warning" };
    case "error":
      return { icon: "triangle-alert", text: t("appSyncFailed"), tone: "warning" };
    case "connecting":
      return { icon: "cloud", text: t("cloudSyncStatusConnecting"), tone: "muted" };
    case "syncing":
      return { icon: "cloud-upload", text: t("cloudSyncStatusSyncing"), tone: "muted" };
    case "synced":
      return { icon: "cloud", text: t("cloudSyncStatusSynced"), tone: "muted" };
  }
}

function planText(account: AgentSessionDto): string {
  const membership = membershipOf(account, Date.now());
  switch (membership.kind) {
    case "free":
      return t("appAccountPlanFree");
    case "expired":
      return `${membership.name} · ${t("appAccountPlanExpired", { date: fmt.date(membership.endsAt / 1000) })}`;
    default:
      return membership.name;
  }
}

function SignedIn(props: { session: AgentSessionDto }): JSX.Element {
  const name = () => displayName(props.session.user);
  const plan = () => {
    const host = remoteHost();
    const text = planText(props.session);
    return host === null ? text : `${text} · ${host}`;
  };
  return (
    <Card
      onPress={() => router.open({ name: "account" })}
      accessibilityLabel={[t("settingsCatAccount"), name(), plan(), syncLook().text].join(", ")}
      testID="settings-account"
    >
      <View class="flex-row items-center gap-3 p-4">
        <Avatar url={props.session.user.avatarUrl} name={name()} size={AVATAR_SIZE} />
        <View class="min-w-0 flex-1 gap-0.5">
          <Text variant="body-strong" lines={2}>
            {name()}
          </Text>
          <Text variant="meta" tone="muted" lines={2}>
            {plan()}
          </Text>
          <View class="flex-row items-center gap-1.5">
            <Icon name={syncLook().icon} size={16} tone={syncLook().tone} />
            <Text variant="meta" tone={syncLook().tone} class="min-w-0 shrink">
              {syncLook().text}
            </Text>
          </View>
        </View>
        <Icon name="chevron-right" size={20} tone="muted" />
      </View>
    </Card>
  );
}
