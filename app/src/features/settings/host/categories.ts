// 分类列表的读取与修改。整份列表存在一个偏好里，所以每次都在最新的列表上改动并立即发出，不写回打开页面时的旧副本。
import { untracked } from "nsh";
import { type MessageKey, t, translate } from "../../../i18n";
import { categoriesFromPreference, categoryLabel } from "../../../shared/downloads";
import { categoryDirUnder } from "../../../shared/files";
import type { CustomCategoryDto, JsonValue } from "../../../shared/protocol";
import { CUSTOM_CATEGORIES_PREF_KEY } from "../../../shared/protocol";
import { confirm, type PageHost, reasonOf, usePageHost } from "../../../shell";
import type { SettingsAccess } from "../../../store";
import type { IconName } from "../../../ui";
import { useSaver } from "./saver";

export const categories = (settings: SettingsAccess): CustomCategoryDto[] =>
  categoriesFromPreference(settings.value(CUSTOM_CATEGORIES_PREF_KEY));

export const categoryName = (category: CustomCategoryDto): string => categoryLabel(translate, category);

/** 改动最新的列表；`mutate` 返回 null 时不写入。返回是否保存成功，原因见 `settings.error`。 */
export async function editCategories(
  { settings }: PageHost,
  mutate: (list: CustomCategoryDto[]) => CustomCategoryDto[] | null,
): Promise<boolean> {
  const next = mutate(untracked(() => categories(settings)));
  if (next === null) return false;
  const saved = settings.set(
    CUSTOM_CATEGORIES_PREF_KEY,
    next.map((entry, position) => ({ ...entry, position })) as unknown as JsonValue,
  );
  await settings.flush();
  return saved;
}

/** 内置分类的目录名固定用英文，各客户端才会落到同一个文件夹。 */
const BUILTIN_DIRS: Readonly<Record<string, string>> = {
  video: "Video",
  audio: "Audio",
  document: "Document",
  image: "Image",
  program: "Programs",
  archive: "Archive",
};

const autoDir = (category: CustomCategoryDto, base: string): string =>
  categoryDirUnder(
    base,
    category.isBuiltin && category.builtinType !== null ? (BUILTIN_DIRS[category.builtinType] ?? "Other") : category.name,
  );

export interface CategoryEdits {
  edit: (mutate: (list: CustomCategoryDto[]) => CustomCategoryDto[] | null) => Promise<boolean>;
  /** 给每个分类设默认目录下的同名文件夹。会覆盖单独设过的目录，先确认。 */
  generateDirs: () => Promise<void>;
}

/** 页面里直接改动分类列表；离开后才知道没有保存成功时用提示条说明。 */
export function useCategoryEdits(): CategoryEdits {
  const host = usePageHost();
  const saver = useSaver();
  const edit: CategoryEdits["edit"] = async (mutate) => {
    const saved = await editCategories(host, mutate);
    if (!saved) {
      const error = untracked(() => host.settings.error(CUSTOM_CATEGORIES_PREF_KEY));
      saver.tellIfGone(t("appHostSetCategories"), error === null ? t("localServiceConflict") : reasonOf(error, host.name()));
    }
    return saved;
  };
  return {
    edit,
    generateDirs: async () => {
      const base = untracked(() => host.settings.text("default_save_dir"));
      const targets = untracked(() => categories(host.settings)).filter((entry) => entry.builtinType !== "all");
      const [first] = targets;
      if (base.trim() === "" || first === undefined) return;
      const choice = await confirm({
        title: t("appHostSetAutoDirsTitle", { host: host.name() }),
        message: t("autoCategoryDirsConfirm", { example: autoDir(first, base) }),
        actions: [{ id: "apply", label: t("appHostSetAutoDirs") }],
      });
      if (choice !== "apply") return;
      await edit((list) => list.map((entry) => (entry.builtinType === "all" ? entry : { ...entry, saveDir: autoDir(entry, base) })));
    },
  };
}

/** 协议里存的图标名 -> 图标库的名称；不认识的显示为文件。 */
export const CATEGORY_ICONS: Readonly<Record<string, IconName>> = {
  folders: "folders",
  film: "film",
  music: "music",
  fileText: "file-text",
  image: "image",
  archive: "archive",
  file: "file",
  code: "code",
  database: "database",
  gamepad: "gamepad-2",
  globe: "globe",
  bookmark: "bookmark",
  box: "box",
  cpu: "cpu",
  disc: "disc",
  font: "type",
  hardDrive: "hard-drive",
  library: "library",
  package2: "package-2",
  pen: "pen",
  printer: "printer",
  smartphone: "smartphone",
  subtitles: "captions",
  type: "type",
  zap: "zap",
};

export const categoryIcon = (icon: string): IconName => CATEGORY_ICONS[icon] ?? "file";

/** 供选择的图标名：画出来相同的只留第一个。 */
export const PICKABLE_ICONS: readonly string[] = Object.keys(CATEGORY_ICONS).filter(
  (key, index, keys) => keys.findIndex((other) => CATEGORY_ICONS[other] === CATEGORY_ICONS[key]) === index,
);

/** 图标选择器里读屏念的名称。 */
export const CATEGORY_ICON_NAMES: Readonly<Record<string, MessageKey>> = {
  folders: "appCategoryIconFolders",
  film: "appCategoryIconFilm",
  music: "appCategoryIconMusic",
  fileText: "appCategoryIconFileText",
  image: "appCategoryIconImage",
  archive: "appCategoryIconArchive",
  file: "appCategoryIconFile",
  code: "appCategoryIconCode",
  database: "appCategoryIconDatabase",
  gamepad: "appCategoryIconGamepad",
  globe: "appCategoryIconGlobe",
  bookmark: "appCategoryIconBookmark",
  box: "appCategoryIconBox",
  cpu: "appCategoryIconCpu",
  disc: "appCategoryIconDisc",
  font: "appCategoryIconFont",
  hardDrive: "appCategoryIconHardDrive",
  library: "appCategoryIconLibrary",
  package2: "appCategoryIconPackage",
  pen: "appCategoryIconPen",
  printer: "appCategoryIconPrinter",
  smartphone: "appCategoryIconSmartphone",
  subtitles: "appCategoryIconSubtitles",
  type: "appCategoryIconType",
  zap: "appCategoryIconZap",
};
