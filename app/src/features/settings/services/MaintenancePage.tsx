// 主机维护：日志与诊断。协议没有重启主机的方法，所以这里不提供。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { LOCAL_HOST_ID, native } from "../../../bridge";
import { isCancelled } from "../../../bridge/error";
import { fmt, t } from "../../../i18n";
import type { DiagnosticCheckDto, DiagnosticRepairParams } from "../../../shared/protocol";
import { reasonOf, router, toast, usePageHost, usePageState } from "../../../shell";
import { hosts, session } from "../../../store";
import { Banner, Button, Row, Section, StatusDot } from "../../../ui";
import { byteUnit } from "../../../shared/files";
import { checkHint, checkTitle, type Diagnosis, isIssue, LEVEL_TONES, repairFailure, repairOf, reportText, visibleChecks } from "./diagnosis";
import { ChoiceSetting, HostSettingsPage, NumberSetting } from "./rows";

export function MaintenancePage(): JSX.Element {
  return (
    <HostSettingsPage title={t("appMaintenanceTitle")}>
      <DownloadDiagnosisLink />
      <LogSection />
      <DiagnosisSection />
    </HostSettingsPage>
  );
}

function DownloadDiagnosisLink(): JSX.Element {
  const host = usePageHost();
  return (
    <Section>
      <Row title={t("webDiagDiagnose")} description={t("webDiagDescription")} icon="activity"
        onPress={() => router.push({ name: "downloadDiagnostics", hostId: host.hostId })} testID="maintenance-download-diagnostics" />
    </Section>
  );
}

const LEVELS = () => [
  { key: "auto", label: t("diagnosticsLogLevelAuto") },
  { key: "debug", label: t("diagnosticsLogLevelDebug") },
  { key: "info", label: t("diagnosticsLogLevelInfo") },
  { key: "warn", label: t("diagnosticsLogLevelWarn") },
  { key: "error", label: t("diagnosticsLogLevelError") },
];

function LogSection(): JSX.Element {
  const host = usePageHost();
  const busy = signal(false);
  const failure = signal<string | null>(null);
  const isLocal = host.hostId === LOCAL_HOST_ID;
  // 远端日志经 HTTP 下载，要用访问密钥；配对添加的主机没有密钥。
  const paired = () => hosts.get(host.hostId)?.linkFingerprint != null;
  const run = async () => {
    busy.set(true);
    failure.set(null);
    try {
      await native.diagnostics.exportLogs({ sessionId: isLocal ? null : untracked(() => session.sessionId()) });
    } catch (error) {
      if (isCancelled(error)) return;
      failure.set(reasonOf(error, host.name()));
      Haptics.notification("error");
    } finally {
      busy.set(false);
    }
  };
  return (
    <Section title={t("mobileLogsTitle")}>
      <Row
        title={t("logExport")}
        description={paired() ? t("appLogExportPaired") : t("appLogExportHint", { host: host.name() })}
        icon="share-2"
        accessory="none"
        busy={busy()}
        error={failure()}
        readOnly={paired() || (host.data.readonly() && !isLocal)}
        onPress={() => void run()}
        testID="maintenance-export"
      />
      <ChoiceSetting name="diagnostics.log_level" title={t("setDiagnosticsLogLevel")} description={t("setDiagnosticsLogLevelDesc")} options={LEVELS()} />
      <NumberSetting name="log_max_size_mb" title={t("setLogMaxSize")} description={t("setLogMaxSizeDesc")} units={[{ key: "mb", label: byteUnit(2), factor: 1 }]} />
    </Section>
  );
}

function DiagnosisSection(): JSX.Element {
  const host = usePageHost();
  const result = usePageState<Diagnosis | null>("diagnosis", () => null);
  const running = signal(false);
  const repairing = signal<string | null>(null);
  const failure = signal<string | null>(null);
  const repairError = signal<{ key: string; text: string } | null>(null);
  const checks = () => {
    const value = result();
    return value === null ? [] : visibleChecks(value.report);
  };
  const keyOf = (check: DiagnosticCheckDto) => `${check.id}|${check.target}`;

  const run = async () => {
    if (untracked(running)) return;
    running.set(true);
    failure.set(null);
    const { agent, daemon } = host.rpc;
    try {
      const [report, service] = await Promise.all([agent.diagnostics.run(), daemon.diagnostics.describe().catch(() => null)]);
      result.set({ report, service });
    } catch (error) {
      failure.set(reasonOf(error, host.name()));
      Haptics.notification("error");
    } finally {
      running.set(false);
    }
  };
  const repair = async (key: string, params: DiagnosticRepairParams) => {
    repairing.set(key);
    repairError.set(null);
    try {
      await host.rpc.agent.diagnostics.repair(params);
      await run();
      Haptics.notification("success");
    } catch (error) {
      repairError.set({ key, text: repairFailure(error, host.name()) });
      Haptics.notification("error");
    } finally {
      repairing.set(null);
    }
  };
  const copy = async () => {
    const value = untracked(result);
    if (value === null) return;
    await native.clipboard.write({ text: reportText(host.name(), value) });
    toast.show({ text: t("doctorCopied") });
  };
  const summary = () => {
    const value = result();
    if (value === null) return t("mobileDiagHostNotRun");
    const issues = checks().filter(isIssue).length;
    const time = t("doctorLastRun", { time: fmt.relative(Math.floor(value.report.generatedAtUnixMs / 1000)) });
    return `${issues === 0 ? t("doctorAllHealthy") : t("doctorIssuesFound", { n: issues })} · ${time}`;
  };

  return (
    <>
      <If when={failure()}>{(text) => <Banner tone="error" title={t("appDiagnosisFailed")} message={text()} />}</If>
      <Section
        title={t("settingsCatDoctor")}
        action={
          <If when={result() !== null}>
            <Button variant="ghost" size="sm" icon="copy" label={t("doctorCopyReport")} onPress={() => void copy()} testID="maintenance-copy" />
          </If>
        }
      >
        <Row
          title={running() ? t("doctorRunning") : t("doctorRun")}
          description={summary()}
          icon="activity"
          accessory="none"
          busy={running()}
          readOnly={host.data.readonly()}
          onPress={() => void run()}
          testID="maintenance-run"
        />
        <Each of={checks()} key={keyOf}>
          {(check) => (
            <Row
              title={checkTitle(check())}
              description={[check().target, check().detail, checkHint(check())].filter((line) => line !== "").join("\n")}
              leading={<StatusDot status={LEVEL_TONES[check().level]} />}
              error={repairError()?.key === keyOf(check()) ? repairError()?.text : null}
              trailing={
                <If when={repairOf(check())}>
                  {(fix) => (
                    <Button
                      variant="secondary"
                      size="sm"
                      label={fix().label}
                      busy={repairing() === keyOf(check())}
                      disabled={host.data.readonly() || running() || repairing() !== null}
                      onPress={() => void repair(untracked(() => keyOf(check())), untracked(fix).params)}
                      testID={`maintenance-repair:${check().id}`}
                    />
                  )}
                </If>
              }
              testID={`maintenance-check:${check().id}`}
            />
          )}
        </Each>
      </Section>
      <If when={result()}>
        {(value) => (
          <Section title={t("doctorEnvTitle")}>
            <Row title={t("appMaintenanceVersion")} value={value().report.appVersion} />
            <Row title={t("appMaintenancePlatform")} value={value().report.platform} />
            <Row title={t("doctorCheckDataDir")} description={value().report.agentDataDir} />
            <If when={value().service}>
              {(service) => (
                <>
                  <Row title={t("doctorCheckLogDir")} description={service().logDir} />
                  <Row title={t("appMaintenanceData")} description={t("appMaintenanceCounts", { tasks: service().tasks, queues: service().queues, groups: service().groups })} />
                </>
              )}
            </If>
          </Section>
        )}
      </If>
    </>
  );
}
