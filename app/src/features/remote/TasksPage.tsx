// 一台设备上的全部远程任务。
import type { JSX } from "nsh";
import { List } from "nsh";
import { t } from "../../i18n";
import type { RemoteTaskDto } from "../../shared/protocol";
import { activeComputed, type Routes, usePageActive } from "../../shell";
import { EmptyState, Page, usePageScroll } from "../../ui";
import { type Phone, usePhone } from "../devices/phone";
import { type Device, findDevice, tasksOf } from "./device";
import { TaskRow } from "./TaskRow";

const NONE: readonly RemoteTaskDto[] = [];

export function TasksPage(props: { params: Routes["remoteTasks"] }): JSX.Element {
  const phone = usePhone(usePageActive());
  // 会话关掉又打开时留着上一份，列表不闪。
  let last: Device | null | undefined;
  const device = activeComputed(() => (last = findDevice(phone.data(), props.params.target) ?? last));
  return (
    <Page variant="pushed" title={device()?.name ?? t("remoteTasksGroup")} scroll={false}>
      <Tasks phone={phone} device={device()} target={props.params.target} />
    </Page>
  );
}

function Tasks(props: { phone: Phone; device: Device | null | undefined; target: string }): JSX.Element {
  let last = NONE;
  const tasks = activeComputed(() => (props.phone.data() === null ? last : (last = tasksOf(props.phone.data(), props.device))));
  const page = usePageScroll(tasks, (task) => task.id);
  return (
    <List
      {...page.list}
      class="flex-1"
      estimatedItemSize={76}
      header={page.header()}
      empty={props.device === undefined ? null : <EmptyState icon="send" title={t("mobileRemoteTasksDeviceEmpty")} />}
      testID="remote-tasks"
    >
      {(task, index) => (
        <If when={props.device}>
          {(device) => <TaskRow phone={props.phone} device={device()} target={props.target} task={task()} first={index() === 0} margin="page" />}
        </If>
      )}
    </List>
  );
}
