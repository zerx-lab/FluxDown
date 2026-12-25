// 自绘标题栏里的按钮。iOS 的标题栏由系统绘制，不用它。
import type { JSX } from "nsh";
import { Button, IconButton } from "./Button";
import { ActionMenu } from "./menus";
import type { BarAction } from "./types";

export function BarActions(props: { items: readonly BarAction[] | undefined }): JSX.Element {
  return (
    <Each of={props.items ?? []} key={(item) => item.id}>
      {(item) => (
        <If when={item().menu} else={<BarButton item={item()} />}>
          {(menu) => <ActionMenu items={menu()} trigger={<BarButton item={item()} />} />}
        </If>
      )}
    </Each>
  );
}

function BarButton(props: { item: BarAction }): JSX.Element {
  return (
    <If
      when={props.item.icon}
      else={
        <Button
          variant="ghost"
          size="sm"
          label={props.item.label}
          busy={props.item.busy}
          disabled={props.item.disabled}
          onPress={() => props.item.onPress?.()}
          testID={props.item.id}
        />
      }
    >
      {(icon) => (
        <IconButton
          icon={icon()}
          label={props.item.label}
          dot={props.item.dot}
          selected={props.item.selected}
          busy={props.item.busy}
          disabled={props.item.disabled}
          onPress={() => props.item.onPress?.()}
          testID={props.item.id}
        />
      )}
    </If>
  );
}
