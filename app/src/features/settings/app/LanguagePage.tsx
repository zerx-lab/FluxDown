// 语言：跟随系统或指定一种，选中后整个界面立即改用它。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { launch } from "../../../bridge";
import { language, languageChoice, languages, setLanguage, t } from "../../../i18n";
import { matchLanguage } from "../../../i18n/match";
import { reasonOf } from "../../../shell";
import { Button, Page, Text } from "../../../ui";
import { onAndroid, openSystemSettings } from "./device";
import { SettingItem } from "./focus";
import { lines, type ListOption, OptionList } from "./rows";

export const LANGUAGE = "mobile.locale";
const SYSTEM = "system";

const nameOf = (tag: string): string => languages.find((language) => language.tag === tag)?.name ?? tag;

/** 手机的语言对应应用里的哪一种。系统把应用内选定的语言排在 `localeSettings` 最前，所以只看启动参数。 */
const phoneLanguage = (): string => matchLanguage(launch.systemLocales, languages.map(({ tag }) => tag));

/** 跟随系统时会用哪种语言。 */
const systemLanguage = (): string => nameOf(languageChoice() === null ? language() : phoneLanguage());

/** 设置首页右侧显示的当前值。 */
export function languageValue(): string {
  const choice = languageChoice();
  return choice === null ? t("themeModeSystem") : nameOf(choice);
}

export function LanguagePage(): JSX.Element {
  const pending = signal<string | null>(null);
  const failure = signal<string | null>(null);
  const options = (): ListOption<string>[] => [
    { id: SYSTEM, label: t("themeModeSystem"), detail: systemLanguage() },
    ...languages.map(({ tag, name }) => ({ id: tag, label: name })),
  ];
  const choose = async (id: string) => {
    if (untracked(pending) !== null) return;
    pending.set(id);
    failure.set(null);
    try {
      await setLanguage(id === SYSTEM ? null : id);
    } catch (error) {
      failure.set(reasonOf(error));
    } finally {
      pending.set(null);
    }
  };
  return (
    <Page title={t("language")} variant="pushed">
      <SettingItem id={LANGUAGE}>
        <View class="gap-2 self-stretch">
          <Text variant="meta" tone="muted" class="px-1">
            {lines(t("appLanguageDetail"), onAndroid ? undefined : t("appLanguagePrompts"))}
          </Text>
          {/* iOS 的权限弹窗由系统显示，应用改不了它的语言。按钮文字与说明左对齐。 */}
          <If when={!onAndroid}>
            <View class="-ml-2 self-start">
              <Button
                label={t("doctorActionOpenSettings")}
                variant="ghost"
                size="sm"
                onPress={() => void openSystemSettings("app")}
                testID="language-system-settings"
              />
            </View>
          </If>
          <OptionList
            options={options()}
            selected={languageChoice() ?? SYSTEM}
            busy={pending()}
            onSelect={(id) => void choose(id)}
            error={failure()}
            testID="language"
          />
        </View>
      </SettingItem>
    </Page>
  );
}
