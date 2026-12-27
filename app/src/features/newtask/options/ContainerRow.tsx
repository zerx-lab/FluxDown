// 视频流的输出格式。它是主机的设置，不是这一个任务的：说明影响谁，选好立即保存。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { type MessageKey, t } from "../../../i18n";
import { MEDIA_OUTPUT_CONTAINERS } from "../../../shared/protocol";
import { reasonOf } from "../../../shell";
import { hosts } from "../../../store";
import { Row, SelectSheet } from "../../../ui";
import type { NewTaskForm } from "../form";
import { lockOptions } from "./model";

const KEY = "media_output_container";

type Container = (typeof MEDIA_OUTPUT_CONTAINERS)[number];

const LABELS: Record<Container, MessageKey> = {
  auto: "mediaOutputContainerAuto",
  mp4: "mediaOutputContainerMp4",
  mkv: "mediaOutputContainerMkv",
  original: "mediaOutputContainerOriginal",
};

export function ContainerRow(props: { form: NewTaskForm }): JSX.Element {
  const choosing = signal(false);
  const target = () => props.form.target.session();
  /** 旧主机没有这个键，不显示假的默认值。 */
  const supported = () => props.form.defaults()?.config[KEY] !== undefined;
  const current = () => MEDIA_OUTPUT_CONTAINERS.find((value) => value === target()?.settings.text(KEY)) ?? "mp4";
  const error = () => {
    const failure = target()?.settings.error(KEY) ?? null;
    return failure === null ? null : reasonOf(failure, hosts.name(target()?.hostId ?? LOCAL_HOST_ID));
  };
  const isPhone = () => target()?.hostId === LOCAL_HOST_ID;
  return (
    <If when={supported()}>
      <Row
        title={t("mediaOutputContainer")}
        value={current() === "original" ? t("appNewContainerOriginal") : current() === "auto" ? t("auto") : current().toUpperCase()}
        description={t("appNewContainerScope", { host: hosts.name(target()?.hostId ?? LOCAL_HOST_ID) })}
        error={error()}
        readOnly={props.form.busy() || target()?.data.readonly() !== false}
        accessory="menu"
        onPress={() => choosing.set(true)}
        testID="new-container"
      />
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("mediaOutputContainer")}
        description={t("appNewContainerScope", { host: hosts.name(target()?.hostId ?? LOCAL_HOST_ID) })}
        options={lockOptions(
          props.form.busy(),
          MEDIA_OUTPUT_CONTAINERS.map((key) => ({
            key,
            label: t(LABELS[key]),
            detail: key === "mkv" && isPhone() ? t("appHostSetMkvLocal") : undefined,
          })),
        )}
        selected={current()}
        onSelect={(value) => void untracked(target)?.settings.set(KEY, value)}
        testID="new-container-sheet"
      />
    </If>
  );
}
