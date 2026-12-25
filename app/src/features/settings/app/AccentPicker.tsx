// 主题色：预设、自定义，以及安卓的跟随壁纸。选中的用外圈标出，不只靠颜色。
import type { JSX, Signal } from "nsh";
import { signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../../i18n";
import { usePageHost } from "../../../shell";
import { appearance, prefs } from "../../../store";
import {
  ACCENT_CUSTOM_KEY,
  ACCENT_PRESETS,
  ACCENT_SCHEME_KEY,
  type Accent,
  type AccentPreset,
  customAccent,
  parseHex,
  type Rgb,
  toHex,
} from "../../../theme";
import { toOklch, withLightness } from "../../../theme/color";
import { Field, Icon, Row, Section, Slider, Text } from "../../../ui";
import { saveError } from "../services/text";
import { SettingItem } from "./focus";
import { Problem } from "./rows";

export const WALLPAPER_KEY = "appearance.dynamic_color";

const NAMES: Record<AccentPreset, () => string> = {
  blue: () => t("colorBlue"),
  green: () => t("colorGreen"),
  violet: () => t("colorViolet"),
  rose: () => t("colorRose"),
  orange: () => t("colorOrange"),
  indigo: () => t("colorIndigo"),
};

/** 正在用从壁纸取的颜色。 */
const following = (): boolean => appearance.followsWallpaper() && appearance.wallpaper() !== null;

/** 上次调过的自定义色；换回预设后仍然留着。 */
function savedCustom(): Accent | null {
  const stored = prefs.get(ACCENT_CUSTOM_KEY, 0);
  return stored === 0 ? null : customAccent(stored);
}

/** 色值框里还没有采用的输入。 */
interface TypedHex {
  text: string;
  invalid: boolean;
}

export function AccentPicker(): JSX.Element {
  const host = usePageHost();
  const editing = signal(untracked(() => appearance.accent().scheme === "custom"));
  const failed = signal(false);
  const typed = signal<TypedHex | null>(null);
  const follow = async (on: boolean) => {
    failed.set(false);
    if (!(await appearance.followWallpaper(on))) failed.set(true);
  };
  /** 点了颜色就是要用这个颜色，不再跟随壁纸；色值框里没采用的输入作废，它失去焦点时不能再覆盖。 */
  const choose = (accent: Accent) => {
    Haptics.selection();
    typed.set(null);
    if (untracked(following)) void follow(false);
    appearance.setAccent(accent);
  };
  const isChosen = (scheme: Accent["scheme"]) => !following() && appearance.accent().scheme === scheme;

  return (
    <SettingItem id={[ACCENT_SCHEME_KEY, ACCENT_CUSTOM_KEY, WALLPAPER_KEY]}>
      <View class="gap-2 self-stretch">
        <Section title={t("themeColor")} testID="accent">
          <If when={appearance.wallpaper() !== null}>
            <Row
              title={t("mobileDynamicColor")}
              description={t("appWallpaperColorDetail")}
              toggle={{ checked: appearance.followsWallpaper(), onChange: (on) => void follow(on) }}
              error={failed() ? t("appSaveFailed") : null}
              testID="accent-wallpaper"
            />
          </If>
          <View class="flex-row flex-wrap px-2 py-3" role="radiogroup" accessibilityLabel={t("themeColor")}>
            <Each of={ACCENT_PRESETS} key={(preset) => preset.scheme}>
              {(preset) => (
                <View class={CELL}>
                  <Swatch
                    label={NAMES[preset().scheme]()}
                    color={toHex(preset().rgb)}
                    checked={isChosen(preset().scheme)}
                    onPress={() => {
                      editing.set(false);
                      choose(preset());
                    }}
                    testID={`accent-${preset().scheme}`}
                  />
                </View>
              )}
            </Each>
            <View class={CELL}>
              <Swatch
                label={t("colorCustom")}
                color={isChosen("custom") ? toHex(appearance.accent().rgb) : null}
                checked={isChosen("custom")}
                onPress={() => {
                  editing.set(true);
                  const saved = untracked(savedCustom);
                  if (saved !== null && !untracked(() => isChosen("custom"))) choose(saved);
                }}
                testID="accent-custom"
              />
            </View>
          </View>
          <If when={editing()}>
            <CustomColor typed={typed} onChoose={choose} />
          </If>
        </Section>
        <Problem text={saveError(host, ACCENT_SCHEME_KEY) ?? saveError(host, ACCENT_CUSTOM_KEY)} />
      </View>
    </SettingItem>
  );
}

/**
 * 一行放得下全部颜色时紧挨着排；放不下就四个一行，不让最后一个单独落到下一行。
 * 384 = 七个 48，加上左右各一份页边距 16 与卡片内边距 8；增减颜色时要改。
 */
const CELL = "@max-[384px]:w-1/4 @max-[384px]:items-center";

interface SwatchProps {
  label: string;
  /** `null`：还没有颜色，显示调色板。 */
  color: string | null;
  checked: boolean;
  onPress: () => void;
  testID: string;
}

function Swatch(props: SwatchProps): JSX.Element {
  return (
    <View
      role="radio"
      accessibilityLabel={props.label}
      accessibilityState={{ checked: props.checked }}
      onPress={() => props.onPress()}
      class="size-12 items-center justify-center rounded-full transition-colors duration-120 ease-out active:bg-muted"
      testID={props.testID}
    >
      <View
        class={`size-10 items-center justify-center rounded-full border-2 transition-colors duration-120 ease-out ${props.checked ? "border-foreground" : "border-transparent"}`}
      >
        <If
          when={props.color}
          else={
            <View class="size-7 items-center justify-center rounded-full bg-muted">
              <Icon name="palette" size={16} tone="muted" />
            </View>
          }
        >
          {(color) => <View class="size-7 rounded-full" style={{ backgroundColor: color() }} />}
        </If>
      </View>
    </View>
  );
}

const LIGHTNESS = 0.62;
const CHROMA = 0.2;
const HUE_MAX = 359;

const colorOf = (hue: number): Rgb =>
  withLightness({ l: LIGHTNESS, c: CHROMA, h: (hue * Math.PI) / 180 }, LIGHTNESS);

const hueOf = (rgb: Rgb): number => Math.min(HUE_MAX, Math.round(((toOklch(rgb).h * 180) / Math.PI + 360) % 360));

/** 滑杆下方的色带：各段明度相同，看得出往哪边拖。 */
const SPECTRUM = `linear-gradient(to right, ${Array.from({ length: 13 }, (_, step) => toHex(colorOf(step * 30))).join(", ")})`;

function CustomColor(props: { typed: Signal<TypedHex | null>; onChoose: (accent: Accent) => void }): JSX.Element {
  /** 拖动时只换预览，松手才换整个界面的颜色。 */
  const dragged = signal<number | null>(null);
  const shown = () => {
    const hue = dragged();
    return hue === null ? appearance.accent().rgb : colorOf(hue);
  };
  return (
    <View class="gap-4 px-4 pb-4" testID="accent-editor">
      <View class="gap-1">
        <Text variant="meta" tone="muted">
          {t("mobileColorHue")}
        </Text>
        <Slider
          value={dragged() ?? hueOf(appearance.accent().rgb)}
          max={HUE_MAX}
          onChange={(hue) => {
            props.typed.set(null);
            dragged.set(hue);
          }}
          onChangeEnd={(hue) => {
            dragged.set(null);
            props.onChoose(customAccent(colorOf(hue)));
          }}
          accessibilityLabel={t("mobileColorHue")}
          testID="accent-hue"
        />
        <View class="px-3">
          <View class="h-2 rounded-full" style={{ backgroundImage: SPECTRUM }} accessibilityElementsHidden />
        </View>
      </View>
      <View class="flex-row items-end gap-3">
        <View class="min-w-0 flex-1">
          <HexField rgb={shown()} typed={props.typed} onSave={(rgb) => props.onChoose(customAccent(rgb))} />
        </View>
        <View class="size-12 rounded-control" style={{ backgroundColor: toHex(shown()) }} accessibilityElementsHidden />
      </View>
    </View>
  );
}

const HEX = /^#[0-9a-f]{6}$/i;

function HexField(props: { rgb: Rgb; typed: Signal<TypedHex | null>; onSave: (rgb: Rgb) => void }): JSX.Element {
  const { typed } = props;
  const commit = () => {
    const text = untracked(typed)?.text;
    if (text === undefined) return;
    const hex = `#${text.trim().replace(/^#/, "")}`;
    if (HEX.test(hex)) props.onSave(parseHex(hex));
    else typed.set({ text, invalid: true });
  };
  return (
    <Field
      label={t("mobileColorHex")}
      kind="code"
      value={typed()?.text ?? toHex(props.rgb)}
      onChange={(text) => typed.set({ text, invalid: false })}
      maxLength={7}
      returnKey="done"
      onSubmit={commit}
      onBlur={commit}
      error={typed()?.invalid ? t("mobileHexInvalid") : null}
      testID="accent-hex"
    />
  );
}
