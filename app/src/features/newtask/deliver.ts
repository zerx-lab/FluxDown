// 把链接逐条发给设备，并在表单里记住哪台已经发过：重试、关掉面板再回来，都不会在同一台设备上出现两份。
import { batch, untracked } from "nsh";
import { t } from "../../i18n";
import { type BatchItem, type DispatchJob, dispatchToDevices } from "./batch";
import { type DeviceTarget, findMachine } from "./destinations";
import type { DeliveryRecord, NewTaskForm } from "./form";
import { linkText } from "./formLinks";
import type { Outcome, Submission, SubmitHooks } from "./submit";
import { beginSubmit } from "./underway";

const pairKey = ({ target, key }: DeliveryRecord): string => `${target}\n${key}`;
const pairKeys = (pairs: readonly DeliveryRecord[]): Set<string> => new Set(pairs.map(pairKey));

/** `hooks.signal` 中止后不再发送剩下的，没有发出的留在表单。 */
export async function toDevices(
  form: NewTaskForm,
  { links: given, place: { saveDir } }: Submission,
  targets: readonly string[],
  hooks: SubmitHooks,
): Promise<Outcome> {
  const roster = untracked(form.devices);
  const devices = targets.flatMap((value) => findMachine(value, roster) ?? []);
  // 等用户确认期间，设备可能已经从名单里消失。
  if (devices.length < targets.length) {
    form.failure.set(t("appNewDeviceMissing"));
    return { kind: "kept", left: given.map((link) => link.url) };
  }
  const items = given.map((link): BatchItem => {
    const { url, fileName, nameIsHint } = link;
    return {
      key: url,
      link: linkText(link),
      // 目录只属于一台设备；发给几台时各用各的默认目录。
      request: { url, fileName, saveDir: devices.length === 1 ? saveDir : "" },
      ...(nameIsHint ? { nameIsHint: true } : {}),
    };
  });
  const jobs = pendingJobs(form, devices, items);
  const total = jobs.reduce((count, job) => count + job.items.length, 0);
  const sent = total === 0 ? null : await send(form, jobs, total, hooks);
  if (sent === null || sent.failed.length + sent.uncertain.length + sent.unsent.length === 0) {
    return { kind: "done", taskIds: [], notice: null, startAt: 0 };
  }

  const links = new Map(items.map((item) => [item.key, item.link]));
  const again = pairKeys(jobs.flatMap((job) => job.device.aliases.flatMap((target) => job.items.map(({ key }) => ({ target, key })))));
  const uncertain = [
    ...untracked(form.uncertain).filter((item) => !again.has(pairKey(item))),
    ...sent.uncertain.map((item) => ({ ...item, link: links.get(item.key) ?? item.key })),
  ];
  const kept = [...new Set([...sent.failed, ...sent.unsent].map((item) => item.key))];
  const known = new Set([...kept, ...uncertain.map((item) => item.key)]);
  batch(() => {
    // 只记还留在表单里和没有回音的，其余再填一次就是要再发一次。
    form.delivered.update((all) => [...all, ...sent.sent, ...sent.uncertain].filter((item) => known.has(item.key)));
    form.stopped.set(sent.unsent.length > 0);
    form.uncertain.set(uncertain);
    form.keepOnly(kept);
    const reasons = new Set(sent.failed.map((item) => item.reason));
    form.failure.set(reasons.size === 0 ? null : [...reasons].join("\n"));
  });
  return { kind: "kept", left: kept };
}

async function send(form: NewTaskForm, jobs: readonly DispatchJob[], total: number, { signal, onSending, onResult }: SubmitHooks) {
  const releases = jobs.map(({ device, items }) => beginSubmit(device.aliases, items.map((item) => item.key)));
  const onProgress = (done: number) => form.sending.set(total > 1 ? { done, total } : null);
  form.stopped.set(false);
  onProgress(0);
  try {
    const result = await dispatchToDevices(jobs, { signal, onProgress, onSending });
    for (const { device, items } of jobs) {
      const links = new Map(items.map((item) => [item.key, item.link]));
      const mine = <T extends { target: string }>(all: readonly T[]) => all.filter((item) => item.target === device.value);
      onResult({
        targets: device.aliases,
        device: device.value,
        place: device.name,
        added: mine(result.sent).map((item) => item.key),
        missed: mine(result.failed).map(({ key, reason }) => ({ url: key, reason })),
        uncertain: mine(result.uncertain).map(({ key }) => ({ url: key, link: links.get(key) ?? key })),
      });
    }
    return result;
  } finally {
    for (const release of releases) release();
    form.sending.set(null);
  }
}

/** 跳过已经发过的。每台都发过的链接又被提交，是用户要把没有回音的再发一次。 */
function pendingJobs(form: NewTaskForm, devices: readonly DeviceTarget[], items: readonly BatchItem[]): DispatchJob[] {
  const done = pairKeys(untracked(form.delivered));
  const unanswered = pairKeys(untracked(form.uncertain));
  const wanted = new Map(devices.map((device) => [device, [] as BatchItem[]]));
  for (const item of items) {
    // 名册变动后同一台设备的写法可能不同，按全部写法认。
    const among = (pairs: ReadonlySet<string>) =>
      devices.filter(({ aliases }) => aliases.some((target) => pairs.has(pairKey({ target, key: item.key }))));
    const skipped = among(done);
    const next = skipped.length < devices.length ? devices.filter((device) => !skipped.includes(device)) : among(unanswered);
    for (const device of next) wanted.get(device)?.push(item);
  }
  return [...wanted].flatMap(([device, list]) => (list.length === 0 ? [] : [{ device, items: list }]));
}

/** 用户决定把没有回音的再发一次：放回表单，那几台设备重新算作没有送到。 */
export function putBack(form: NewTaskForm): void {
  const again = untracked(form.uncertain);
  const pairs = pairKeys(again);
  batch(() => {
    form.delivered.update((all) => all.filter((item) => !pairs.has(pairKey(item))));
    form.uncertain.set([]);
    form.putBack(again);
  });
}

/** 用户不再管没有回音的。还在表单里的照旧跳过，其余不再记着。 */
export function dismissUncertain(form: NewTaskForm): void {
  const present = new Set(untracked(form.links).map((link) => link.url));
  batch(() => {
    form.delivered.update((all) => all.filter((item) => present.has(item.key)));
    form.uncertain.set([]);
  });
}
