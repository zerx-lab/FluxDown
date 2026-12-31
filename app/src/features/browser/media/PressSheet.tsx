// 长按网页内容后的菜单：先写清按到的是什么、地址通向哪里，再列动作。
import type { JSX } from "nsh";
import { untracked, View } from "nsh";
import { t } from "../../../i18n";
import type { SheetControl, Sheets } from "../../../shell";
import { Banner, Row, Section, Sheet, Text } from "../../../ui";
import { withoutLogin } from "../address";
import { type PressTarget, pressTargets } from "./press";

export function PressSheet(props: { params: Sheets["pagePress"]; sheet: SheetControl }): JSX.Element {
  // 打开之后网页可能又发现资源、换了标题：菜单保持打开时的样子。
  const targets = untracked(() => pressTargets(props.params.tabId, props.params.press));
  const [first] = targets;
  return (
    <Sheet {...props.sheet} title={first?.title ?? ""} testID="press-sheet">
      <Each of={targets} key={(target) => target.title}>
        {(target, index) => <Target target={target()} titled={index() > 0} onDone={() => props.sheet.onClose()} />}
      </Each>
    </Sheet>
  );
}

function Target(props: { target: PressTarget; titled: boolean; onDone: () => void }): JSX.Element {
  return (
    <>
      <If when={!props.titled && (props.target.text !== null || props.target.url !== null)}>
        <View class="gap-1">
          <If when={props.target.text}>{(text) => <Text lines={2}>{text()}</Text>}</If>
          <If when={props.target.url}>
            {(url) => (
              <Text variant="meta" tone="muted" lines={3} testID="press-address">
                {withoutLogin(url())}
              </Text>
            )}
          </If>
        </View>
      </If>
      <If when={props.target.protected}>
        <Banner tone="info" title={t("appMediaProtected")} />
      </If>
      <Section title={props.titled ? props.target.title : undefined}>
        <Each of={props.target.actions} key={(action) => action.id}>
          {(action) => (
            <Row
              title={action().label}
              icon={action().icon}
              accessory="none"
              onPress={() => {
                props.onDone();
                action().run();
              }}
              testID={`press-${action().id}`}
            />
          )}
        </Each>
      </Section>
    </>
  );
}
