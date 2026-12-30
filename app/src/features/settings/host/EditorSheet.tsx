// 编辑一条规则的面板：写到一半的规则不能生效，所以按「保存」才写入；有改动时关闭先确认。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { confirm, OfflineNotice, reasonOf, type SheetControl, usePageHost, useUnsaved } from "../../../shell";
import { Banner, Button, Sheet } from "../../../ui";
import { useSaver } from "./saver";

export interface EditorSheetProps {
  sheet: SheetControl;
  title: string;
  dirty: boolean;
  /** 返回 true 后关闭；返回 false 表示字段旁已写明原因；返回文字写在面板顶部。 */
  onSave: () => Promise<boolean | string>;
  /** 给出后显示删除按钮；先确认再调用，返回值同 `onSave`。 */
  remove?: { label: string; title: string; message?: string; run: () => Promise<boolean | string> };
  children?: JSX.Element;
}

export function EditorSheet(props: EditorSheetProps): JSX.Element {
  const host = usePageHost();
  const saver = useSaver(() => props.sheet.open);
  const busy = signal<"save" | "remove" | null>(null);
  const failure = signal<string | null>(null);
  const title = () => props.title;
  useUnsaved(() => props.dirty && busy() === null, title);

  const run = async (kind: "save" | "remove", action: () => Promise<boolean | string>) => {
    if (untracked(busy) !== null) return;
    busy.set(kind);
    failure.set(null);
    try {
      const result = await action();
      if (result === true) {
        props.sheet.onClose();
      } else {
        if (result !== false) failure.set(result);
        saver.tellIfGone(untracked(title), result === false ? t("appHostSetRejected") : result);
      }
    } catch (error) {
      failure.set(reasonOf(error, host.name()));
      saver.tellIfGone(untracked(title), reasonOf(error, host.name()));
    } finally {
      busy.set(null);
    }
  };
  const remove = async () => {
    const target = untracked(() => props.remove);
    if (target === undefined) return;
    const choice = await confirm({
      title: target.title,
      message: target.message,
      actions: [{ id: "remove", label: target.label, destructive: true }],
    });
    if (choice === "remove") await run("remove", target.run);
  };

  return (
    <Sheet
      {...props.sheet}
      title={props.title}
      size="full"
      footer={
        <Button
          block
          label={t("proxyRuleSave")}
          busy={busy() === "save"}
          disabled={host.data.readonly() || !props.dirty || busy() === "remove"}
          onPress={() => void run("save", props.onSave)}
          testID="editor-save"
        />
      }
    >
      <OfflineNotice />
      <If when={failure()}>
        {(message) => <Banner tone="error" title={t("appHostSetNotSaved")} message={message()} />}
      </If>
      {props.children}
      <If when={props.remove}>
        {(target) => (
          <Button
            block
            variant="ghost"
            icon="trash-2"
            label={target().label}
            busy={busy() === "remove"}
            disabled={host.data.readonly() || busy() === "save"}
            onPress={() => void remove()}
            testID="editor-remove"
          />
        )}
      </If>
    </Sheet>
  );
}
