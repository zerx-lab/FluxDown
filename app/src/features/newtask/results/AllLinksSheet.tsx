// 完整的链接清单：只建看得见的行，几千条也能滚动。每条可以改名或移除。
import type { JSX } from "nsh";
import { List, safeArea } from "nsh";
import { fmt, t } from "../../../i18n";
import { Sheet } from "../../../ui";
import type { FormFile, NewTaskForm } from "../form";
import type { FormLink } from "../formLinks";
import { createRenaming, FileRow, LinkRow, type Renaming } from "./LinkRow";

type Entry = { key: string; link: FormLink; file: null } | { key: string; link: null; file: FormFile };

export interface AllLinksSheetProps {
  open: boolean;
  form: NewTaskForm;
  /** 已经在下载列表里的链接。 */
  known: ReadonlyMap<string, string>;
  onClose: () => void;
}

export function AllLinksSheet(props: AllLinksSheetProps): JSX.Element {
  const renaming = createRenaming();
  const close = () => {
    renaming.current.set(null);
    props.onClose();
  };
  const entries = (): Entry[] =>
    props.open
      ? [
          ...props.form.files().map((file) => ({ key: `file:${file.item.key}`, link: null, file })),
          ...props.form.links().map((link) => ({ key: link.url, link, file: null })),
        ]
      : [];
  return (
    <Sheet
      open={props.open}
      onClose={close}
      title={t("appNewLinkCount", { n: props.form.links().length + props.form.files().length })}
      size="full"
      scroll={false}
      padded={false}
      testID="all-links-sheet"
    >
      <List
        class="min-h-0 flex-1"
        each={entries()}
        keyExtractor={(entry) => entry.key}
        estimatedItemSize={64}
        keyboardDismissMode="on-drag"
        keyboardShouldPersistTaps="handled"
        contentStyle={{ paddingBottom: safeArea().bottom + 16 }}
        testID="all-links"
      >
        {(entry, index) => <EntryRow entry={entry()} separator={index() > 0} sheet={props} renaming={renaming} />}
      </List>
    </Sheet>
  );
}

function EntryRow(props: { entry: Entry; separator: boolean; sheet: AllLinksSheetProps; renaming: Renaming }): JSX.Element {
  return (
    <If
      when={props.entry.link}
      else={
        <If when={props.entry.file}>
          {(file) => (
            <FileRow
              form={props.sheet.form}
              file={file()}
              size={file().item.size === null ? "" : fmt.bytes(file().item.size ?? 0)}
              separator={props.separator}
            />
          )}
        </If>
      }
    >
      {(link) => (
        <LinkRow
          form={props.sheet.form}
          link={link()}
          renaming={props.renaming}
          note={props.sheet.known.has(link().url) ? t("appNewInList") : undefined}
          separator={props.separator}
        />
      )}
    </If>
  );
}
