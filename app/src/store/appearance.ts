// 外观：明暗、强调色、文件图标包。本机存一份，与当前主机的 `appearance.*` 偏好双向同步，规则见 `SyncedValue`。
import type { PrefValue } from "../bridge";
import { isPackRef } from "../shared/files";
import type { Accent } from "../theme";
import {
  ACCENT_CUSTOM_KEY,
  ACCENT_PRESETS,
  ACCENT_SCHEME_KEY,
  customAccent,
  decodeAccent,
  encodeAccent,
  parseHex,
  presetAccent,
} from "../theme";
import type { DevicePrefs } from "./devicePrefs";
import type { Sessions } from "./session";
import { SyncedValue } from "./syncedValue";

const MODE_KEY = "appearance.theme_mode";
const PACK_KEY = "appearance.file_icon_pack";
/** 只存本机：每台设备的壁纸不同，不推给主机。 */
const WALLPAPER_KEY = "appearance.dynamic_color";
const DEFAULT_PACK = "builtin:zerx-color";

export const COLOR_SCHEMES = ["system", "light", "dark"] as const;
export type ColorScheme = (typeof COLOR_SCHEMES)[number];

/** 本机把颜色存成 32 位有符号整数，与旧应用一致。换回预设时保留用户调过的自定义色。 */
const storedAccent = (accent: Accent): Record<string, PrefValue> =>
  accent.scheme === "custom"
    ? { [ACCENT_SCHEME_KEY]: "custom", [ACCENT_CUSTOM_KEY]: 0xff000000 | accent.rgb }
    : { [ACCENT_SCHEME_KEY]: accent.scheme };

export class Appearance {
  private readonly prefs: DevicePrefs;
  private readonly wallpaperColor: () => string | null;
  private readonly synced: { mode: SyncedValue<ColorScheme>; accent: SyncedValue<Accent>; pack: SyncedValue<string> };

  /** `wallpaperColor`：系统从壁纸取的 `#RRGGBB`，随明暗变化；系统不支持时为 `null`。 */
  constructor(sessions: Sessions, prefs: DevicePrefs, wallpaperColor: () => string | null) {
    this.prefs = prefs;
    this.wallpaperColor = wallpaperColor;
    this.synced = {
      mode: new SyncedValue(sessions, {
        initial: "system",
        local: () => this.colorScheme(),
        save: (mode) => void prefs.set(MODE_KEY, mode),
        encode: (mode) => ({ [MODE_KEY]: mode }),
        decode: (stored) => {
          const mode = stored(MODE_KEY);
          return COLOR_SCHEMES.find((scheme) => scheme === mode) ?? null;
        },
      }),
      accent: new SyncedValue(sessions, {
        initial: presetAccent("blue"),
        local: () => this.accent(),
        save: (accent) => void prefs.setAll(storedAccent(accent)),
        encode: encodeAccent,
        decode: (stored) => decodeAccent(stored(ACCENT_SCHEME_KEY), stored(ACCENT_CUSTOM_KEY)),
      }),
      pack: new SyncedValue(sessions, {
        initial: DEFAULT_PACK,
        local: () => this.fileIconPack(),
        save: (pack) => void prefs.set(PACK_KEY, pack),
        encode: (pack) => ({ [PACK_KEY]: pack }),
        decode: (stored) => {
          const pack = stored(PACK_KEY);
          return typeof pack === "string" && isPackRef(pack) ? pack : null;
        },
      }),
    };
  }

  colorScheme(): ColorScheme {
    return this.prefs.choice(MODE_KEY, COLOR_SCHEMES, "system");
  }

  /** 用户选的强调色，与主机同步。界面实际用的是 `shownAccent`。 */
  accent(): Accent {
    const scheme = this.prefs.get(ACCENT_SCHEME_KEY, "blue");
    return (
      ACCENT_PRESETS.find((preset) => preset.scheme === scheme) ??
      decodeAccent(scheme, this.prefs.get(ACCENT_CUSTOM_KEY, 0)) ??
      presetAccent("blue")
    );
  }

  /** 从壁纸取的颜色；`null` = 这台设备不支持，不显示这一项。 */
  wallpaper(): Accent | null {
    const color = this.wallpaperColor();
    return color === null ? null : customAccent(parseHex(color));
  }

  /** 用户要求跟随壁纸。 */
  followsWallpaper(): boolean {
    return this.prefs.get(WALLPAPER_KEY, false);
  }

  /** 立即生效；存不进去时恢复原样并返回假。 */
  followWallpaper(on: boolean): Promise<boolean> {
    return this.prefs.save(WALLPAPER_KEY, on);
  }

  /** 界面此刻用的强调色。 */
  shownAccent(): Accent {
    return (this.followsWallpaper() ? this.wallpaper() : null) ?? this.accent();
  }

  /** 图标包引用，例如 `builtin:zerx-color`。 */
  fileIconPack(): string {
    return this.prefs.get(PACK_KEY, DEFAULT_PACK);
  }

  setColorScheme(scheme: ColorScheme): void {
    this.synced.mode.set(scheme);
  }

  setAccent(accent: Accent): void {
    this.synced.accent.set(accent);
  }

  setFileIconPack(pack: string): void {
    this.synced.pack.set(pack);
  }
}
