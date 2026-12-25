// 诊断：检查这部手机，并把报告与日志交给用户带去反馈。主机一侧的检查在它自己的页面里。
import type { JSX } from "nsh";
import { computed, signal, untracked } from "nsh";
import { isCancelled, native } from "../../../bridge";
import { t } from "../../../i18n";
import { openOutside, reasonOf, router, settingsPage, toast, usePageState } from "../../../shell";
import { hosts, prefs, session } from "../../../store";
import { Banner, Card, Disclosure, Page, Row, Section, Skeleton, StatusDot } from "../../../ui";
import { reportFailure } from "../../downloads/actions/outcome";
import { onAndroid, openSystemSettings, useDeviceState } from "./device";
import { type DeviceCheck, deviceChecks, deviceFacts, type DeviceFacts, type Fix, isIssue } from "./deviceChecks";
import { SettingItem } from "./focus";
import { LINKS } from "./links";
import { CONTINUE } from "./NotificationsPage";
import { lines } from "./rows";

/** 没有对应偏好的几项。 */
export const EXPORT_LOGS = "export_logs";
export const SHARED_LOGS = "shared_logs";
/** 主机一侧的日志与检查，由主机设置登记。 */
const HOST_PAGE = "maintenance";

export function DiagnosticsPage(): JSX.Element {
  const collected = useDeviceState(() => native.diagnostics.collect());
  const checks = computed(() => {
    const got = collected.value();
    return got === null ? null : deviceChecks(got.device, prefs.get(CONTINUE, true));
  });
  return (
    <Page
      title={t("settingsCatDoctor")}
      variant="pushed"
      actions={[
        { id: "diagnostics-recheck", icon: "refresh-cw", label: t("recheck"), busy: collected.busy(), onPress: () => void collected.reload() },
      ]}
    >
      <If when={collected.failure()}>
        {(message) => <Banner tone="error" title={t("appDiagFailed")} message={message()} />}
      </If>
      <If when={checks()} else={<Waiting shown={collected.failure() === null} />}>
        {(found) => <Checks checks={found()} />}
      </If>
      <Report text={collected.value()?.report ?? null} />
      <If when={onAndroid}>
        <SharedLogs />
      </If>
      <HostChecks />
      <If when={collected.value()}>{(got) => <Facts facts={got().device} />}</If>
    </Page>
  );
}

function Waiting(props: { shown: boolean }): JSX.Element {
  return (
    <If when={props.shown}>
      <Card padding="md">
        <Each of={[160, 224, 192]}>{(width) => <Skeleton width={width()} height={20} />}</Each>
      </Card>
    </If>
  );
}

function Checks(props: { checks: readonly DeviceCheck[] }): JSX.Element {
  const issues = () => props.checks.filter(isIssue);
  const fine = () => props.checks.filter((check) => !isIssue(check));
  return (
    <>
      <If when={issues().length > 0}>
        <Section title={t("appDiagIssues", { n: issues().length })} testID="diagnostics-issues">
          <Each of={issues()} key={(check) => check.id}>
            {(check) => <CheckRow check={check()} />}
          </Each>
        </Section>
      </If>
      <If when={fine().length > 0}>
        <Section title={t(issues().length > 0 ? "doctorLevelOk" : "appDiagAllFine")} testID="diagnostics-fine">
          <Each of={fine()} key={(check) => check.id}>
            {(check) => <CheckRow check={check()} />}
          </Each>
        </Section>
      </If>
    </>
  );
}

function goFix(fix: Fix): void {
  if ("system" in fix) void openSystemSettings(fix.system);
  else router.push({ name: "settings", page: fix.page, focus: fix.focus });
}

function CheckRow(props: { check: DeviceCheck }): JSX.Element {
  const accessory = () => {
    const { fix } = props.check;
    if (fix === undefined) return "none";
    return "system" in fix ? "external" : "chevron";
  };
  const open = () => {
    const { fix } = props.check;
    return fix === undefined ? undefined : () => goFix(fix);
  };
  return (
    <Row
      title={props.check.title}
      leading={<StatusDot status={props.check.tone} />}
      description={lines(props.check.value, props.check.hint)}
      accessory={accessory()}
      onPress={open()}
      testID={`check-${props.check.id}`}
    />
  );
}

type ReportAction = "copy" | "share" | "logs";

function Report(props: { text: string | null }): JSX.Element {
  const busy = signal<ReportAction | null>(null);
  const run = async (kind: ReportAction, call: () => Promise<unknown>) => {
    if (untracked(busy) !== null) return;
    busy.set(kind);
    try {
      await call();
    } catch (error) {
      reportFailure(error);
    } finally {
      busy.set(null);
    }
  };
  const copy = async (text: string) => {
    await native.clipboard.write({ text });
    toast.show({ text: t("appGroupCopied") });
  };
  return (
    <Section title={t("appDiagReport")} description={t("appDiagReportDetail")}>
      <If when={props.text}>
        {(text) => (
          <>
            <Row
              title={t("doctorCopyReport")}
              icon="copy"
              accessory="none"
              onPress={() => void run("copy", () => copy(untracked(text)))}
              testID="report-copy"
            />
            <Row
              title={t("mobileDiagShareReport")}
              icon="share-2"
              accessory="none"
              onPress={() => void run("share", () => native.files.share({ text: untracked(text) }))}
              testID="report-share"
            />
          </>
        )}
      </If>
      <SettingItem id={EXPORT_LOGS}>
        <Row
          title={t("logExport")}
          description={t("logExportDesc")}
          icon="file-text"
          accessory="none"
          busy={busy() === "logs"}
          // null 即这部手机：下载服务打不开时，外壳直接读磁盘上的日志。
          onPress={() => void run("logs", () => native.diagnostics.exportLogs({ sessionId: null }))}
          testID="report-logs"
        />
      </SettingItem>
      <Row
        title={t("feedbackTitle")}
        icon="message-square"
        accessory="external"
        onPress={() => void openOutside(LINKS.issues)}
        testID="report-feedback"
      />
    </Section>
  );
}

/** 应用打不开时，用户也能用文件管理器取到日志。 */
function SharedLogs(): JSX.Element {
  const logs = useDeviceState(() => native.diagnostics.sharedLogs());
  const busy = signal(false);
  const failure = signal<string | null>(null);
  const pick = async () => {
    if (untracked(busy)) return;
    busy.set(true);
    failure.set(null);
    try {
      logs.adopt(await native.diagnostics.pickSharedLogs());
    } catch (error) {
      if (!isCancelled(error)) failure.set(reasonOf(error));
    } finally {
      busy.set(false);
    }
  };
  const problem = () =>
    failure() ??
    logs.failure() ??
    (logs.value()?.state === "unavailable" ? t("appSharedLogsUnavailable") : null);
  return (
    <If when={logs.value()}>
      {(shown) => (
        <SettingItem id={SHARED_LOGS}>
          <Section title={t("appSharedLogs")} description={t("appSharedLogsDetail")}>
            <Row
              title={t("androidSharedLogsAllowStorage")}
              description={
                shown().state === "available"
                  ? shown().folder
                  : t("appSharedLogsHint", { path: shown().folder })
              }
              value={shown().state === "available" ? t("mobileDiagNotifAllowed") : undefined}
              accessory={shown().state === "available" ? "none" : "chevron"}
              busy={busy()}
              error={problem()}
              onPress={shown().state === "available" ? undefined : () => void pick()}
              testID="shared-logs"
            />
          </Section>
        </SettingItem>
      )}
    </If>
  );
}

function HostChecks(): JSX.Element {
  const page = settingsPage(HOST_PAGE);
  return (
    <If when={page}>
      {(entry) => (
        <Section>
          <Row
            title={entry().title()}
            description={t("appDiagHost", { host: hosts.name(session.hostId()) })}
            icon={entry().icon}
            onPress={() => router.push({ name: "settings", page: HOST_PAGE })}
            testID="diagnostics-host"
          />
        </Section>
      )}
    </If>
  );
}

function Facts(props: { facts: DeviceFacts }): JSX.Element {
  const open = usePageState("facts", () => false);
  return (
    <Disclosure title={t("appDiagFacts")} open={open()} onOpenChange={(next) => open.set(next)} testID="diagnostics-facts">
      <Card>
        <Each of={deviceFacts(props.facts)} key={(fact) => fact.key}>
          {(fact) => <Row title={fact().label} description={fact().value} />}
        </Each>
      </Card>
    </Disclosure>
  );
}
