// `Notification`：一颗按钮，按下时把通知推到窗口右下角。
import { computed } from "nsh";
import type { Element, Listener, Node } from "../../element";
import { call } from "../../render/events";
import { pushNotification, type ToastLevel } from "../../window";
import { StyledButton } from "../button";
import { component, type DrawProps, listen, type Method, provide } from "../registry";
import { bool, filled, noChildren, oneOf, set, str } from "./args";

const LEVELS = ["info", "success", "warning", "error"] as const;
const AUTOHIDE_MS = 5000;

function NotificationView(props: DrawProps) {
  const p = () => props.node().props;
  const press = () => {
    const node = props.node();
    const title = node.props.title as string | undefined;
    const message = node.props.message as string | undefined;
    const fire = (name: string) => {
      const handler = node.on[name];
      return handler ? () => void call(node, `Notification.${name}`, handler) : undefined;
    };
    pushNotification(
      {
        id: `notification:${node.key}`,
        title: title ?? message ?? "",
        description: title === undefined ? undefined : message,
        level: (node.props.level as ToastLevel | undefined) ?? "info",
        on_press: fire("notification_click"),
        on_close: fire("on_close"),
      },
      node.props.autohide === false ? null : AUTOHIDE_MS,
    );
  };
  // 触发器就是一颗默认样式的 `Button`：同一套外观，点击接到推送通知。
  const trigger = computed((): Node => ({ ...props.node(), props: { label: p().label }, on: { on_click: press } }));
  return <StyledButton node={trigger} ink={props.ink} frame={props.frame} />;
}

const notification = component("component.Notification", {
  draw: NotificationView,
  methods: {
    title: set("title", (v) => str(v, "Notification.title(text) expects a string")),
    message: set("message", (v) => str(v, "Notification.message(text) expects a string")),
    type: set("level", (v) => oneOf(LEVELS, v, "Notification.type")),
    autohide: set("autohide", (v) => bool(v, "Notification.autohide(value) expects boolean")),
    // `on_click` 是通知卡片的回调，不能挂成按钮自身的点击事件。
    on_click: function (this: Element, handler: unknown) {
      if (typeof handler !== "function") throw new TypeError("on_click(handler) expects a function");
      this.node.on.notification_click = handler as Listener;
      return this;
    } as Method,
    on_close: listen("on_close"),
    child: noChildren("Notification does not accept children"),
  },
});

provide("gpui-component", {
  Notification: {
    new: (id: unknown, text: unknown, on_effect_error: unknown) => {
      const usage = "Notification(id, label, on_effect_error) expects two non-empty strings and a callback";
      if (typeof on_effect_error !== "function") throw new TypeError(usage);
      const element = notification(filled(id, usage));
      element.node.props.label = filled(text, usage);
      return element;
    },
  },
});
