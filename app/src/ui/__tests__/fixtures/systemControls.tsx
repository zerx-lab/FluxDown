// 测试用界面：开关、分段、滑杆、步进与时刻。`host.params.controls` 决定用系统控件还是自绘。
import type { JSX } from "nsh";
import { host, mount, Scroll, signal, View } from "nsh";
import { Slider, Stepper } from "../../adjust";
import { Section } from "../../containers";
import { setSystemControls } from "../../ios/controls";
import { Row } from "../../Row";
import { Segmented } from "../../Segmented";
import { Text } from "../../Text";
import { TimeRow } from "../../TimeRow";
import { Switch } from "../../toggles";

setSystemControls((host.params.controls as string[] | undefined) ?? []);

const log = signal("-");
const locked = signal(false);
const wifi = signal(true);
const saved = signal(false);
const mode = signal("system");
const sort = signal("newest");
const threads = signal(8);
const zoom = signal(1);
const retries = signal(3);
const start = signal<number | null>(23 * 60);
const stop = signal<number | null>(null);

/** 先生效，随后保存失败恢复原值。 */
function saveAndFail(on: boolean): void {
  saved.set(on);
  setTimeout(() => saved.set(!on), 300);
}

function Label(props: { text: string; children: JSX.Element }) {
  return (
    <View class="gap-1">
      <Text variant="meta" tone="muted">
        {props.text}
      </Text>
      {props.children}
    </View>
  );
}

function App() {
  return (
    <Scroll class="flex-1 bg-background" testID="scroll">
      <View class="gap-6 px-4 pb-20 pt-16">
        <Text testID="log">{log()}</Text>
        <Section title="开关" plain>
          <View class="flex-row items-center gap-4">
            <Switch checked={wifi()} onChange={(on) => wifi.set(on)} disabled={locked()} accessibilityLabel="单独的开关" testID="switch" />
            <Switch checked onChange={() => log.set("refused")} accessibilityLabel="不采纳" testID="switch-refused" />
            <Switch checked onChange={() => {}} disabled accessibilityLabel="停用的开关" testID="switch-disabled" />
            <Switch checked={false} onChange={() => {}} disabled accessibilityLabel="停用且关闭" />
          </View>
        </Section>
        <Section title="设置行">
          <Row title="仅 Wi-Fi 下载" toggle={{ checked: wifi(), onChange: (on) => wifi.set(on) }} readOnly={locked()} testID="row" />
          <Row
            title="保存失败会恢复"
            description="先生效，随后写入失败"
            toggle={{ checked: saved(), onChange: saveAndFail }}
            testID="row-failing"
          />
          <Row
            title="先确认再打开"
            toggle={{ checked: false, onChange: () => log.set("asked") }}
            error={log() === "asked" ? "没有确认" : null}
            testID="row-refused"
          />
          <Row title="只读" toggle={{ checked: true, onChange: () => {} }} readOnly />
          <TimeRow title="启动时间" minutes={start()} onChange={(minutes) => start.set(minutes)} readOnly={locked()} testID="start" />
          <TimeRow
            title="停止时间"
            minutes={stop()}
            valueText={stop() === null ? undefined : "次日"}
            onChange={(minutes) => stop.set(minutes)}
            testID="stop"
          />
          <Row
            title="同时下载"
            trailing={
              <Stepper
                value={retries()}
                onChange={(value) => {
                  retries.set(value);
                  log.set(`saved ${value}`);
                }}
                max={5}
                format={(value) => (value === 0 ? "不限" : String(value))}
                accessibilityLabel="同时下载"
                disabled={locked()}
              />
            }
          />
          <Row title="停用" trailing={<Switch checked={locked()} onChange={(on) => locked.set(on)} accessibilityLabel="停用" testID="lock" />} />
        </Section>
        <Label text="分段">
          <Segmented
            accessibilityLabel="外观"
            options={[
              { key: "system", label: "跟随系统" },
              { key: "light", label: "浅色" },
              { key: "dark", label: "深色" },
            ]}
            selected={mode()}
            onSelect={(key) => mode.set(key)}
            disabled={locked()}
          />
        </Label>
        <Label text="分段：不采纳">
          <Segmented
            accessibilityLabel="固定"
            options={[
              { key: "a", label: "保持选中" },
              { key: "b", label: "选不上" },
            ]}
            selected="a"
            onSelect={() => log.set("segment refused")}
          />
        </Label>
        <Label text="分段：文字放不下">
          <Segmented
            accessibilityLabel="排序"
            options={[
              { key: "newest", label: "Neueste Downloads zuerst" },
              { key: "oldest", label: "Älteste Downloads zuerst" },
              { key: "size", label: "Größte Dateien zuerst" },
            ]}
            selected={sort()}
            onSelect={(key) => sort.set(key)}
          />
        </Label>
        <Label text={`滑杆 ${threads()}`}>
          <Slider
            value={threads()}
            onChange={(value) => threads.set(value)}
            onChangeEnd={(value) => log.set(`end ${value}`)}
            min={1}
            max={64}
            disabled={locked()}
            accessibilityLabel="线程数"
            testID="slider"
          />
        </Label>
        <Label text={`对数滑杆 ${zoom()}`}>
          <Slider
            value={zoom()}
            onChange={(value) => zoom.set(value)}
            min={1}
            max={100}
            step={0.5}
            scale="logarithmic"
            accessibilityLabel="缩放"
            testID="slider-log"
          />
        </Label>
      </View>
    </Scroll>
  );
}

mount(App);
