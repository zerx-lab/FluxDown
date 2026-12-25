// 测试用界面：真实的壳层加队列域，根页只有几个入口。
import type { JSX } from "nsh";
import { signal } from "nsh";
import { registerTab, router, registerRoute } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { session } from "../../../../store";
import { Button, Page } from "../../../../ui";
import { register } from "../..";

/** 界面从现在起取过几次整张任务表。 */
const tableReads = signal("");
let reads = 0;
function countTableReads(): void {
  const { data } = session.current();
  const read = data.daemonField.bind(data);
  data.daemonField = (key) => {
    if (key === "tasks") reads += 1;
    return read(key);
  };
}

function Entry(): JSX.Element {
  return (
    <Page title="入口">
      <Button label="打开队列" onPress={() => router.open({ name: "queues" })} />
      <Button label="打开夜间" onPress={() => router.open({ name: "queue", queueId: "q-night" })} />
      <Button label="打开主队列" onPress={() => router.open({ name: "queue", queueId: "main" })} />
      <Button label="移动一个" onPress={() => router.present({ name: "moveToQueue", taskIds: ["t-failed"] })} />
      <Button label="移动多个" onPress={() => router.present({ name: "moveToQueue", taskIds: ["t-failed", "t-photo", "t-paused"] })} />
      <Button label="换主机" onPress={() => void session.switchTo("nas")} />
      <Button label="开始计数" onPress={countTableReads} />
      <Button label={`读表次数${tableReads()}`} onPress={() => tableReads.set(` ${reads}`)} testID="table-reads" />
    </Page>
  );
}

registerTab("downloads", { page: Entry });
registerRoute("task", (props) => <Page title={`任务 ${props.params.taskId}`} variant="pushed" />);
register();
void boot();
