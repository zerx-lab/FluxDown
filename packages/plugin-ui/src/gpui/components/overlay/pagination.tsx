// Pagination（gpui-component 带外观、gpui-base 只是导航容器）与 `pagination_items`。
import { View, type ViewStyle } from "nsh";
import { Button as BaseButton, Menu, MenuItem } from "nsh/base";
import { theme as uiTheme } from "../../../ui";
import type { Element } from "../../element";
import { Box } from "../../render/draw";
import { call } from "../../render/events";
import { pointerPress, PressLayer } from "../../render/press";
import { colors } from "../../theme";
import { type ComponentSize, SIZES } from "../button";
import { component, type DrawProps, elementId, type Method, provide } from "../registry";
import { Face, flag, focusRing, Label, on, popup, popupInk, positive, refuse, sizeMethod, words } from "./common";

export type PageEntry = { page: number; ellipsis?: undefined } | { ellipsis: [number, number]; page?: undefined };

const MAX_PAGE = 0xffff_ffff;
const MAX_VISIBLE = 10_000;
const MAX_MENU_PAGES = 100;

/** 与 gpui-base 的 `calculate_items` 一致；省略号给首尾页（闭区间）。 */
function layout(current: number, total: number, visible: number): PageEntry[] {
  if (total <= 1) return [];
  const max = Math.max(visible, 5);
  const range = (first: number, last: number) => Array.from({ length: last - first + 1 }, (_, i): PageEntry => ({ page: first + i }));
  if (total <= max) return range(1, total);
  const side = Math.floor((max - 3) / 2);
  const start = current <= side + 1 ? 2 : current > total - side - 1 ? total - side - 1 : current - side;
  const end = current >= total - side ? total - 1 : current <= side + 1 ? side + 2 : current + side;
  const out: PageEntry[] = [{ page: 1 }];
  if (start > 2) out.push({ ellipsis: [2, start - 1] });
  out.push(...range(start, end));
  if (end < total - 1) out.push({ ellipsis: [end + 1, total - 1] });
  out.push({ page: total });
  return out;
}

export function pagination_items(current_page: unknown, total_pages: unknown, visible_pages: unknown = 5): PageEntry[] {
  const count = (value: unknown, max: number): number => {
    if (typeof value !== "number" || !Number.isFinite(value) || value < 0 || value > max)
      throw new TypeError(
        `pagination_items(current_page, total_pages, visible_pages?) expects non-negative page numbers up to ${MAX_PAGE} and at most ${MAX_VISIBLE} visible pages`,
      );
    return Math.trunc(value);
  };
  const total = Math.max(1, count(total_pages, MAX_PAGE));
  const current = Math.min(Math.max(1, count(current_page, MAX_PAGE)), total);
  return layout(current, total, count(visible_pages, MAX_VISIBLE));
}

function PaginationView(props: DrawProps) {
  const node = () => props.node();
  const p = () => node().props;
  const size = () => (p().size as ComponentSize | undefined) ?? "medium";
  const total = () => (p().total_pages as number | undefined) ?? 1;
  const current = () => Math.min((p().current_page as number | undefined) ?? 1, total());
  const off = () => p().disabled === true;
  const compact = () => p().compact === true;
  const request = (page: number) => {
    const handler = node().on.on_change;
    if (handler && !off() && page !== current() && page >= 1 && page <= total()) call(node(), "Pagination.on_change", handler, page);
  };
  // 原生这些是带外观的 `Button`：按下 `prevent_default`（不夺焦点），禁用时 `stop_propagation`，
  // 启用时点击照常冒泡（当前页没有处理器也一样）。
  const press = pointerPress(node);
  // 源码里所有按钮都是紧凑内边距。
  const tight = (): ViewStyle => (compact() ? {} : { paddingLeft: SIZES[size()].compact, paddingRight: SIZES[size()].compact });
  const edge = (step: -1 | 1) => off() || (step < 0 ? current() <= 1 : current() >= total());
  const arrow = (step: -1 | 1, label: string) => (
    <Face
      style={tight()}
      ink={props.ink}
      variant="ghost"
      size={size()}
      icon={step < 0 ? "chevron-left" : compact() ? "chevron-right" : undefined}
      iconAfter={step > 0 && !compact() ? "chevron-right" : undefined}
      label={compact() ? undefined : label}
      accessibilityLabel={label}
      disabled={edge(step)}
      onPress={() => press.activate(() => request(current() + step))}
      layer={<PressLayer node={node} keepFocus swallow={edge(step)} press={press} />}
    />
  );
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      role="navigation"
      accessibilityLabel={words("Pagination", "分页")}
      style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", columnGap: 4, rowGap: 4, padding: 8, ...props.frame.style }}
    >
      {arrow(-1, words("Previous", "上一页"))}
      <Each of={compact() ? [] : layout(current(), total(), (p().visible_pages as number | undefined) ?? 5)} key={(e: PageEntry) => (e.page ?? `gap${e.ellipsis![0] <= 2 ? "l" : "r"}`)}>
        {(entry) => (
          <If
            when={entry().page !== undefined}
            else={
              <Menu
                margin={8}
                popupStyle={{ ...popup(), padding: 4, maxHeight: 240 }}
                // 原生浮层触发器按下时 `stop_propagation`。
                trigger={<Face ink={props.ink} variant="ghost" size={size()} icon="ellipsis" accessibilityLabel={words("More pages", "更多页")} disabled={off()} layer={<PressLayer node={node} swallow />} />}
              >
                <Each
                  of={(() => {
                    const [first, last] = entry().ellipsis ?? [1, 0];
                    const length = Math.min(last - first + 1, MAX_MENU_PAGES);
                    const from = current() > last ? last - length + 1 : first;
                    return Array.from({ length: Math.max(0, length) }, (_, i) => from + i);
                  })()}
                  key={(page: number) => page}
                >
                  {(page) => (
                    <MenuItem onSelect={() => request(page())} class="items-center rounded-sm px-3 py-1 focus:bg-muted">
                      <Label ink={popupInk} text={String(page())} />
                    </MenuItem>
                  )}
                </Each>
              </Menu>
            }
          >
            <BaseButton
              disabled={off()}
              accessibilityLabel={`${words("Page", "第")} ${entry().page}`}
              accessibilityState={{ selected: entry().page === current(), disabled: off() }}
              onPress={() => press.activate(() => request(entry().page!))}
              style={{
                // 当前页是描边默认按钮，其余是 ghost。
                minWidth: SIZES[size()].height,
                height: SIZES[size()].height,
                paddingLeft: SIZES[size()].compact,
                paddingRight: SIZES[size()].compact,
                alignItems: "center",
                justifyContent: "center",
                borderRadius: uiTheme().radius.md,
                borderWidth: 1,
                borderColor: entry().page === current() ? colors().input : "#00000000",
                backgroundColor: entry().page === current() ? colors().background : "#00000000",
                opacity: off() ? 0.5 : 1,
              }}
              hoverStyle={off() || entry().page === current() ? undefined : { backgroundColor: colors().secondary }}
              focusVisibleStyle={focusRing()}
            >
              <Label ink={props.ink} text={String(entry().page)} style={{ fontSize: SIZES[size()].font, lineHeight: undefined, lineHeightRatio: 1.25, color: colors().foreground, numberOfLines: 1 }} />
              <PressLayer node={node} keepFocus swallow={off()} press={press} />
            </BaseButton>
          </If>
        )}
      </Each>
      {arrow(1, words("Next", "下一页"))}
    </View>
  );
}

const pagination = component("component.Pagination", {
  draw: PaginationView,
  methods: {
    ...refuse("Pagination", "disabled"),
    disabled: flag("Pagination", "disabled"),
    current_page: positive("Pagination", "current_page"),
    total_pages: positive("Pagination", "total_pages"),
    visible_pages: positive("Pagination", "visible_pages"),
    on_change: on("Pagination", "on_change"),
    compact: function (this: Element) {
      this.node.props.compact = true;
      return this;
    } as Method,
    size: sizeMethod,
  },
});
const basePagination = component("base.Pagination", {
  draw: (props) => <Box {...props} />,
});

provide("gpui-component", { Pagination: { new: (id: unknown) => pagination(elementId(id)) } });
provide("gpui-base", { Pagination: { new: (id: unknown) => basePagination(elementId(id)) }, pagination_items });
