// 插件应用接口的测试界面：每个按钮触发一次接口调用，结果写进 `log`。
import { host, signal, Text } from "nsh";
import { call, close, copy, identity, invoke, locale, mountView, navigate, openUrl, taskId, themeTokens, toast, view } from "../../src/app";
import { Button } from "../../src/ui";

const log = signal("");
const show = (value: unknown) => log.set(JSON.stringify(value));
const attempt = (run: () => unknown) => {
  try {
    show(run() ?? null);
  } catch (error) {
    show(String(error));
  }
};

mountView(() => (
  <>
    <Text testID="who">{`${identity()} ${view()} ${taskId()} ${locale()} ${themeTokens().revision}`}</Text>
    <Text testID="log">{log()}</Text>
    <Button label="invoke" onPress={async () => show(await invoke("sum", { a: 1 }))} />
    <Button label="invoke-failing" onPress={() => invoke("refuse").catch((error: unknown) => show((error as Error).message))} />
    <Button label="call" onPress={async () => show(await call("daemon.task.list"))} />
    <Button label="close" onPress={() => attempt(close)} />
    <Button label="navigate" onPress={() => attempt(() => navigate({ view: "home" }))} />
    <Button label="navigate-unknown" onPress={() => attempt(() => navigate({ view: "nope" }))} />
    <Button
      label="posts"
      onPress={() => {
        toast("success", "ok");
        copy("text");
        openUrl("https://example.com");
      }}
    />
  </>
));
void host;
