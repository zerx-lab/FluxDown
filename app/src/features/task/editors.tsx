// 详情里就地展开的编辑区。失败原因留在编辑区里，输入不丢。
import type { JSX } from "nsh";
import { computed, untracked, View } from "nsh";
import { type MessageKey, t } from "../../i18n";
import { canChangeUrl, isValidTaskProxyUrl, shareUrl, taskRecoverySource } from "../../shared/downloads";
import { MAX_TASK_SEGMENTS, threadsRisk } from "../../shared/links";
import { openPage, pageIcon, PasteButton, taskAction, usePageHost } from "../../shell";
import { Button, Field, NumberField, Text, TextArea } from "../../ui";
import { type SaveFailure, saveLimit, submit, type TaskChange } from "./edit";
import { EDIT_TITLES, type EditKey, type Saver, useSaver } from "./editing";
import { Editor, EditorFrame, resumeStopped, retryIfFailed, speedUnits } from "./fields";
import { awaitsRetry } from "./model";
import { hasLoginHeader, headerLines, parseHeaders, parseTags } from "./rules";
import { useTaskScope } from "./scope";

export interface TaskEditorProps {
  taskId: string;
}

interface EditorSaver {
  key: EditKey;
  props: TaskEditorProps;
  submit: (force: boolean) => Promise<SaveFailure | null>;
  /** 保存并收起之后。 */
  after?: () => Promise<void>;
}

function useEditorSaver({ key, props, submit, after }: EditorSaver): Saver {
  const { slot } = useTaskScope();
  return useSaver({
    taskId: () => props.taskId,
    what: EDIT_TITLES[key],
    busy: slot.saving(key),
    submit,
    reset: () => slot.restart(key),
    done: () => {
      slot.close(key);
      return after?.();
    },
  });
}

interface PropertySaver extends Omit<EditorSaver, "submit"> {
  /** 要提交的改动；输入不正确时给出原因。 */
  change: () => TaskChange | string;
}

/** 任务属性的编辑：以打开时的值为基线提交，别处改过同一项时由用户选用哪一份。 */
function usePropertySaver({ change, ...options }: PropertySaver): Saver {
  const { editable, slot } = useTaskScope();
  return useEditorSaver({
    ...options,
    submit: (force): Promise<SaveFailure | null> => {
      const next = change();
      if (typeof next === "string") return Promise.resolve({ reason: next, conflict: false });
      return editable.save(next, force ? null : slot.opened(options.key).snapshot);
    },
  });
}

const LINK_ERRORS: Readonly<Record<string, MessageKey>> = {
  "invalid-url": "webChangeUrlErrInvalidUrl",
  "task-active": "webChangeUrlErrTaskActive",
  "task-completed": "webChangeUrlErrTaskCompleted",
  "protocol-unsupported": "webChangeUrlErrProtocolUnsupported",
  "protocol-mismatch": "webChangeUrlErrProtocolMismatch",
  "credential-origin-mismatch": "errReasonChangeUrlCredentialOrigin",
  "checkpoint-unsupported": "errReasonChangeUrlCheckpoint",
  "not-found": "mobileTaskGone",
};

/** 换成同一个文件的新地址；失败的任务换好后接着重试。 */
export function LinkEditor(props: TaskEditorProps): JSX.Element {
  const host = usePageHost();
  const { editable, slot } = useTaskScope();
  const draft = slot.draft("link", "url", () => "");
  // 等自动重试的也算：换了链接，主机就撤掉那次重试，不接着开始会一直停着。
  const failed = () => {
    const view = host.data.taskView(props.taskId);
    return view !== undefined && (view.state === "failed" || awaitsRetry(view));
  };
  let resumes = false;
  const saver = useEditorSaver({
    key: "link",
    props,
    submit: () => {
      resumes = untracked(failed);
      return submit(host, () => host.rpc.daemon.task.changeUrl({ taskId: props.taskId, url: draft.value().trim() }), LINK_ERRORS);
    },
    after: async () => {
      if (resumes) await resumeStopped(host, props.taskId);
    },
  });
  const allowed = computed(() => {
    const view = host.data.taskView(props.taskId);
    return view !== undefined && canChangeUrl(view);
  });
  const page = computed(() => {
    const snapshot = editable.snapshot();
    const dto = host.data.task(props.taskId);
    // 属性里记的是用户给的原链接；经插件解析的任务，任务表的 `url` 是解析出来的地址。
    const found = snapshot === null || dto === undefined ? null : taskRecoverySource(snapshot, props.taskId, shareUrl(dto));
    return found === null || found.firstRequest ? null : found.url;
  });
  return (
    <If when={allowed()} else={<PauseFirst taskId={props.taskId} />}>
      <Editor edit="link" saver={saver} saveLabel={t(failed() ? "appTaskReplaceRetry" : "webChangeUrl")} disabled={draft.value().trim() === ""}>
        <TextArea
          label={t("appTaskNewLink")}
          hint={t("appTaskNewLinkHint")}
          kind="code"
          autoFocus
          value={draft.value()}
          onChange={(value) => draft.set(value)}
          error={saver.error()}
          trailing={<PasteButton onPaste={(text) => draft.set(text.trim())} />}
          testID="task-link-input"
        />
        <If when={page()}>
          {(url) => (
            <View class="-my-1 -ml-3 flex-row">
              <Button
                variant="ghost"
                size="sm"
                icon={pageIcon()}
                label={t("detailOpenSourcePage")}
                onPress={() => void openPage(url())}
                testID="task-link-page"
              />
            </View>
          )}
        </If>
      </Editor>
    </If>
  );
}

/** 下载中不能换链接：写明原因，并给出能换的那一步。 */
function PauseFirst(props: TaskEditorProps): JSX.Element {
  const { data } = usePageHost();
  const { slot } = useTaskScope();
  const pause = () => {
    const dto = data.peekTask(props.taskId);
    if (dto !== undefined) void taskAction("pause")?.run([dto]);
  };
  return (
    <EditorFrame
      testID="task-link-blocked"
      actions={
        <>
          <Button variant="ghost" size="sm" label={t("cancel")} onPress={() => slot.close("link")} />
          <Button variant="secondary" size="sm" label={t("pause")} disabled={data.readonly()} onPress={pause} testID="task-link-pause" />
        </>
      }
    >
      <Text>{t("appTaskLinkPauseFirst")}</Text>
    </EditorFrame>
  );
}

export function LimitEditor(props: TaskEditorProps): JSX.Element {
  const host = usePageHost();
  const { slot } = useTaskScope();
  const draft = slot.draft<number | null>("limit", "bytes", () => slot.opened("limit").limit || null);
  const saver = useEditorSaver({
    key: "limit",
    props,
    submit: (force) => saveLimit(host, props.taskId, draft.value() ?? 0, force ? null : slot.opened("limit").limit),
  });
  return (
    <Editor edit="limit" saver={saver}>
      <NumberField
        label={t("speedLimitTitle")}
        hint={t("appTaskLimitHint")}
        placeholder={t("appTaskNoLimit")}
        units={speedUnits()}
        min={0}
        autoFocus
        value={draft.value()}
        onChange={(value) => draft.set(value)}
        error={saver.error()}
        testID="task-limit-input"
      />
    </Editor>
  );
}

export function ThreadsEditor(props: TaskEditorProps): JSX.Element {
  const host = usePageHost();
  const { slot } = useTaskScope();
  const draft = slot.draft<number | null>("threads", "count", () => slot.opened("threads").snapshot?.segments || null);
  const saver = usePropertySaver({
    key: "threads",
    props,
    change: () => ({ segments: draft.value() ?? 0 }),
    after: () => retryIfFailed(host, props.taskId),
  });
  const risk = () => threadsRisk(draft.value() ?? 0);
  return (
    <Editor edit="threads" saver={saver}>
      <NumberField
        label={t("configuredThreads")}
        hint={t("editThreadsResetHint")}
        placeholder={t("auto")}
        min={0}
        max={MAX_TASK_SEGMENTS}
        autoFocus
        value={draft.value()}
        onChange={(value) => draft.set(value)}
        error={saver.error()}
        testID="task-threads-input"
      />
      <If when={risk() !== "none"}>
        <Text variant="meta" tone={risk() === "danger" ? "destructive" : "warning"}>
          {t(risk() === "danger" ? "threadsRiskSevereTitle" : "threadsRiskTitle")}
        </Text>
      </If>
    </Editor>
  );
}

/** 任务自己的代理地址；其他几种选择在选择面板里直接生效。`initial` 从属性里的代理得出要填的地址。 */
export function ProxyEditor(props: TaskEditorProps & { initial: (proxyUrl: string) => string }): JSX.Element {
  const { slot } = useTaskScope();
  const draft = slot.draft("proxy", "url", () => props.initial(slot.opened("proxy").snapshot?.proxyUrl ?? ""));
  const saver = usePropertySaver({
    key: "proxy",
    props,
    change: () => {
      const proxyUrl = draft.value().trim();
      return isValidTaskProxyUrl(proxyUrl) ? { proxyUrl } : t("taskEditProxyInvalid");
    },
  });
  return (
    <Editor edit="proxy" saver={saver} disabled={draft.value().trim() === ""}>
      <Field
        label={t("taskProxy")}
        hint={t("taskEditProxyHint")}
        kind="url"
        placeholder={t("taskProxyPlaceholder")}
        autoFocus
        value={draft.value()}
        onChange={(value) => draft.set(value)}
        onSubmit={saver.save}
        error={saver.error()}
        testID="task-proxy-input"
      />
    </Editor>
  );
}

export function TagsEditor(props: TaskEditorProps): JSX.Element {
  const { slot } = useTaskScope();
  const draft = slot.draft("tags", "text", () => (slot.opened("tags").snapshot?.properties.tags ?? []).join(", "));
  const saver = usePropertySaver({ key: "tags", props, change: () => ({ tags: parseTags(draft.value()) }) });
  return (
    <Editor edit="tags" saver={saver}>
      <Field
        label={t("taskEditTags")}
        hint={t("appTaskTagsHint")}
        autoFocus
        value={draft.value()}
        onChange={(value) => draft.set(value)}
        onSubmit={saver.save}
        error={saver.error()}
        testID="task-tags-input"
      />
    </Editor>
  );
}

/** User-Agent、请求头与 Cookie。只提交动过的几项，主机也不会送回机密内容。 */
export function RequestEditor(props: TaskEditorProps): JSX.Element {
  const host = usePageHost();
  const { slot } = useTaskScope();
  const opened = () => slot.opened("request").snapshot;
  const openedAgent = () => opened()?.properties.userAgent ?? "";
  const openedHeaders = () => headerLines(opened()?.headers ?? {});
  const userAgent = slot.draft("request", "userAgent", openedAgent);
  const headers = slot.draft("request", "headers", openedHeaders);
  /** null 不改，空串清除。 */
  const cookies = slot.draft<string | null>("request", "cookies", () => null);
  const clearing = () => cookies.value() === "";
  const configured = () => opened()?.cookiesConfigured === true;
  const saver = usePropertySaver({
    key: "request",
    props,
    change: () => {
      const change: TaskChange = {};
      const agent = userAgent.value().trim();
      if (agent !== openedAgent()) change.userAgent = agent;
      // 没动过的请求头不检查：主机已经接受了它们。
      if (headers.value() !== openedHeaders()) {
        const parsed = parseHeaders(headers.value());
        if ("badLine" in parsed) return t("appTaskHeaderBadLine", { line: parsed.badLine });
        change.headers = parsed.headers;
      }
      const cookie = cookies.value();
      return cookie === null ? change : { ...change, cookies: cookie.trim(), cookiesEdited: true };
    },
    after: () => retryIfFailed(host, props.taskId),
  });
  return (
    <Editor edit="request" saver={saver}>
      <Field
        label="User-Agent"
        kind="code"
        placeholder={t("taskProxyChoiceFollow")}
        value={userAgent.value()}
        onChange={(value) => userAgent.set(value)}
        testID="task-user-agent"
      />
      <TextArea
        label={t("taskEditHeaders")}
        hint={t("appTaskHeadersHint")}
        kind="code"
        conceal={hasLoginHeader(openedHeaders()) ? t("appTaskHeadersConcealed") : undefined}
        value={headers.value()}
        onChange={(value) => headers.set(value)}
        error={saver.cookieError() ? null : saver.error()}
        testID="task-headers"
      />
      <Field
        label="Cookie"
        kind="code"
        secret
        hint={clearing() ? t("appTaskCookieWillClear") : undefined}
        placeholder={configured() && !clearing() ? t("appTaskCookieKept") : t("taskCookiePlaceholder")}
        value={cookies.value() ?? ""}
        // 删光或只剩空白等于不改，清除只由下面的按钮触发。
        onChange={(value) => cookies.set(value.trim() === "" ? null : value)}
        error={saver.cookieError() ? saver.error() : null}
        testID="task-cookie"
      />
      <If when={configured()}>
        <View class="-my-1 -ml-3 flex-row">
          <Button
            variant="ghost"
            size="sm"
            label={t(clearing() ? "mobileGeneralUndo" : "taskEditClearCookies")}
            onPress={() => cookies.set(clearing() ? null : "")}
            testID="task-cookie-clear"
          />
        </View>
      </If>
    </Editor>
  );
}
