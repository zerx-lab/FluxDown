// 测试用界面：内容里与浮动操作区里的按钮。
import type { JSX } from "nsh";
import { mount, Scroll, signal, View } from "nsh";
import { Button, FloatingActions } from "../../Button";
import { slot } from "../../slot";
import { Text } from "../../Text";

const log = signal("-");
const locked = signal(false);
const COLORS = ["#2563EB", "#15803D", "#B45309", "#C8322B", "#7C3AED", "#F5F6F8", "#0B0D11"];

/** 与页面、面板一样：操作区的内容由外面给，`slot` 在容器里面建。 */
function Actions(props: { children: JSX.Element }) {
  const content = slot(() => props.children);
  return (
    <View class="absolute bottom-0 left-0 right-0 gap-3 px-5 pb-10 pt-3" testID="floating">
      {content.view()}
    </View>
  );
}

function App() {
  return (
    <View class="flex-1 bg-background">
      <Scroll class="flex-1" testID="scroll">
        <View class="gap-3 px-4 pb-80 pt-20">
          <Text testID="log">{log()}</Text>
          <Button label="实底主按钮" icon="download" onPress={() => log.set("solid")} testID="solid" />
          <Button variant="secondary" label="实底次按钮" />
          <Button variant="destructive" label="实底危险按钮" />
          <Button variant="ghost" size="sm" label="文字按钮" />
          <Each of={COLORS}>{(color) => <View class="h-24 rounded-container" style={{ backgroundColor: color() }} />}</Each>
        </View>
      </Scroll>
      <FloatingActions.Provider value={true}>
        <Actions>
          <View class="flex-row gap-3">
            <View class="flex-1">
              <Button block label="开始下载" icon="download" disabled={locked()} onPress={() => log.set("glass")} testID="glass-primary" />
            </View>
            <Button variant="secondary" label="稍后" disabled={locked()} onPress={() => log.set("later")} testID="glass-secondary" />
          </View>
          <View class="flex-row gap-3">
            <Button variant="destructive" label="删除" testID="glass-destructive" />
            <Button label="正在保存" busy testID="glass-busy" />
            <Button variant="ghost" label="跳过" testID="glass-ghost" />
          </View>
          <Button variant="secondary" label="停用" onPress={() => locked.update((on) => !on)} testID="toggle-lock" />
        </Actions>
      </FloatingActions.Provider>
    </View>
  );
}

mount(App);
