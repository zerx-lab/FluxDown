// 按扩展名选设备：别的应用交来的下载，命中规则的发到指定设备。取第一条命中的规则。
import type { JSX } from "nsh";
import { computed, signal, untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { t } from "../../../i18n";
import { buildRemoteTargets, resolveTargetValue } from "../../../shared/links";
import {
  CAPTURE_DEVICE_RULES_PREF,
  editCaptureDeviceRules,
  normalizeRuleExtensions,
  parseCaptureDeviceRules,
} from "../../../shared/settings";
import { type PageHost, router, type SheetControl, type Sheets, usePageHost } from "../../../shell";
import { settings as current } from "../../../store";
import { EmptyState, Field, Row, Section } from "../../../ui";
import { EditorSheet } from "../host/EditorSheet";
import { HostSettingsPage } from "../services/rows";
import { saveError } from "../services/text";
import { lines, OptionList, Problem, useSyncNote } from "./rows";

declare module "../../../shell/routes" {
  interface Sheets {
    /** 编辑一条按扩展名选设备的规则；没有 `index` 时新建。 */
    captureRule: { index?: number };
  }
}

/** 偏好里的一行：原文与位置用来写回，只改这一行。 */
interface Rule {
  index: number;
  line: string;
  /** 逗号分隔的小写扩展名。 */
  extension: string;
  target: string;
}

const storedRules = ({ settings }: PageHost): Rule[] =>
  parseCaptureDeviceRules(settings.value(CAPTURE_DEVICE_RULES_PREF));

/** 能选的设备；离线的也能选，命中时由外壳判断能不能送达。 */
const targetsOf = ({ data }: PageHost) =>
  buildRemoteTargets(
    data.agentField("cloudDevices") ?? [],
    data.agentField("linkedDevices") ?? [],
    { cloud: false, local: false },
    false,
  );

/** `zip,exe` 写成 `zip, exe`。 */
const extensionsText = (rule: Rule): string => rule.extension.split(",").join(", ");

/** 「保存位置」页入口右侧的当前值。 */
export const deviceRulesValue = (): string => {
  const count = parseCaptureDeviceRules(current.value(CAPTURE_DEVICE_RULES_PREF)).length;
  return count === 0 ? t("setValueUnset") : t("setValueRules", { n: count });
};

export function DeviceRulesPage(): JSX.Element {
  const host = usePageHost();
  const synced = useSyncNote(CAPTURE_DEVICE_RULES_PREF);
  const rules = computed(() => storedRules(host));
  const targets = computed(() => targetsOf(host));
  const none = () => targets().length === 0;
  const add = () => router.present({ name: "captureRule" });
  const note = () => lines(t("appCaptureRulesDetail"), synced());
  return (
    <HostSettingsPage
      title={t("setSubDeviceRules")}
      actions={
        none()
          ? []
          : [{ id: "capture-rule-add", icon: "plus", label: t("captureDeviceRuleAdd"), disabled: host.data.readonly(), onPress: add }]
      }
    >
      <If
        when={none() || rules().length > 0}
        else={
          <EmptyState
            icon="monitor-smartphone"
            title={t("appCaptureRulesEmpty")}
            message={note()}
            actions={[{ label: t("captureDeviceRuleAdd"), disabled: host.data.readonly(), onPress: add }]}
          />
        }
      >
        <Section description={note()}>
          <Each of={rules()} key={(rule) => `${rule.index} ${rule.line}`}>
            {(rule) => (
              <RuleRow
                rule={rule()}
                device={resolveTargetValue(rule().target, targets())?.name}
                readOnly={host.data.readonly()}
              />
            )}
          </Each>
          <If when={none()}>
            <NoDevices />
          </If>
        </Section>
      </If>
    </HostSettingsPage>
  );
}

/** 能选的是当前主机认识的设备：连着别的主机时，配对这部手机不会让它多出一台。 */
const noDevicesHint = (host: PageHost): string =>
  host.hostId === LOCAL_HOST_ID
    ? t("captureDeviceRuleNoDevices")
    : t("appCaptureRulesPairThere", { host: host.name() });

function NoDevices(): JSX.Element {
  const host = usePageHost();
  if (host.hostId !== LOCAL_HOST_ID) {
    return <Row title={t("appCaptureRulesNoDevices")} description={noDevicesHint(host)} />;
  }
  return (
    <Row
      title={t("appCaptureRulesPair")}
      description={noDevicesHint(host)}
      onPress={() => router.present({ name: "pairing" })}
      testID="capture-rule-pair"
    />
  );
}

/** `device` 是规则指向的设备；已经不在时没有。 */
function RuleRow(props: { rule: Rule; device: string | undefined; readOnly: boolean }): JSX.Element {
  return (
    <Row
      title={extensionsText(props.rule)}
      value={props.device}
      error={props.device === undefined ? t("appCaptureRuleGone") : null}
      onPress={() => router.present({ name: "captureRule", index: props.rule.index })}
      readOnly={props.readOnly}
      testID={`capture-rule-${props.rule.index}`}
    />
  );
}

/** 只改打开时的那一行；它在别处变了就不写。`line` 为 null 时删除。 */
async function writeRule(host: PageHost, original: Rule | null, line: string | null): Promise<boolean | string> {
  const { settings } = host;
  const next = editCaptureDeviceRules(untracked(() => settings.value(CAPTURE_DEVICE_RULES_PREF)), original, line);
  if (next === null) return t("localServiceConflict");
  if (await settings.set(CAPTURE_DEVICE_RULES_PREF, next)) return true;
  return untracked(() => saveError(host, CAPTURE_DEVICE_RULES_PREF)) ?? t("appSaveFailed");
}

/** 随主机走的面板：规则写回打开时的那台主机。 */
export function CaptureRuleSheet(props: { params: Sheets["captureRule"]; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const targets = computed(() => targetsOf(host));
  const original = untracked(() => storedRules(host).find(({ index }) => index === props.params.index) ?? null);
  const initialTarget = original === null ? null : (resolveTargetValue(original.target, untracked(targets))?.value ?? null);
  const extension = signal(original === null ? "" : extensionsText(original));
  const target = signal<string | null>(initialTarget);
  const extensionError = signal<string | null>(null);
  const targetError = signal<string | null>(null);

  /** 前面的规则先命中，重复的扩展名永远轮不到。 */
  const takenBy = (extensions: string): string | undefined => {
    const others = untracked(() => storedRules(host)).filter(({ index }) => index !== original?.index);
    const taken = new Set(others.flatMap((rule) => rule.extension.split(",")));
    return extensions.split(",").find((each) => taken.has(each));
  };
  const save = async (): Promise<boolean | string> => {
    const extensions = normalizeRuleExtensions(untracked(extension));
    const chosen = untracked(target);
    const taken = extensions === null ? undefined : takenBy(extensions);
    if (extensions === null) extensionError.set(t("captureDeviceRuleExtensionInvalid"));
    else if (taken !== undefined) extensionError.set(t("appCaptureRuleTaken", { extension: taken }));
    if (chosen === null) targetError.set(t("appCaptureRulePick"));
    if (extensions === null || taken !== undefined || chosen === null) return false;
    return writeRule(host, original, `${extensions}=${chosen}`);
  };

  return (
    <EditorSheet
      sheet={props.sheet}
      title={t(original === null ? "captureDeviceRuleAdd" : "captureDeviceRuleEdit")}
      dirty={extension() !== (original === null ? "" : extensionsText(original)) || target() !== initialTarget}
      onSave={save}
      remove={
        original === null
          ? undefined
          : {
              label: t("appHostSetRuleRemove"),
              title: t("appCaptureRuleDeleteTitle", { extensions: extensionsText(original) }),
              run: () => writeRule(host, original, null),
            }
      }
    >
      <Field
        label={t("captureDeviceRuleExtension")}
        kind="code"
        value={extension()}
        onChange={(value) => {
          extension.set(value);
          extensionError.set(null);
        }}
        placeholder="zip, apk"
        error={extensionError()}
        autoFocus={original === null}
        testID="capture-rule-extension"
      />
      <OptionList
        title={t("captureDeviceRuleTarget")}
        description={targets().length === 0 ? noDevicesHint(host) : undefined}
        options={targets().map(({ value, name }) => ({ id: value, label: name }))}
        selected={target() ?? ""}
        onSelect={(value) => {
          target.set(value);
          targetError.set(null);
        }}
        footer={t("appCaptureRulesPrivate")}
        testID="capture-rule-target"
      />
      <Problem text={targetError()} />
    </EditorSheet>
  );
}
