// 链接输入框：粘贴与清空在框内，其他来源（登记的文件类型）在框下。
import type { InputRef, JSX } from "nsh";
import { View } from "nsh";
import { t } from "../../i18n";
import { type NewTaskSource, newTaskSources, PasteButton } from "../../shell";
import { Button, IconButton, Text, TextArea } from "../../ui";
import type { NewTaskForm } from "./form";

export interface InputSectionProps {
  form: NewTaskForm;
  autoFocus: boolean;
  /** 打开时没有带来内容等原因，写在输入框下面。 */
  hint: string | null;
  /** 恢复了上次的草稿；`trimmed` 表示有内容因为敏感没有存下来。 */
  restored: { trimmed: boolean } | null;
  input: (ref: InputRef) => void;
  /** 用户改了输入框里的文字。 */
  onEdit: () => void;
  onPaste: (text: string) => void;
  onClear: () => void;
  onPick: (source: NewTaskSource) => void;
}

export function InputSection(props: InputSectionProps): JSX.Element {
  return (
    <View class="gap-2">
      <TextArea
        label={t("downloadUrl")}
        hideLabel
        kind="links"
        rows={2}
        maxRows={3}
        value={props.form.text()}
        onChange={(text) => {
          props.onEdit();
          props.form.setText(text);
        }}
        placeholder={t(props.form.recordFlv() ? "downloadUrl" : "appNewInputHint")}
        hint={props.hint ?? undefined}
        autoFocus={props.autoFocus}
        readOnly={props.form.busy()}
        ref={(ref) => props.input(ref)}
        trailing={
          <View class="flex-row">
            <If when={props.form.text() !== "" || props.form.files().length > 0}>
              <IconButton
                icon="x"
                tone="muted"
                label={t("manifestClearSelection")}
                disabled={props.form.busy()}
                onPress={() => props.onClear()}
                testID="new-clear"
              />
            </If>
            <PasteButton onPaste={(text) => props.onPaste(text)} />
          </View>
        }
        testID="new-input"
      />
      <If when={props.restored}>
        {(restored) => (
          <View class="px-1" accessibilityLiveRegion="polite">
            <Text variant="meta" tone="muted" testID="new-restored">
              {restored().trimmed ? `${t("appNewRestored")} ${t("appNewRestoredTrimmed")}` : t("appNewRestored")}
            </Text>
          </View>
        )}
      </If>
      {/* 已经有链接时收起，半屏高度下也能看到「下载到」。 */}
      <If when={!props.form.recordFlv() && newTaskSources().length > 0 && props.form.links().length === 0}>
        <View class="-ml-3 flex-row flex-wrap">
          <Each of={newTaskSources()} key={(source) => source.id}>
            {(source) => (
              <Button
                variant="ghost"
                size="sm"
                icon={source().icon}
                label={source().label()}
                disabled={props.form.busy()}
                onPress={() => props.onPick(source())}
                testID={`new-source-${source().id}`}
              />
            )}
          </Each>
        </View>
      </If>
    </View>
  );
}
