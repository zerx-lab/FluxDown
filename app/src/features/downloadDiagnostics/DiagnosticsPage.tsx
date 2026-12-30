// 下载主机的快速检查与显式目录探测；不是手机本地设备诊断。
import type { JSX } from "nsh";
import { cleanup, effect, signal, untracked } from "nsh";
import { native } from "../../bridge";
import { t, translate } from "../../i18n";
import { downloadGuidance, findingGuide, limitRate, safeDiagnosticSummary, sampleDelay, taskDisplayName, validFinding, type RpcState } from "../../shared/diagnostics";
import { CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS, hasSelectionDeadline, type DownloadDiagnosticFinding } from "../../shared/protocol";
import { HostScoped, HostTag, router, selections, toast, usePageActive, usePageHost, usePageLeave, type Routes } from "../../shell";
import { session } from "../../store";
import { Banner, Page, Row, Section, Text } from "../../ui";
import { DiagnosticController, type DiagnosticState } from "./controller";
import { diagnosableTask, displayReport } from "./scope";

export function DiagnosticsPage(props: { params: Routes["downloadDiagnostics"] }): JSX.Element {
  return <HostScoped>{() => <DiagnosticBody params={props.params} />}</HostScoped>;
}

function DiagnosticBody(props: { params: Routes["downloadDiagnostics"] }): JSX.Element {
  // 路由的归属在打开时固定，参数改变须建立新的诊断页。
  const params = untracked(() => props.params);
  const host = usePageHost();
  const own = untracked(() => session.current());
  const active = usePageActive();
  const state = signal<DiagnosticState>({ phase: "idle" });
  const expired = signal(false);
  const preview = signal(false);
  const hello = () => host.data.hello();
  const supported = () => hello()?.capabilities.includes(CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS) === true;
  const task = () => params.taskId === undefined ? undefined : host.data.task(params.taskId);
  const matched = () => {
    const value = task();
    return host.hostId === params.hostId && (params.taskId === undefined ||
      (!!value && !!params.createdAt && value.createdAt === params.createdAt && diagnosableTask(value)));
  };
  const connection = () => {
    const id = own.sessionId();
    const value = hello();
    return id && value ? { id, hello: value } : null;
  };
  const source = () => {
    const owner = connection();
    const snapshot = host.data.current;
    if (!owner || !active() || session.current() !== own || !supported() || !matched() ||
      host.data.phase() !== "ready" || !snapshot?.daemonConnected) return null;
    const view: RpcState = {
      hello: owner.hello, snapshot, tableLoad: null,
      connection: { phase: "ready", attempt: 0, nextRetryAt: null, lastError: null, restarting: false },
    };
    return { owner, view };
  };
  const controller = new DiagnosticController(params.taskId, host.rpc.agent.downloadDiagnostics, source, connection, (value) => {
    preview.set(false);
    state.set(value);
  });
  const unsubscribe = host.data.onDiagnosticEvent((event) => controller.event(event));
  const dispose = () => {
    unsubscribe();
    void controller.dispose();
  };
  const close = async () => { await controller.dispose(); };
  host.rpc.beforeClose.add(close);
  usePageLeave("download-diagnostics", dispose);
  cleanup(() => {
    dispose();
    host.rpc.beforeClose.delete(close);
  });
  effect(() => {
    // 依赖会话、可见性、所选任务与连接状态；逐帧事件单独失效，即使同一批回到旧值也不复用。
    source();
    untracked(() => controller.synchronized());
  });
  effect(() => {
    const received = state().received;
    expired.set(false);
    if (received === undefined) return;
    const delay = sampleDelay(received, Date.now());
    if (delay === 0) expired.set(true);
    else {
      const timer = setTimeout(() => expired.set(true), delay);
      cleanup(() => clearTimeout(timer));
    }
  });

  const ready = () => source() !== null && state().phase === "ready";
  const busy = () => ["loading", "planning", "running", "cancelling"].includes(state().phase);
  const visible = () => state().report ? displayReport(state().report!) : undefined;
  const summary = () => visible() ? safeDiagnosticSummary(translate, visible()!) : "";
  const guide = () => downloadGuidance(visible()?.findings ?? [], params.taskId !== undefined, expired());

  const copy = async () => {
    if (!ready() || !preview() || !summary()) return;
    try {
      await native.clipboard.write({ text: summary() });
      toast.show({ text: t("doctorCopied") });
    } catch {
      toast.show({ tone: "error", text: t("webDiagShareFailed") });
    }
  };

  // 只有当前诊断所选任务仍然归属这台主机时才打开建议的入口；不自行恢复/修改下载。
  const selectionRequest = () => {
    const owned = (host.data.daemonField("pendingSelections") ?? []).filter((item) => item.taskId === params.taskId);
    if (owned.length !== 1 || !selections.waiting().some((request) => request.requestId === owned[0]!.requestId)) return undefined;
    const request = owned[0]!;
    return !hasSelectionDeadline(request) || request.deadlineUnixMs > Date.now() ? request : undefined;
  };
  const goGuidance = () => {
    if (!ready() || params.taskId === undefined) return;
    const selected = task();
    if (!selected) return;
    switch (guide().action) {
      case "selection": {
        const request = selectionRequest();
        if (request) selections.resume(request.requestId);
        return;
      }
      case "queue":
        if (selected.queueId) router.push({ name: "queue", queueId: selected.queueId });
        return;
      case "settings":
        router.open({ name: "task", taskId: selected.taskId });
    }
  };
  const actionLabel = () => {
    if (!ready() || task() === undefined) return null;
    switch (guide().action) {
      case "selection": return selectionRequest() ? t("webDiagSelection") : null;
      case "queue": return task()?.queueId ? t("webDiagQueue") : null;
      case "settings": return t("proxySettings");
      default: return null;
    }
  };
  const problem = () => {
    if (host.hostId !== params.hostId) return t("webDiagMissing");
    if (hello() && !supported()) return t("webDiagUnavailable");
    if (host.data.phase() === "syncing") return t("downloadDiag_tasksLoading");
    if (host.data.phase() !== "ready" || !host.data.current?.daemonConnected) return t("downloadDiag_hostOffline");
    if (!matched()) return t("webDiagMissing");
    return null;
  };
  return (
    <Page title={t("webDiagDiagnose")} variant="pushed" tag={<HostTag />}>
      <Section title={t("webDiagHost")} description={t("webDiagDescription")}>
        <Row title={host.name()} description={params.taskId ? taskDisplayName(task() ?? { fileName: "" }, t("webDiagUnnamed")) : t("downloadDiagEnvironment")} />
        <Row title={busy() ? t("doctorRunning") : t("downloadDiagQuick")} icon="activity" accessory="none"
          busy={busy()} readOnly={source() === null || state().phase === "confirming"} onPress={() => void controller.snapshot()} testID="download-diag-quick" />
      </Section>
      <If when={problem()}>{(value) => <Banner tone="warning" title={value()} />}</If>
      <If when={state().notice}>{(notice) => <Banner tone="warning" title={t(notice())} />}</If>
      <If when={visible()}>
        {(report) => <>
          <Section title={diagnosisText(`guideTitle_${guide().guide}`)}>
            <If when={guide().main}>{(main) => <Row title={findingText(main())} />}</If>
            <Row title={t("guideNext")} description={diagnosisText(`guideStep_${guide().guide}`)} />
            <Row title={t("guideVerify")} description={diagnosisText(`guideCheck_${guide().guide}`)} />
            <If when={actionLabel()}>{(label) => <Row title={label()} onPress={goGuidance} readOnly={!ready()} />}</If>
            <If when={guide().limits.length > 0}>
              <Each of={guide().limits}>{(item) => <Row title={translate(`guideLimit_${item().code}`, { value: limitRate(item()) })} />}</Each>
            </If>
            <Each of={guide().alerts}>{(item) => <Row title={findingText(item())} description={item().code === "tlsIgnored" ? undefined : diagnosisText(`guideStep_${findingGuide(item())}`)} />}</Each>
          </Section>
          <If when={!expired()}>
            <Section title={t("guideDetails")}>
              <Each of={report().findings.filter((item) => validFinding(item, params.taskId !== undefined))}>
                {(item) => <Row title={findingText(item())} />}
              </Each>
            </Section>
          </If>
          <Section title={t("downloadDiagDeep")}>
            <If when={report().checks.includes("directory")} else={<Row title={t("webDiagNoChecks")} />}>
              <Row title={t("webDiagDirectory")} description={t("webDiagDirectoryEffect")} icon="folder-open"
                readOnly={!ready()} onPress={() => void controller.plan()} testID="download-diag-plan" />
            </If>
          </Section>
          <Section>
            <Row title={t("webDiagPreview")} readOnly={!ready() || !summary()} onPress={() => preview.set(!preview())} testID="download-diag-preview" />
            <If when={preview()}>
              <Text selectable class="px-4 py-3">{summary()}</Text>
              <Row title={t("webDiagCopy")} icon="copy" readOnly={!ready()} onPress={() => void copy()} testID="download-diag-copy" />
            </If>
          </Section>
        </>}
      </If>
      <If when={state().plan}>
        {(plan) => <Section title={t("webDiagDirectory")} description={t("webDiagDirectoryEffect")}>
          <Row title={host.name()} />
          <Text selectable class="px-4 py-3" testID="download-diag-target">{plan().target}</Text>
          <Row title={t("downloadDiagConfirmDirectory")} tone="primary" readOnly={state().phase !== "confirming" || source() === null}
            onPress={() => void controller.run()} testID="download-diag-confirm" />
          <Row title={t("cancel")} onPress={() => void controller.cancel()} testID="download-diag-cancel" />
        </Section>}
      </If>
    </Page>
  );
}

function diagnosisText(key: string): string {
  const text = translate(key);
  return text === key ? t("downloadDiagUnknown") : text;
}

function findingText(item: DownloadDiagnosticFinding): string {
  const label = translate(`downloadDiag_${item.code}`, item.value === undefined ? undefined : { value: item.value });
  return label.includes("{value}") || label === `downloadDiag_${item.code}` ? t("downloadDiagUnknown") : label;
}
