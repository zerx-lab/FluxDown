// 操作区按钮上方的一句话，如「匹配 3 条中的 3 条」。
import type { JSX, Signal } from "nsh";
import { cleanup, context, platform, View } from "nsh";
import { FloatingActions } from "./Button";
import { readableGlass } from "./ios/controlsButton";
import { Text } from "./Text";

/** 操作区里现在有几句说明；自绘的操作区据此把背后的内容隐去。 */
export const FooterNotes = context<Signal<number> | null>(null);

export interface FooterNoteProps {
  children: string;
  tone?: "muted" | "destructive";
  testID?: string;
}

export function FooterNote(props: FooterNoteProps): JSX.Element {
  // iOS 的操作区直接浮在内容上，文字自带一块玻璃才不和背后的字叠在一起；Android 的内容在这之前已经隐去。
  const glass = platform.os === "ios" && FloatingActions();
  const notes = FooterNotes();
  if (notes) {
    notes.update((count) => count + 1);
    cleanup(() => notes.update((count) => count - 1));
  }
  return (
    <View
      class={`max-w-full self-center ${glass ? "rounded-container px-4 py-2" : ""}`}
      style={glass ? readableGlass() : undefined}
      accessible
      accessibilityLiveRegion="polite"
      accessibilityLabel={props.children}
    >
      <Text variant="meta" weight="medium" tone={props.tone} align="center" numeric selectable={props.tone === "destructive"} testID={props.testID}>
        {props.children}
      </Text>
    </View>
  );
}
