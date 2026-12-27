// 输入框里的「粘贴」。iOS 用系统的粘贴按钮，点它不再询问是否允许读取（CONTRACT §3.6）；Android 用普通按钮读剪贴板。
import type { JSX } from "nsh";
import { cleanup, colorScheme, nativeComponent, platform, signal, untracked } from "nsh";
import manifest from "../../nsh.json";
import { isCancelled, native } from "../bridge";
import { t } from "../i18n";
import { IconButton, useFieldNote } from "../ui";
import { reasonOf } from "./reasonOf";
import { currentSheet } from "./sheets";

export interface PasteButtonProps {
  /** 剪贴板里的原文，至少有一个不是空白的字。 */
  onPaste: (text: string) => void;
}

interface SystemPasteProps {
  background: string;
  foreground: string;
  radius: number;
  display: "full" | "icon";
}

const SystemPaste = nativeComponent<SystemPasteProps, { reading: Record<string, never>; paste: { text: string | null } }>("fluxdown.paste", {
  props: ["background", "foreground", "radius", "display"],
  events: ["reading", "paste"],
});

/** 与输入框同色，看上去是框内的图标；换强调色不影响这两个令牌。 */
const colors = () => manifest.theme.cssVars[colorScheme()];

export function PasteButton(props: PasteButtonProps): JSX.Element {
  const note = useFieldNote();
  const sheet = untracked(currentSheet);
  const reading = signal(false);
  let gone = false;
  cleanup(() => {
    gone = true;
  });
  /** 点下按钮时输入框里的内容。 */
  let before = "";
  const begin = () => {
    before = note.content();
    note.show(null);
  };
  // 别的设备上复制的内容要读一会儿。这期间面板关了、内容改了或开始提交了，读到的就不再是用户要的。
  const stale = () => gone || (sheet !== null && !untracked(sheet.open)) || untracked(note.locked) || note.content() !== before;
  const take = (text: string | null) => {
    if (text === null || text.trim() === "") {
      note.show(t("mobileClipboardEmpty"));
      return;
    }
    note.show(null);
    props.onPaste(text);
  };
  const read = async () => {
    if (untracked(reading)) return;
    begin();
    reading.set(true);
    try {
      const { text } = await native.clipboard.read();
      if (!stale()) take(text);
    } catch (error) {
      if (!stale() && !isCancelled(error)) note.show(reasonOf(error));
    } finally {
      if (!gone) reading.set(false);
    }
  };
  return (
    <If
      when={platform.os === "ios" && !note.locked()}
      else={
        // iOS 上只在输入框停用时出现，此时按不动。
        <IconButton
          icon="clipboard-paste"
          tone="primary"
          label={t("mobilePaste")}
          disabled={note.locked()}
          onPress={() => void read()}
          testID="paste"
        />
      }
    >
      {/* 系统要求按钮看得清、点得着才给内容，所以不设透明度；读屏名称也由系统给出。 */}
      <SystemPaste
        class="min-h-12 min-w-12 shrink-0"
        background={colors().muted}
        foreground={colors().foreground}
        radius={manifest.tailwind.radius.control}
        display="icon"
        onReading={begin}
        onPaste={({ text }) => {
          if (!stale()) take(text);
        }}
        testID="paste"
      />
    </If>
  );
}
