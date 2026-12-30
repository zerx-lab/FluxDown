// 插件的平台登录：打开先查状态 → 开始 →（二维码每 2 秒自动查一次，其他验证手动查）→ 成功；可注销。
// 轮询只在这一页看得见时进行；离开页面时让主机丢掉没走完的会话。插件自带登录界面时改为打开它。
import type { JSX } from "nsh";
import { cleanup, computed, effect, Image, signal, untracked, View } from "nsh";
import { native } from "../../../bridge";
import { t } from "../../../i18n";
import type { PluginDto } from "../../../shared/protocol";
import {
  applyPluginAuthResponse,
  dataImageChallengeSrc,
  isQrcodeChallenge,
  type PluginAuthState,
  safeHttpUrl,
  truncateChallengeText,
} from "../../../shared/plugins";
import { activeAuthViewOf } from "../../../shared/pluginView";
import {
  confirm,
  lostRequestText,
  openOutside,
  reasonOf,
  router,
  toast,
  usePageActive,
  usePageHost,
  usePageLeave,
  usePageState,
} from "../../../shell";
import { Banner, Button, Field, Row, Section, Skeleton, Text } from "../../../ui";
import { pluginFailureText } from "./errors";
import { pluginName } from "./state";

const POLL_MS = 2000;
const QR_SIZE = 220;

type Action = "status" | "begin" | "poll" | "logout";

const INITIAL: PluginAuthState = { status: "", sessionId: "", authRef: "", challenge: null, challengeType: null, message: null };

export function PluginLogin(props: { plugin: PluginDto }): JSX.Element {
  return (
    <If when={activeAuthViewOf(props.plugin)} else={<LoginFlow plugin={props.plugin} />}>
      {(view) => (
        <Section title={t("pluginAuthButton")}>
          <Row
            title={t("pluginAuthButton")}
            icon="log-in"
            onPress={() => router.push({ name: "pluginView", identity: untracked(() => props.plugin.identity), view: untracked(() => view().id) })}
            testID="plugin-login-view"
          />
        </Section>
      )}
    </If>
  );
}

function LoginFlow(props: { plugin: PluginDto }): JSX.Element {
  const host = usePageHost();
  const identity = untracked(() => props.plugin.identity);
  const active = usePageActive();
  // 页面视图重建（转屏）时登录会话还在。
  const auth = usePageState<PluginAuthState>("plugin-auth", () => INITIAL);
  const site = usePageState("plugin-auth-site", () => "");
  const input = usePageState("plugin-auth-input", () => "");
  const busy = usePageState<Action | null>("plugin-auth-busy", () => null);
  /** 只认最后一次请求的应答：用户的操作可以顶掉还在路上的自动查询。 */
  const sent = untracked(usePageState("plugin-auth-sent", () => ({ last: 0 })));
  /** 自动查询不占住输入框。 */
  const held = () => busy() !== null && busy() !== "poll";
  /** 现在的状态问的是哪个站点：之后的查询与取消都发给它，不跟着输入框走。 */
  const queried = usePageState<string | null>("plugin-auth-queried", () => null);

  // 转屏会重建视图，等应答的还是旧的那份。
  const left = usePageState("plugin-auth-left", () => false);
  /** 让主机丢掉没走完的会话。会话过期也会自己失效，取消失败不用提。 */
  const cancel = (sessionId: string, authRef: string) =>
    void host.rpc.daemon.plugin
      .auth({ identity, action: "cancel", site: untracked(queried) ?? "", authRef, sessionId, input: "" })
      .catch(() => undefined);

  const run = async (action: Action) => {
    const running = untracked(busy);
    if ((running !== null && (action === "poll" || running !== "poll")) || untracked(() => host.data.readonly())) return;
    const mine = ++sent.last;
    const current = untracked(auth);
    const fresh = action === "status";
    busy.set(action);
    if (action !== "poll") auth.update((all) => ({ ...all, message: null }));
    if (fresh || action === "begin") queried.set(untracked(site));
    try {
      const response = await host.rpc.daemon.plugin.auth({
        identity,
        action,
        site: untracked(action === "poll" ? () => queried() ?? "" : site),
        authRef: fresh ? "" : current.authRef,
        sessionId: fresh ? "" : current.sessionId,
        input: fresh ? "" : untracked(input),
      });
      // 等应答时已离开：离开那一刻还不知道会话号。
      if (untracked(left) && action === "begin" && response?.sessionId) {
        cancel(response.sessionId, response.authRef ?? "");
        return;
      }
      if (mine !== sent.last) return;
      if (typeof response?.status !== "string") {
        auth.update((all) => ({ ...all, status: "error", message: t("pluginAuthInvalidResponse") }));
      } else {
        auth.update((all) => applyPluginAuthResponse(all, response, action === "logout"));
      }
    } catch (error) {
      if (mine !== sent.last) return;
      // 断线或超时只是这次没查到：会话还在，二维码照样有效，下次接着查。其他错误说明这次登录走不下去了。
      const missed = action === "poll" && untracked(() => lostRequestText(error, host.name())) !== null;
      auth.update((all) => ({
        ...all,
        ...(missed ? {} : { status: "error", challenge: null }),
        message: t(missed ? "appPluginAuthPollFailed" : "pluginAuthFailed", { message: pluginFailureText(error, host.name()) }),
      }));
    } finally {
      if (mine === sent.last) busy.set(null);
    }
  };

  const logout = async () => {
    const answer = await confirm(
      untracked(() => {
        const names = { name: pluginName(props.plugin), host: host.name() };
        return {
          title: t("appPluginLogoutTitle", names),
          message: t("appPluginLogoutMessage", names),
          actions: [{ id: "logout", label: t("pluginAuthLogout"), destructive: true }],
        };
      }),
    );
    if (answer !== null) await run("logout");
  };

  // 打开这一页就查一次；当时断着线的，连上后补查。
  effect(() => {
    if (!host.data.readonly() && active() && untracked(auth).status === "") {
      untracked(() => void run("status"));
    }
  });

  const qr = computed(() => auth().status === "pending" && auth().sessionId !== "" && isQrcodeChallenge(auth().challengeType));
  const polling = computed(() => qr() && active() && !host.data.readonly());
  effect(() => {
    if (!polling()) return;
    const timer = setInterval(() => void run("poll"), POLL_MS);
    cleanup(() => clearInterval(timer));
  });

  usePageLeave("plugin-auth", () => {
    left.set(true);
    const { sessionId, authRef } = untracked(auth);
    if (sessionId !== "") cancel(sessionId, authRef);
  });

  const loggedIn = () => auth().status === "success" && auth().authRef !== "";
  const pending = () => auth().status === "pending" && auth().sessionId !== "";
  const querySite = () => {
    // 等待登录时站点框锁着；失焦不能用一次新查询顶掉它。
    if (untracked(held) || untracked(pending) || untracked(site) === untracked(queried)) return;
    void run("status");
  };
  const readonly = () => host.data.readonly();

  return (
    <Section title={t("pluginAuthButton")} description={t("pluginAuthDescription")} testID="plugin-login">
      <View class="gap-4 px-4 py-4">
        <Field
          label={t("pluginAuthSiteLabel")}
          placeholder={t("pluginAuthSitePlaceholder")}
          kind="url"
          value={site()}
          disabled={held()}
          readOnly={readonly() || pending()}
          onChange={(value) => site.set(value)}
          returnKey="done"
          onSubmit={querySite}
          onBlur={querySite}
          testID="plugin-login-site"
        />
        <Field
          label={t("pluginAuthInputLabel")}
          placeholder={t("pluginAuthInputPlaceholder")}
          kind="code"
          value={input()}
          disabled={held()}
          readOnly={readonly()}
          onChange={(value) => input.set(value)}
          testID="plugin-login-input"
        />
        <If when={loggedIn()}>
          <Banner tone="success" title={t("pluginAuthSuccess")} />
        </If>
        <If when={pending()}>
          <Text variant="meta" tone="muted">
            {t("pluginAuthPending")}
          </Text>
        </If>
        <If when={auth().challenge !== null}>
          <Challenge value={auth().challenge ?? ""} type={auth().challengeType ?? ""} />
        </If>
        <If when={auth().message}>
          {(message) => (
            <If when={auth().status === "error"} else={<Text variant="meta" selectable>{message()}</Text>}>
              <Banner tone="error" title={message()} />
            </If>
          )}
        </If>
        <If when={readonly()}>
          <Text variant="meta" tone="muted">
            {t("appActionOffline")}
          </Text>
        </If>
        <If when={loggedIn()}>
          <Button variant="secondary" block label={t("pluginAuthLogout")} busy={held()} disabled={readonly()} onPress={() => void logout()} testID="plugin-logout" />
        </If>
        <If when={!loggedIn() && pending() && !qr()}>
          <Button variant="tonal" block label={t("pluginAuthPoll")} busy={busy() !== null} disabled={readonly()} onPress={() => void run("poll")} testID="plugin-login-check" />
        </If>
        <If when={!loggedIn() && !pending()}>
          <Button variant="tonal" block label={t("pluginAuthBegin")} busy={held()} disabled={readonly()} onPress={() => void run("begin")} testID="plugin-login-begin" />
        </If>
      </View>
    </Section>
  );
}

/** 验证内容不可信：只把认得的图片当图片显示，二维码文字由本机编码；从不拿它当图片地址去请求。 */
function Challenge(props: { value: string; type: string }): JSX.Element {
  const dataImage = computed(() => dataImageChallengeSrc(props.value));
  const qrText = computed(() =>
    dataImage() === null && !props.value.toLowerCase().startsWith("data:") && isQrcodeChallenge(props.type) ? props.value : null,
  );
  const encoded = signal<{ text: string; src: string } | null>(null);
  const failed = signal<string | null>(null);
  effect(() => {
    const text = qrText();
    if (text === null) return;
    native.qr.encode({ text }).then(
      ({ dataUrl }) => encoded.set({ text, src: dataUrl }),
      () => failed.set(text),
    );
  });
  // 换了一张二维码，旧的不再显示。
  const image = () => dataImage() ?? (encoded()?.text === qrText() ? (encoded()?.src ?? null) : null);
  const encoding = () => image() === null && qrText() !== null && failed() !== qrText();
  const link = () => (image() !== null || isQrcodeChallenge(props.type) ? null : safeHttpUrl(props.value));
  const copy = async () => {
    await native.clipboard.write({ text: untracked(() => props.value), sensitive: true });
    toast.show({ text: t("apiServiceCopied") });
  };
  const share = async () => {
    const text = untracked(qrText);
    if (text === null) return;
    try {
      await native.qr.share({ text, name: t("pluginAuthQr") });
    } catch (error) {
      toast.show({ tone: "error", text: reasonOf(error) });
    }
  };
  return (
    <View class="items-center gap-3 self-stretch" testID="plugin-challenge">
      <If when={encoding()}>
        <Skeleton width={QR_SIZE} height={QR_SIZE} />
      </If>
      <If when={image()}>
        {(src) => (
          <View class="rounded-control bg-white p-2">
            <Image src={src()} style={{ width: QR_SIZE, height: QR_SIZE, objectFit: "contain" }} accessibilityLabel={t("pluginAuthQr")} />
          </View>
        )}
      </If>
      <If when={image() === null && !encoding()}>
        <Text variant="meta" selectable class="self-stretch">
          {truncateChallengeText(props.value)}
        </Text>
      </If>
      <View class="flex-row flex-wrap justify-center gap-2">
        <If when={qrText() !== null}>
          <Button variant="ghost" size="sm" icon="share-2" label={t("appApiQrShare")} onPress={() => void share()} testID="plugin-challenge-share" />
        </If>
        <Button variant="ghost" size="sm" icon="copy" label={t("apiServiceCopy")} onPress={() => void copy()} testID="plugin-challenge-copy" />
        <If when={link()}>
          {(url) => <Button variant="ghost" size="sm" icon="external-link" label={t("mobilePluginAuthOpenLink")} onPress={() => void openOutside(url())} />}
        </If>
      </View>
    </View>
  );
}
