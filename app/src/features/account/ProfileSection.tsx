// 资料：头像、昵称、Origin ID。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { isCancelled, native } from "../../bridge";
import { t } from "../../i18n";
import { canEditOriginId } from "../../shared/account";
import type { AgentSessionDto } from "../../shared/protocol";
import { confirm, router, toast, usePageHost } from "../../shell";
import { type ActionEntry, ActionMenu, Button, IconButton, Row, Section, Text } from "../../ui";
import { Avatar } from "./Avatar";
import { avatarErrorText } from "./AvatarCropSheet";
import { hostLeft, lateFailureText } from "./form";
import { displayName } from "./model";

const AVATAR_SIZE = 64;

export function ProfileSection(props: { session: AgentSessionDto }): JSX.Element {
  const host = usePageHost();
  const user = () => props.session.user;
  const busy = signal(false);

  const guarded = async (work: () => Promise<void>, describe: (error: unknown) => string) => {
    if (busy()) return;
    busy.set(true);
    try {
      await work();
    } catch (error) {
      if (isCancelled(error)) return;
      Haptics.notification("error");
      toast.show({ tone: "error", text: describe(error) });
    } finally {
      busy.set(false);
    }
  };
  const pick = () =>
    guarded(async () => {
      const image = await native.image.pickAvatar();
      if (!hostLeft(host, t("accountAvatarChange"))) router.present({ name: "avatarCrop", image });
    }, avatarErrorText);
  const clear = async () => {
    const chosen = await confirm({
      title: t("appAccountAvatarRemoveTitle"),
      message: t("appAccountAvatarRemoveMessage"),
      actions: [{ id: "remove", label: t("accountAvatarRemove"), destructive: true }],
    });
    // 确认框开着时可能换了主机。
    if (chosen === null || hostLeft(host, t("accountAvatarRemove"))) return;
    await guarded(
      async () => void (await host.rpc.agent.profile.clearAvatar()),
      (error) => lateFailureText(host, t("accountAvatarRemove"), error, avatarErrorText(error)),
    );
  };

  const avatarActions = (): ActionEntry[] => [
    { id: "change", label: t("accountAvatarChange"), icon: "image", onSelect: () => void pick() },
    { id: "remove", label: t("accountAvatarRemove"), icon: "trash-2", destructive: true, onSelect: () => void clear() },
  ];
  const copyOriginId = async () => {
    await native.clipboard.write({ text: String(user().originId) });
    toast.show({ tone: "success", text: t("accountOriginIdCopied") });
  };

  return (
    <Section>
      <View class="flex-row items-center gap-4 p-4">
        <Avatar url={user().avatarUrl} name={displayName(user())} size={AVATAR_SIZE} />
        <View class="min-w-0 flex-1 gap-1">
          <Text variant="heading" lines={2}>
            {displayName(user())}
          </Text>
          <View class="-ml-3 items-start">
            <If
              when={user().avatarUrl}
              else={
                <Button
                  variant="ghost"
                  size="sm"
                  label={t("accountAvatarChange")}
                  busy={busy()}
                  disabled={host.data.readonly()}
                  onPress={() => void pick()}
                  testID="account-avatar"
                />
              }
            >
              <ActionMenu
                align="start"
                items={avatarActions()}
                trigger={
                  <Button
                    variant="ghost"
                    size="sm"
                    label={t("accountAvatarChange")}
                    busy={busy()}
                    disabled={host.data.readonly()}
                    testID="account-avatar"
                  />
                }
              />
            </If>
          </View>
        </View>
      </View>
      <Row
        title={t("appAccountNickname")}
        readOnly={host.data.readonly()}
        onPress={() => router.present({ name: "accountNickname" })}
        testID="account-nickname"
      />
      <If when={user().originId !== null}>
        <Row
          title="Origin ID"
          value={String(user().originId)}
          readOnly={host.data.readonly()}
          onPress={canEditOriginId(props.session) ? () => router.present({ name: "accountOriginId" }) : undefined}
          control={<IconButton icon="copy" label={t("appAccountOriginIdCopy")} tone="muted" onPress={() => void copyOriginId()} />}
          testID="account-origin-id"
        />
      </If>
    </Section>
  );
}
