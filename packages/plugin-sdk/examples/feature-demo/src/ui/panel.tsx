// NSH 界面示例：同一份 bundle 在电脑、网页、手机与平板上运行。
// 表单、清单与对话框经 `invoke` 读写 `main.js` 里的数据；颜色与尺寸来自主题，文案跟随界面语言。
// 控件在触屏上自动放大，表格放不下时自动改成卡片，这里只需决定整页的排布。
import { horizontalSizeClass, type JSX, platform, Scroll, signal, Text, View, windowSize } from "nsh";
import { Dialog } from "nsh/base";
import { invoke, locale, mountView, themeTokens, toast } from "fluxdown-plugin-sdk/nsh";
import { Badge, Button, DataTable, Input, Select, Switch, theme } from "fluxdown-plugin-sdk/nsh/ui";

interface Note {
  id: string;
  title: string;
  tag: "work" | "life";
  pinned: boolean;
}

const EN = {
  heading: "Reading list",
  env: (os: string, scheme: string) => `${os} · ${scheme}`,
  light: "light",
  dark: "dark",
  title: "Title",
  titlePlaceholder: "What to read",
  tag: "Tag",
  work: "Work",
  life: "Life",
  pinned: "Pin to top",
  pin: "Pinned",
  add: "Add",
  edit: "Rename",
  remove: "Delete",
  cancel: "Cancel",
  save: "Save",
  empty: "Nothing here yet",
  confirm: (title: string) => `Delete "${title}"?`,
};
const ZH: typeof EN = {
  heading: "阅读清单",
  env: (os, scheme) => `${os} · ${scheme}`,
  light: "浅色",
  dark: "深色",
  title: "标题",
  titlePlaceholder: "想读什么",
  tag: "分类",
  work: "工作",
  life: "生活",
  pinned: "置顶",
  pin: "置顶",
  add: "添加",
  edit: "改名",
  remove: "删除",
  cancel: "取消",
  save: "保存",
  empty: "还没有内容",
  confirm: (title) => `删除「${title}」？`,
};
// 读了 `locale()`，调用它的绑定会跟随界面语言。
const t = () => (locale().startsWith("zh") ? ZH : EN);

function Panel() {
  const notes = signal<Note[]>([]);
  const title = signal("");
  const tag = signal<Note["tag"]>("work");
  const pinned = signal(false);
  const renaming = signal<Note | null>(null);
  const removing = signal<Note | null>(null);

  const request = async (name: string, args?: unknown) => {
    try {
      notes.set(await invoke<Note[]>(name, args));
    } catch (error) {
      toast("error", String(error));
    }
  };
  const add = () => {
    if (!title().trim()) return;
    void request("notesAdd", { title: title().trim(), tag: tag(), pinned: pinned() });
    title.set("");
  };
  void request("notesList");

  // 宽屏并排，手机竖屏上下排。
  const stacked = () => horizontalSizeClass() === "compact";
  const sorted = () => [...notes()].sort((a, b) => Number(b.pinned) - Number(a.pinned));

  return (
    <View style={{ flexGrow: 1, alignSelf: "stretch" }}>
      <Scroll
        style={{ flexGrow: 1, flexShrink: 1, flexBasis: 0, minHeight: 0 }}
        contentStyle={{ padding: theme().space.lg, gap: theme().space.md, paddingBottom: "env(safe-area-inset-bottom, 16px)" }}
        // 键盘弹出时点「添加」直接生效；输入框由系统滚到键盘上方。
        keyboardShouldPersistTaps="handled"
      >
        <View style={{ gap: theme().space.xxs }}>
          <Text style={{ ...theme().text.lg, fontWeight: "600", color: theme().color.foreground }}>{t().heading}</Text>
          <Text style={{ ...theme().text.xs, color: theme().color.mutedForeground }}>
            {t().env(platform.os, themeTokens().dark ? t().dark : t().light)}
          </Text>
        </View>

        <View
          style={{
            flexDirection: stacked() ? "column" : "row",
            alignItems: stacked() ? "stretch" : "center",
            gap: theme().space.sm,
          }}
        >
          <View style={stacked() ? {} : { flexGrow: 1, flexShrink: 1, flexBasis: 0 }}>
            <Input
              value={title()}
              onChange={(value) => title.set(value)}
              onSubmit={add}
              placeholder={t().titlePlaceholder}
              accessibilityLabel={t().title}
              testID="title"
            />
          </View>
          <View style={stacked() ? {} : { width: 140 }}>
            <Select
              value={tag()}
              options={[
                { value: "work", label: t().work },
                { value: "life", label: t().life },
              ]}
              onChange={(value) => tag.set(value as Note["tag"])}
              accessibilityLabel={t().tag}
              testID="tag"
            />
          </View>
          <Switch checked={pinned()} onChange={(value) => pinned.set(value)} label={t().pinned} />
          <Button label={t().add} variant="primary" disabled={!title().trim()} onPress={add} />
        </View>

        <DataTable
          testID="notes"
          accessibilityLabel={t().heading}
          columns={[
            { key: "title", title: t().title },
            { key: "tag", title: t().tag, width: 100 },
            { key: "pinned", title: t().pin, width: 90 },
          ]}
          rows={sorted()}
          rowKey={(note) => note.id}
          empty={t().empty}
          cell={(note, column, card) => (
            <If
              when={column().key === "pinned"}
              else={
                <Text
                  style={{
                    ...theme().text.sm,
                    ...(card ? {} : { numberOfLines: 1 }),
                    color: theme().color.foreground,
                  }}
                >
                  {column().key === "tag" ? t()[note().tag] : note().title}
                </Text>
              }
            >
              <If when={note().pinned} else={<Text style={{ ...theme().text.sm, color: theme().color.mutedForeground }}>—</Text>}>
                <View style={{ alignItems: "flex-start" }}>
                  <Badge text={t().pin} color={theme().color.primary} />
                </View>
              </If>
            </If>
          )}
          actions={{
            width: 180,
            render: (note) => (
              <View style={{ flexDirection: "row", gap: theme().space.xs }}>
                <Button label={t().edit} size="sm" variant="ghost" onPress={() => renaming.set(note())} />
                <Button label={t().remove} size="sm" variant="ghost" color={theme().color.destructive} onPress={() => removing.set(note())} />
              </View>
            ),
          }}
        />
      </Scroll>

      {/* `<If>` 让对话框每次打开都从当前值开始。 */}
      <If when={renaming()}>
        {(note) => (
          <RenameDialog
            title={note().title}
            onClose={() => renaming.set(null)}
            onSave={(next) => void request("notesRename", { id: note().id, title: next })}
          />
        )}
      </If>
      <If when={removing()}>
        {(note) => (
          <PanelDialog label={t().confirm(note().title)} onClose={() => removing.set(null)}>
            <Text style={{ ...theme().text.md, color: theme().color.foreground }}>{t().confirm(note().title)}</Text>
            <DialogActions>
              <Button label={t().cancel} onPress={() => removing.set(null)} />
              <Button
                testID="confirm-remove"
                label={t().remove}
                variant="danger"
                onPress={() => {
                  void request("notesRemove", note().id);
                  removing.set(null);
                }}
              />
            </DialogActions>
          </PanelDialog>
        )}
      </If>
    </View>
  );
}

function RenameDialog(props: { title: string; onClose: () => void; onSave: (title: string) => void }) {
  const draft = signal(props.title);
  const save = () => {
    if (!draft().trim()) return;
    props.onSave(draft().trim());
    props.onClose();
  };
  return (
    <PanelDialog label={t().edit} onClose={props.onClose}>
      <Text style={{ ...theme().text.lg, fontWeight: "600", color: theme().color.foreground }}>{t().edit}</Text>
      <Input value={draft()} onChange={(value) => draft.set(value)} onSubmit={save} accessibilityLabel={t().title} testID="rename" />
      <DialogActions>
        <Button label={t().cancel} onPress={props.onClose} />
        <Button label={t().save} variant="primary" disabled={!draft().trim()} onPress={save} />
      </DialogActions>
    </PanelDialog>
  );
}

function PanelDialog(props: { label: string; onClose: () => void; children: JSX.Element }) {
  return (
    <Dialog
      open
      onOpenChange={({ open }) => {
        if (!open) props.onClose();
      }}
      accessibilityLabel={props.label}
      backdropStyle={{ backgroundColor: "#00000066" }}
      style={{
        margin: "auto",
        // 窄屏两侧各留 16。
        width: Math.min(360, windowSize().width - 32),
        gap: theme().space.md,
        padding: theme().space.lg,
        borderRadius: theme().radius.lg,
        borderWidth: 1,
        borderColor: theme().color.border,
        backgroundColor: theme().color.surface,
      }}
    >
      {props.children}
    </Dialog>
  );
}

function DialogActions(props: { children: JSX.Element }) {
  return (
    <View style={{ flexDirection: "row", flexWrap: "wrap", justifyContent: "flex-end", gap: theme().space.sm }}>
      {props.children}
    </View>
  );
}

mountView(() => <Panel />);
