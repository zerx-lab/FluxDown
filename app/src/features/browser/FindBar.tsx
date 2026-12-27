// 页内查找：占用工具栏的位置，键盘弹出时停在键盘上方。
import type { JSX } from "nsh";
import { untracked, View } from "nsh";
import { t } from "../../i18n";
import { usePageState } from "../../shell";
import { Field, IconButton, Text } from "../../ui";
import type { PageEvents } from "./component";
import { send } from "./tabs";

export interface FindBarProps {
  tabId: string;
  /** 外壳数完之前为 null。 */
  result: PageEvents["findResult"] | null;
  onClose: () => void;
}

export function FindBar(props: FindBarProps): JSX.Element {
  const text = usePageState("find-text", () => "");
  const search = (value: string) => {
    if (value === "") send(props.tabId, "clearFind");
    else send(props.tabId, "find", { text: value });
  };
  const type = (value: string) => {
    text.set(value);
    search(value);
  };
  const step = (forward: boolean) => {
    if (untracked(matches) > 0) send(props.tabId, "findNext", { forward });
  };
  const matches = () => (text() === "" ? 0 : (props.result?.count ?? 0));
  const position = () => (props.result === null ? 0 : props.result.index + 1);
  const summary = () => {
    if (text() === "" || props.result === null) return "";
    return matches() === 0 ? t("appWebFindNone") : `${position()}/${matches()}`;
  };
  const spoken = () => (matches() === 0 ? summary() : t("appWebFindPosition", { index: position(), count: matches() }));

  // 上次查过的词还在，打开就接着找。
  const before = untracked(text);
  if (before !== "") untracked(() => search(before));

  return (
    <View class="flex-1 flex-row items-center pl-2 pr-1 wide:px-3">
      <View class="min-w-0 flex-1">
        <Field
          label={t("appWebFind")}
          hideLabel
          kind="search"
          value={text()}
          onChange={type}
          placeholder={t("appWebFind")}
          autoFocus
          selectOnFocus
          returnKey="search"
          onSubmit={() => step(true)}
          trailing={
            <If when={summary()}>
              <View class="shrink-0 pr-3" accessible accessibilityLiveRegion="polite" accessibilityLabel={spoken()}>
                <Text variant="meta" tone="muted" numeric maxScale={1.3}>
                  {summary()}
                </Text>
              </View>
            </If>
          }
          testID="find-text"
        />
      </View>
      <IconButton icon="chevron-up" label={t("appWebFindPrevious")} disabled={matches() === 0} onPress={() => step(false)} />
      <IconButton icon="chevron-down" label={t("appWebFindNext")} disabled={matches() === 0} onPress={() => step(true)} />
      <IconButton icon="x" label={t("close")} onPress={() => props.onClose()} testID="find-close" />
    </View>
  );
}
