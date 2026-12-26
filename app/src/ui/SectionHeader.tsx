// 长列表里的分组标题（「今天」「昨天」）。有底色，可以在 `List` 里吸顶。
import type { JSX } from "nsh";
import { View } from "nsh";
import { Button } from "./Button";
import { isLargeText } from "./env";
import { Text } from "./Text";
import type { ButtonAction } from "./types";

export interface SectionHeaderProps {
  title: string;
  /** 标题后的数量等补充。 */
  detail?: string;
  action?: ButtonAction;
}

export function SectionHeader(props: SectionHeaderProps): JSX.Element {
  return (
    <View class="min-h-10 flex-row flex-wrap items-center gap-x-3 self-stretch bg-background px-4 @[600px]:px-6">
      <View class={`min-w-0 shrink grow flex-row flex-wrap items-baseline gap-x-2 py-2 ${isLargeText() ? "basis-full" : "basis-40"}`}>
        <Text variant="meta" weight="strong" header>
          {props.title}
        </Text>
        <If when={props.detail}>
          {(detail) => (
            <Text variant="meta" tone="muted" numeric>
              {detail()}
            </Text>
          )}
        </If>
      </View>
      <If when={props.action}>
        {(action) => (
          <View class={`max-w-full ${isLargeText() ? "-ml-3 pb-1" : "-mr-3"}`}>
            <Button
              variant="ghost"
              size="sm"
              label={action().label}
              icon={action().icon}
              busy={action().busy}
              disabled={action().disabled}
              onPress={() => action().onPress()}
            />
          </View>
        )}
      </If>
    </View>
  );
}
