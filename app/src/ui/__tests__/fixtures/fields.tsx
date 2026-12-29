// 测试用界面：数字框（带单位）、文字框、离开才保存的输入框。
import { mount, Scroll, signal, Text } from "nsh";
import { CommitNumber, type CommitNumberRef, CommitText } from "../../CommitField";
import { Field, SearchField, TextArea } from "../../Field";
import { NumberField } from "../../NumberField";
import type { NumberUnit } from "../../units";

const SPEED: readonly NumberUnit[] = [
  { key: "kb", label: "KB/s", factor: 1024 },
  { key: "mb", label: "MB/s", factor: 1024 * 1024 },
];

const speed = signal<number | null>(8 * 1024 * 1024);
const threads = signal<number | null>(8);
const commits = signal<(number | null)[]>([]);
const secret = signal("abc");
const query = signal("ubuntu");
const headers = signal("X-Token: hunter2");
const editing = signal(false);
const inPlace = signal<number | null>(null);
const name = signal("旧名称");
const limit = signal(8);
const port = signal(6800);
let portInput: CommitNumberRef | undefined;
const saves = signal<string[]>([]);
const saved = (what: string) => saves.update((all) => [...all, what]);

function App() {
  return (
    <Scroll class="flex-1">
      <Text>{`限速 ${speed()}`}</Text>
      <Text>{`线程 ${threads()}`}</Text>
      <Text>{`提交 ${JSON.stringify(commits())}`}</Text>
      <Text>{`搜索 [${query()}]`}</Text>
      <Text onPress={() => speed.set(512 * 1024)}>外部改成 512 KB/s</Text>
      <NumberField
        label="限速"
        units={SPEED}
        value={speed()}
        onChange={(value) => speed.set(value)}
        onCommit={(value) => commits.update((all) => [...all, value])}
        testID="speed"
      />
      <NumberField label="线程" min={1} max={64} value={threads()} onChange={(value) => threads.set(value)} testID="threads" />
      <Field label="密钥" secret value={secret()} onChange={(value) => secret.set(value)} error={secret() === "" ? "不能为空" : null} />
      <SearchField placeholder="搜索任务" value={query()} onChange={(value) => query.set(value)} />
      <Text>{`已保存 ${saves().join("|")}`}</Text>
      <Text onPress={() => editing.update((shown) => !shown)}>切换编辑</Text>
      <If when={editing()}>
        <NumberField label="原位修改" autoFocus value={inPlace()} onChange={(value) => inPlace.set(value)} testID="in-place" />
        <TextArea label="请求头" conceal="已隐藏" value={headers()} onChange={(value) => headers.set(value)} testID="headers" />
        <CommitText
          name="name"
          label="名称"
          value={name()}
          onSave={(value) => {
            name.set(value);
            saved(`名称=${value}`);
          }}
          testID="commit-name"
        />
        <CommitNumber
          name="limit"
          label="并发"
          max={64}
          placeholder="不限"
          value={limit()}
          onSave={(value) => {
            limit.set(value);
            saved(`并发=${value}`);
          }}
          testID="commit-limit"
        />
        <CommitNumber
          name="port"
          label="端口"
          min={1}
          max={65535}
          value={port()}
          onSave={(value) => {
            port.set(value);
            saved(`端口=${value}`);
          }}
          ref={(node) => {
            portInput = node;
          }}
          testID="commit-port"
        />
        <Text onPress={() => portInput?.discard()}>用回原来的端口</Text>
        <CommitNumber
          name="floor"
          label="最低速度"
          units={SPEED}
          min={64 * 1024}
          value={512 * 1024}
          onSave={(value) => saved(`最低=${value}`)}
          testID="commit-floor"
        />
      </If>
    </Scroll>
  );
}

mount(App);
