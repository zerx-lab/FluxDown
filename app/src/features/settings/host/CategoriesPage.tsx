// 文件分类：次序即匹配次序。列表里拖动排序，点按编辑匹配规则、图标与目录。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { t } from "../../../i18n";
import { builtinDefaults } from "../../../shared/downloads";
import { randomUuid } from "../../../shared/files";
import { CUSTOM_CATEGORIES_PREF_KEY, type CustomCategoryDto } from "../../../shared/protocol";
import { compileEngineRegex } from "../../../shared/rss";
import { confirm, folderName, FolderRow, type PageHost, reasonOf, router, type SheetControl, usePageHost } from "../../../shell";
import { animateNextUpdate } from "../../../theme/motion";
import { type ActionEntry, Banner, Field, IconButton, ReorderList, Row, Section, Segmented, Text } from "../../../ui";
import { HostSettingsPage } from "../services/rows";
import { saveError } from "../services/text";
import {
  categories,
  CATEGORY_ICON_NAMES,
  PICKABLE_ICONS,
  categoryIcon,
  categoryName,
  editCategories,
  useCategoryEdits,
} from "./categories";
import { EditorSheet } from "./EditorSheet";
import { placed, useEditableList } from "./lists";

const keyOf = (category: CustomCategoryDto): string => category.id;

/** 「全部」不参与匹配，也不能改，不列出。 */
const isAll = (category: CustomCategoryDto): boolean => category.builtinType === "all";

function ruleOf(category: CustomCategoryDto): string {
  if (category.builtinType === "other") return t("appHostSetCategoryRest");
  switch (category.matchMode) {
    case "regex":
      return category.regexPattern;
    case "url":
      return category.urlPattern;
    default:
      return category.extensions.join(", ");
  }
}

export function CategoriesPage(): JSX.Element {
  const host = usePageHost();
  const { settings } = host;
  const { edit, generateDirs } = useCategoryEdits();
  const list = useEditableList(() => t("appHostSetCategories"), () => categories(settings));
  const shown = () => list.items().filter((entry) => !isAll(entry));
  const reorder = (order: readonly CustomCategoryDto[], to: number) => {
    // 「全部」始终排在最前，移到第一位的分类放在它后面。
    const head = untracked(list.items).filter(isAll);
    const full = [...head, ...order];
    void list.apply(full, () => editCategories(host, (latest) => placed(latest, keyOf, full, to + head.length)));
  };
  const reset = async () => {
    const choice = await confirm({
      title: t("appHostSetResetCategoriesTitle", { host: host.name() }),
      message: t("appHostSetResetCategoriesDesc"),
      actions: [{ id: "reset", label: t("resetBuiltinCategories"), destructive: true }],
    });
    if (choice !== "reset") return;
    animateNextUpdate();
    await edit(() => builtinDefaults());
  };
  const menu = (): ActionEntry[] => [
    {
      id: "dirs",
      label: t("autoCategoryDirs"),
      icon: "folder-tree",
      detail: t("appHostSetAutoDirsDesc"),
      disabled: settings.text("default_save_dir") === "",
      onSelect: () => void generateDirs(),
    },
    "divider",
    { id: "reset", label: t("resetBuiltinCategories"), icon: "rotate-ccw", destructive: true, onSelect: () => void reset() },
  ];
  return (
    <HostSettingsPage
      title={t("setSubCategories")}
      actions={[
        { id: "category-add", icon: "plus", label: t("addCategory"), disabled: host.data.readonly(), onPress: () => router.present({ name: "category" }) },
        ...(host.data.readonly() ? [] : [{ id: "category-more", icon: "ellipsis", label: t("moreActions"), menu: menu() } as const]),
      ]}
    >
      <If when={saveError(host, CUSTOM_CATEGORIES_PREF_KEY) ?? list.error()}>
        {(message) => <Banner tone="error" title={t("appHostSetCategoriesFailed")} message={message()} />}
      </If>
      <Section description={t("appHostSetCategoryOrder")}>
        <ReorderList
          items={shown()}
          keyOf={keyOf}
          labelOf={categoryName}
          disabled={host.data.readonly()}
          onReorder={(order, { to }) => reorder(order, to)}
        >
          {(category) => (
            <Row
              title={categoryName(category())}
              icon={categoryIcon(category().icon)}
              description={[ruleOf(category()), folderName(category().saveDir ?? "")].filter(Boolean).join("\n")}
              accessory="none"
              onPress={() => router.present({ name: "category", id: category().id })}
              testID={`category-${category().id}`}
            />
          )}
        </ReorderList>
      </Section>
    </HostSettingsPage>
  );
}

type Mode = "extension" | "regex" | "url";

interface Draft {
  name: string;
  icon: string;
  mode: Mode;
  extensions: string;
  regex: string;
  url: string;
  saveDir: string;
}

const draftOf = (category: CustomCategoryDto | undefined): Draft => ({
  name: category?.name ?? "",
  icon: category?.icon ?? "file",
  mode: category?.matchMode === "regex" || category?.matchMode === "url" ? category.matchMode : "extension",
  extensions: category?.extensions.join(", ") ?? "",
  regex: category?.regexPattern ?? "",
  url: category?.urlPattern ?? "",
  saveDir: category?.saveDir ?? "",
});

/** 逗号或空白分隔，可以带点；统一成小写。 */
const extensionsOf = (text: string): string[] => [
  ...new Set(
    text
      .split(/[,，\s]+/)
      .map((part) => part.replaceAll(".", "").toLowerCase())
      .filter((part) => part !== ""),
  ),
];

export function CategorySheet(props: { params: { id?: string }; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const { settings } = host;
  const id = untracked(() => props.params.id);
  const original = untracked(() => categories(settings)).find((entry) => entry.id === id);
  const initial = draftOf(original);
  const draft = signal(initial);
  const checked = signal(false);
  const builtin = original?.isBuiltin === true;
  const matches = original?.builtinType !== "other";
  const change = (patch: Partial<Draft>) => draft.update((all) => ({ ...all, ...patch }));

  const nameIssue = () => (!builtin && draft().name.trim() === "" ? t("categoryNameRequired") : null);
  const ruleIssue = (): string | null => {
    if (!matches) return null;
    const { mode, extensions, regex, url } = draft();
    if (mode === "extension") return extensionsOf(extensions).length === 0 ? t("extensionsRequired") : null;
    if (mode === "url") return url.trim() === "" ? t("urlPatternRequired") : null;
    if (regex.trim() === "") return t("appHostSetRequired");
    return compileEngineRegex(regex.trim()) === null ? t("regexInvalid") : null;
  };

  const save = async (): Promise<boolean | string> => {
    checked.set(true);
    if (untracked(() => nameIssue() ?? ruleIssue()) !== null) return false;
    const { name, icon, mode, extensions, regex, url, saveDir } = untracked(draft);
    // 只保存选中的那种匹配方式，其余清空，避免留下看不见的旧规则。
    const rule = matches
      ? {
          matchMode: mode,
          extensions: mode === "extension" ? extensionsOf(extensions) : [],
          regexPattern: mode === "regex" ? regex.trim() : "",
          urlPattern: mode === "url" ? url.trim() : "",
        }
      : {};
    const fields = { ...rule, name: name.trim(), icon, saveDir };
    let changed = false;
    if (original === undefined) animateNextUpdate();
    const saved = await editCategories(host, (list) => {
      if (original === undefined) {
        const created: CustomCategoryDto = {
          id: `custom_${randomUuid()}`,
          matchMode: "extension",
          extensions: [],
          regexPattern: "",
          urlPattern: "",
          position: list.length,
          visible: true,
          isBuiltin: false,
          builtinType: null,
          ...fields,
        };
        return [...list, created];
      }
      const current = list.find((entry) => entry.id === original.id);
      changed = current === undefined || JSON.stringify({ ...current, position: 0 }) !== JSON.stringify({ ...original, position: 0 });
      return changed ? null : list.map((entry) => (entry.id === original.id ? { ...entry, ...fields } : entry));
    });
    return result(host, saved, changed);
  };
  const remove = async (): Promise<boolean | string> => {
    animateNextUpdate();
    const saved = await editCategories(host, (list) => list.filter((entry) => entry.id !== id));
    return result(host, saved, false);
  };

  return (
    <EditorSheet
      sheet={props.sheet}
      title={original && builtin ? categoryName(original) : t(original ? "editCategory" : "addCategory")}
      dirty={(Object.keys(initial) as (keyof Draft)[]).some((key) => draft()[key] !== initial[key])}
      onSave={save}
      remove={
        original !== undefined && !builtin
          ? {
              label: t("deleteCategory"),
              title: t("appHostSetDeleteCategoryTitle", { name: original.name }),
              message: t("appHostSetDeleteCategoryDesc"),
              run: remove,
            }
          : undefined
      }
    >
      <If when={!builtin}>
        <Field
          label={t("categoryName")}
          placeholder={t("categoryNameHint")}
          value={draft().name}
          error={checked() ? nameIssue() : null}
          onChange={(name) => change({ name })}
          testID="category-name"
        />
      </If>
      <If when={matches} else={<Text tone="muted">{t("appHostSetCategoryRest")}</Text>}>
        <Segmented
          accessibilityLabel={t("matchMode")}
          options={[
            { key: "extension", label: t("extensionsLabel") },
            { key: "regex", label: t("proxyRuleMatchRegexShort") },
            { key: "url", label: t("appHostSetUrl") },
          ]}
          selected={draft().mode}
          onSelect={(mode: Mode) => {
            checked.set(false);
            change({ mode });
          }}
        />
        <If when={draft().mode === "extension"}>
          <Field
            label={t("extensionsLabel")}
            kind="code"
            hint={t("extensionsHint")}
            value={draft().extensions}
            error={checked() ? ruleIssue() : null}
            onChange={(extensions) => change({ extensions })}
            testID="category-extensions"
          />
        </If>
        <If when={draft().mode === "regex"}>
          <Field
            label={t("regexLabel")}
            kind="code"
            hint={t("regexHint")}
            value={draft().regex}
            error={checked() ? ruleIssue() : null}
            onChange={(regex) => change({ regex })}
            testID="category-regex"
          />
        </If>
        <If when={draft().mode === "url"}>
          <Field
            label={t("urlPatternLabel")}
            kind="url"
            placeholder="https://example.com/*"
            hint={t("appHostSetUrlPatternDesc")}
            value={draft().url}
            error={checked() ? ruleIssue() : null}
            onChange={(url) => change({ url })}
            testID="category-url"
          />
        </If>
      </If>
      <Section>
        <FolderRow
          title={t("saveDir")}
          value={draft().saveDir}
          inherit={t("appHostSetSameAsDefault")}
          onChange={(saveDir) => change({ saveDir })}
          testID="category-dir"
        />
      </Section>
      <Section title={t("categoryIcon")}>
        <View class="grid justify-items-center p-2" style={{ gridTemplateColumns: "repeat(auto-fill, minmax(48px, 1fr))" }}>
          <Each of={PICKABLE_ICONS}>
            {(key) => (
              <IconButton
                icon={categoryIcon(key())}
                label={t(CATEGORY_ICON_NAMES[key()]!)}
                selected={categoryIcon(draft().icon) === categoryIcon(key())}
                onPress={() => change({ icon: key() })}
                testID={`category-icon-${key()}`}
              />
            )}
          </Each>
        </View>
      </Section>
    </EditorSheet>
  );
}

function result(host: PageHost, saved: boolean, changed: boolean): true | string {
  if (saved) return true;
  if (changed) return t("appHostSetRuleChanged");
  const error = untracked(() => host.settings.error(CUSTOM_CATEGORIES_PREF_KEY));
  return error === null ? t("localServiceConflict") : reasonOf(error, host.name());
}
