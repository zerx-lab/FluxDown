// 资源列表的一行：勾选框、类型图标、名称与说明；同一个视频有几种画质时可以换。
import type { JSX } from "nsh";
import { View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../../i18n";
import { ActionMenu, Button, Checkbox, FileIcon, Icon, isLargeText, Text } from "../../../ui";
import type { MediaItem, Source } from "./grouping";
import { detailOf, qualityDetail, qualityText } from "./labels";

/** 左侧勾选区宽度。 */
const GUTTER = 56;

export interface ResourceRowProps {
  item: MediaItem;
  /** 要下载的画质。 */
  source: Source;
  name: string;
  picked: boolean;
  disabled: boolean;
  onPick: (picked: boolean) => void;
  /** 参数是 `Source.rendition`。 */
  onQuality: (rendition: string) => void;
}

export function ResourceRow(props: ResourceRowProps): JSX.Element {
  const locked = () => props.item.protected;
  const detail = () => detailOf(props.item, props.source);
  const toggle = () => {
    Haptics.selection();
    props.onPick(!props.picked);
  };
  return (
    <View class="min-h-14 flex-row items-center" testID={`media:${props.name}`}>
      <View class="shrink-0 items-center" style={{ width: GUTTER }}>
        <If when={!locked()} else={<Icon name="shield-alert" size={24} tone="muted" />}>
          <Checkbox
            checked={props.picked}
            accessibilityLabel={`${props.name}, ${detail()}`}
            disabled={props.disabled}
            onChange={(picked) => props.onPick(picked)}
            testID={`media-pick:${props.name}`}
          />
        </If>
      </View>
      <View class={`min-w-0 flex-1 self-stretch pr-4 ${isLargeText() ? "" : "flex-row items-center gap-2"}`}>
        {/* 读屏用左侧的勾选框；受保护的没有勾选框，整行念出来。 */}
        <View
          accessible={locked()}
          accessibilityLabel={locked() ? `${props.name}, ${detail()}, ${t("appMediaProtected")}` : undefined}
          accessibilityElementsHidden={!locked()}
          focusable={false}
          onPress={locked() || props.disabled ? undefined : toggle}
          class={`min-h-14 min-w-0 flex-row items-center gap-3 rounded-control py-2 transition-colors duration-120 ease-out ${
            isLargeText() ? "" : "flex-1 self-stretch"
          } ${locked() ? "" : "active:bg-muted"}`}
        >
          <FileIcon name={props.source.resource.name ?? ""} kind={props.item.kind === "file" ? undefined : props.item.kind} size={24} />
          <View class="min-w-0 flex-1 gap-0.5">
            <Text lines={2} tone={locked() ? "muted" : "default"}>
              {props.name}
            </Text>
            <Text variant="meta" tone="muted" lines={isLargeText() ? 3 : 2} numeric>
              {detail()}
            </Text>
            <If when={locked()}>
              <Text variant="meta" tone="muted">
                {t("appMediaProtected")}
              </Text>
            </If>
          </View>
        </View>
        <If when={props.item.sources.length > 1 && !locked()}>
          <View class={`shrink-0 ${isLargeText() ? "-ml-3 flex-row pb-2" : "-mr-3"}`}>
            <ActionMenu
              title={props.name}
              items={props.item.sources.map((source) => ({
                id: source.resource.id,
                label: qualityText(source),
                detail: qualityDetail(source) || undefined,
                checked: source === props.source,
                disabled: props.disabled,
                onSelect: () => props.onQuality(source.rendition),
              }))}
              trigger={
                <Button
                  variant="ghost"
                  size="sm"
                  icon="chevrons-up-down"
                  label={qualityText(props.source)}
                  accessibilityHint={t("appMediaQuality", { name: props.name, quality: qualityText(props.source) })}
                  testID={`media-quality:${props.name}`}
                />
              }
            />
          </View>
        </If>
      </View>
    </View>
  );
}
