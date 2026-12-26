// 逐条发给设备之后要说的话：停在了哪里，哪些没有回音。没有回音的可能已经送到，由用户决定要不要再发。
import type { JSX } from "nsh";
import { t } from "../../../i18n";
import { Banner } from "../../../ui";
import { dismissUncertain, putBack } from "../deliver";
import type { NewTaskForm } from "../form";

export function DeliveryNotes(props: { form: NewTaskForm }): JSX.Element {
  const uncertain = () => [...new Set(props.form.uncertain().map((item) => item.key))];
  return (
    <>
      <If when={props.form.stopped()}>
        <Banner
          tone="info"
          title={t("appNewSendStopped")}
          message={t("appNewSendStoppedHint")}
          onClose={() => props.form.stopped.set(false)}
        />
      </If>
      <If when={uncertain().length > 0}>
        <Banner
          tone="warning"
          title={t("appNewUncertain", { n: uncertain().length })}
          message={t("dispatchDeliveryUncertain")}
          detail={uncertain().join("\n")}
          actions={[{ label: t("appNewPutBack"), onPress: () => putBack(props.form) }]}
          onClose={() => dismissUncertain(props.form)}
        />
      </If>
    </>
  );
}
