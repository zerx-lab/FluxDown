// 更新内容：按界面语言取段落，标题、列表、段落各自排版；行内标记按原文显示。
import type { JSX } from "nsh";
import { View } from "nsh";
import { language } from "../../i18n";
import type { ReleaseNoteDto } from "../../shared/protocol";
import { localizedReleaseBody, type ReleaseNoteBlock, releaseDate, releaseNoteBlocks, stripVersionHeading } from "../../shared/settings";
import { Text } from "../../ui";

export function ReleaseNotes(props: { notes: readonly ReleaseNoteDto[] }): JSX.Element {
  return (
    <View class="gap-6">
      <Each of={props.notes} key={(note) => note.version}>
        {(note) => <Version note={note()} />}
      </Each>
    </View>
  );
}

function Version(props: { note: ReleaseNoteDto }): JSX.Element {
  const title = () => {
    const date = releaseDate(props.note.publishedAt);
    return date === null ? `v${props.note.version}` : `v${props.note.version} · ${date}`;
  };
  const blocks = () => {
    const body = localizedReleaseBody(props.note.body, language());
    return releaseNoteBlocks(stripVersionHeading(body, props.note.version));
  };
  return (
    <View class="gap-2">
      <Text weight="strong" header>
        {title()}
      </Text>
      <Each of={blocks()} key="index">
        {(block) => <Block block={block()} />}
      </Each>
    </View>
  );
}

function Block(props: { block: ReleaseNoteBlock }): JSX.Element {
  const heading = () => (props.block.kind === "heading" ? props.block.text : null);
  const items = () => (props.block.kind === "list" ? props.block.items : []);
  const lines = () => (props.block.kind === "paragraph" ? props.block.lines.join("\n") : null);
  return (
    <View class="gap-1">
      <If when={heading()}>
        {(text) => (
          <Text variant="meta" weight="strong" header>
            {text()}
          </Text>
        )}
      </If>
      <Each of={items()} key="index">
        {(item) => (
          <View class="flex-row gap-2" style={{ paddingLeft: item().depth * 16 }}>
            <Text variant="meta" tone="muted">
              •
            </Text>
            <Text variant="meta" class="min-w-0 flex-1">
              {item().text}
            </Text>
          </View>
        )}
      </Each>
      <If when={lines()}>{(text) => <Text variant="meta">{text()}</Text>}</If>
    </View>
  );
}
