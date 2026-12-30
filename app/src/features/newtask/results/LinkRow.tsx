// 识别出的一条链接：点按就地改名，多条时可以移除。提交期间都不能改。
import type { JSX, Signal } from "nsh";
import { signal, untracked, View } from "nsh";
import { t } from "../../../i18n";
import { recordingFileName } from "../../../shared/links";
import type { LinkProbeResult } from "../../../shared/protocol";
import { animateNextUpdate } from "../../../theme";
import { Button, Field, FileIcon, IconButton, Row } from "../../../ui";
import { joinFileName, type NameParts, splitFileName } from "../../task/names";
import type { FormFile, NewTaskForm } from "../form";
import type { FormLink } from "../formLinks";
import type { Lookup } from "../lookups";
import { hasRequestContext } from "../options/model";
import { detailOf, fileNameOf, isStream, shownName } from "./text";

interface TypedName {
  parts: NameParts;
  /** 动手改之前的扩展名。 */
  extension: string;
  /** 动手改之前的自动名称；那时已经改过名的为 null。 */
  automatic: string | null;
}

/**
 * 正在就地改名的那一条与它打到一半的内容，一份清单一个。按链接记，不记在行里：
 * `List` 会把滚出去的行拿去显示别的链接。
 */
export interface Renaming {
  current: Signal<{ url: string; typed: TypedName | null } | null>;
  start: (url: string) => void;
  /** 只有点出来的那一次自动聚焦：滚回来重建的输入框不抢键盘。 */
  takeFocus: () => boolean;
}

export function createRenaming(): Renaming {
  const current: Renaming["current"] = signal(null);
  let focus = false;
  return {
    current,
    start(url) {
      focus = true;
      current.set({ url, typed: null });
    },
    takeFocus() {
      const taken = focus;
      focus = false;
      return taken;
    },
  };
}

export interface LinkRowProps {
  form: NewTaskForm;
  link: FormLink;
  renaming: Renaming;
  /** 表单里只有这一条时给出：显示大小，尾部是改名而不是移除。 */
  probe?: Lookup<LinkProbeResult>;
  /** 已经在下载列表里等补充说明，接在第二行后面。 */
  note?: string;
  separator?: boolean;
}

export function LinkRow(props: LinkRowProps): JSX.Element {
  const probe = () => props.probe ?? null;
  const name = () => (props.form.recordFlv() ? savedName(props.form, props.link, null) : shownName(props.link, probe()));
  const detail = () => {
    const signedIn = hasRequestContext(props.form.optionsOf(props.link.url));
    return [detailOf(props.link, probe(), signedIn), props.note ?? ""].filter((part) => part !== "").join(" · ");
  };
  const edit = () => props.renaming.start(props.link.url);
  const remove = () => {
    animateNextUpdate();
    props.form.remove([props.link.url]);
  };
  return (
    <If
      when={props.renaming.current()?.url === props.link.url}
      else={
        <Row
          leading={<FileIcon name={name()} kind={isStream(props.link, probe()) ? "video" : undefined} />}
          title={name()}
          titleLines={2}
          description={detail() === "" ? undefined : detail()}
          accessory="none"
          accessibilityHint={t("appNewRenameHint")}
          readOnly={props.form.busy()}
          separator={props.separator}
          onPress={edit}
          control={
            <If
              when={props.probe === undefined}
              else={
                <IconButton
                  icon="pencil"
                  tone="muted"
                  label={t("renameTask")}
                  disabled={props.form.busy()}
                  onPress={edit}
                  testID="new-rename"
                />
              }
            >
              <IconButton
                icon="x"
                tone="muted"
                label={t("appNewRemove", { name: name() })}
                disabled={props.form.busy()}
                onPress={remove}
                testID="new-remove"
              />
            </If>
          }
          testID="new-link"
        />
      }
    >
      <NameEditor form={props.form} link={props.link} renaming={props.renaming} probe={probe()} placeholder={name()} />
    </If>
  );
}

/** 录制不按链接取名：没改名时引擎固定存为 `live.flv`，改了名也必定以 `.flv` 结尾。 */
const savedName = (form: NewTaskForm, link: FormLink, probe: Lookup<LinkProbeResult> | null): string =>
  form.recordFlv() ? recordingFileName(link.fileName || null).output : fileNameOf(link, probe);

interface NameEditorProps {
  form: NewTaskForm;
  link: FormLink;
  renaming: Renaming;
  probe: Lookup<LinkProbeResult> | null;
  /** 没有文件名时，输入框里提示的文字。 */
  placeholder: string;
}

/** 每敲一个字都写进表单：不管接着点开始、稍后还是关掉面板，都不会丢。 */
function NameEditor(props: NameEditorProps): JSX.Element {
  const focus = untracked(() => props.renaming.takeFocus());
  const typed = () => props.renaming.current()?.typed ?? null;
  const done = () => props.renaming.current.set(null);
  // 还没动手时跟着自动名称走，主机可能刚查到更准的。
  const parts = () => typed()?.parts ?? splitFileName(savedName(props.form, props.link, props.probe));
  const type = (change: Partial<NameParts>) => {
    const next = { ...parts(), ...change };
    const before = typed() ?? { extension: parts().extension, automatic: props.link.renamed ? null : savedName(props.form, props.link, props.probe) };
    props.renaming.current.set({ url: props.link.url, typed: { ...before, parts: next } });
    const name = joinFileName(next);
    // 改回原样就不算改过，仍由主机决定。
    props.form.rename(props.link.url, name === before.automatic ? "" : name);
  };
  const restore = () => {
    props.renaming.current.set({ url: props.link.url, typed: null });
    props.form.rename(props.link.url, "");
  };
  const extensionChanged = () => {
    const now = typed();
    return now !== null && now.parts.extension.trim() !== now.extension;
  };
  return (
    <View class="gap-3 px-4 py-3">
      <Field
        label={t("colFileName")}
        value={parts().stem}
        onChange={(stem) => type({ stem })}
        placeholder={props.placeholder}
        clearable
        autoFocus={focus}
        readOnly={props.form.busy()}
        onSubmit={done}
        hint={t("appNewRenameAuto")}
        testID="new-name"
      />
      <Field
        label={t("extensionsLabel")}
        kind="code"
        value={parts().extension}
        onChange={(extension) => type({ extension })}
        placeholder={t("appTaskNoExtension")}
        readOnly={props.form.busy()}
        onSubmit={done}
        hint={extensionChanged() ? t("appTaskExtensionHint") : undefined}
        testID="new-extension"
      />
      <View class="-mx-3 flex-row flex-wrap justify-between">
        <If when={props.link.renamed || typed() !== null} else={<View />}>
          <Button
            variant="ghost"
            size="sm"
            icon="rotate-ccw"
            label={t("appTaskAutoName")}
            disabled={props.form.busy()}
            onPress={restore}
            testID="new-name-restore"
          />
        </If>
        <Button variant="ghost" size="sm" label={t("mobileViewDone")} onPress={done} testID="new-name-done" />
      </View>
    </View>
  );
}

/** 其他来源挑出的一个文件。 */
export function FileRow(props: { form: NewTaskForm; file: FormFile; size: string; separator?: boolean }): JSX.Element {
  const remove = () => {
    animateNextUpdate();
    props.form.removeFiles([props.file.item.key]);
  };
  return (
    <Row
      leading={<FileIcon name={props.file.item.name} />}
      title={props.file.item.name}
      titleLines={2}
      description={props.size === "" ? undefined : props.size}
      separator={props.separator}
      control={
        <IconButton
          icon="x"
          tone="muted"
          label={t("appNewRemove", { name: props.file.item.name })}
          disabled={props.form.busy()}
          onPress={remove}
        />
      }
      testID="new-file"
    />
  );
}
