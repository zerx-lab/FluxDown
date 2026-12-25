// 测试用界面：真实的壳层，加上本域登记的内容和一个能调用新建来源的页面。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { linkScheme, newTaskSources, registerTab } from "../../../../../shell";
import { boot } from "../../../../../shell/boot";
import { session } from "../../../../../store";
import { Button, Page, Text } from "../../../../../ui";
import { register as registerImport } from "../../../import";
import { register as registerSelection } from "../../../selection";

function Downloads(): JSX.Element {
  const result = signal("");
  const source = () => newTaskSources()[0]!;
  const run = async () => {
    const items = await source().pick();
    const { created, failed } = await source().submit(items, { sessionId: "s1", saveDir: "/d", queueId: "main", startPaused: true });
    result.set(`挑选 ${items.length}，创建 ${created.length}，失败 ${failed.map(({ name, message }) => `${name}=${message}`).join("|")}`);
  };
  return (
    <Page title="下载页">
      <View>
        <Button label="导入种子" onPress={() => void run()} />
        <Text>{`主机 ${session.phase()}`}</Text>
        <Text>{result()}</Text>
        <Text>{["MAGNET:?xt=1", "ed2k://|file|a|1|h|/", "https://a"].map((url) => linkScheme(url)?.label() ?? "无").join("、")}</Text>
      </View>
    </Page>
  );
}

registerTab("downloads", { page: Downloads });
registerSelection();
registerImport();

void boot();
