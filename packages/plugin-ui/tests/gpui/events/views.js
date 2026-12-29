// 事件传播与焦点的回归场景：脚本只用模块导出，`log` 记录脚本收到的事件。
const view = (body, setup) => (m) => {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  return class extends View {
    init(_props, cx) {
      this.log = [];
      setup?.call(this, m, cx);
    }
    record(cx, entry) {
      this.log.push(entry);
      cx.notify();
    }
    render(cx) {
      return v_flex()
        .p_4()
        .gap_2()
        .child(div().child(`log=${this.log.join("|")}`))
        .child(body.call(this, m, cx));
    }
  };
};

export const VIEWS = {
  // 外层带 `on_click` / `on_mouse_down`，里面依次是子视图、禁用元素、控件与标签。
  bubbling: view(function (m) {
    const { div } = m["gpui-kit"];
    const c = m["gpui-component"];
    const base = m["gpui-base"];
    return div()
      .id("outer")
      .on_click((_e, cx) => this.record(cx, "outer"))
      .on_mouse_down("left", (_e, cx) => this.record(cx, "down"))
      .child(this.child)
      .child(
        div()
          .id("off")
          .disabled(true)
          .child("disabled div")
          .on_click((_e, cx) => this.record(cx, "off")),
      )
      .child(c.Button.new("button-off").label("disabled button").disabled(true))
      .child(c.Checkbox.new("check").label("check").on_change((value, cx) => this.record(cx, `check:${value}`)))
      .child(base.Tabs.new("tabs").child(base.Tab.new("tab").child("tab").on_click((_e, cx) => this.record(cx, "tab"))));
  }, function (m, cx) {
    const { View, div } = m["gpui-kit"];
    const parent = this;
    class Child extends View {
      render() {
        return div()
          .id("child")
          .child("child body")
          .on_click((_e, cx) => parent.record(cx, "child"));
      }
    }
    this.child = cx.new(Child);
  }),
  // 同一按键两个绑定：后绑定的动作没有处理器，应落到另一个；上下文更深的优先。
  keys: view(function (m, cx) {
    const { div } = m["gpui-kit"];
    if (!this.handle) {
      this.handle = cx.focus_handle();
      cx.bind_keys([
        { keystroke: "ctrl-j", action: "inner", context: "Inner" },
        { keystroke: "ctrl-j", action: "outer", context: "Outer" },
        { keystroke: "ctrl-k", action: "outer" },
        { keystroke: "ctrl-k", action: "nobody" },
      ]);
    }
    return div()
      .key_context("Outer")
      .on_action("outer", (_e, cx) => this.record(cx, "outer"))
      .child(
        div()
          .id("area")
          .key_context("Inner")
          .track_focus(this.handle)
          .on_action("inner", (_e, cx) => this.record(cx, "inner"))
          .on_click((_e, cx) => {
            this.handle.focus();
            cx.notify();
          })
          .child("focus area"),
      );
  }),
  size: view(function (m) {
    const { div } = m["gpui-kit"];
    return div()
      .id("sized")
      .w(this.wide ? 200 : 100)
      .h(20)
      .on_size_change((size, cx) => this.record(cx, `size:${size.width}`))
      .on_click((_e, cx) => {
        this.wide = true;
        cx.notify();
      })
      .child("grow");
  }),
  dialog: view(function (m) {
    const { div } = m["gpui-kit"];
    return div()
      .id("opener")
      .child("open dialog")
      .on_click((_e, cx) => {
        window.open_dialog(() => div().id("wide").w(600).child("wide dialog body"));
        cx.notify();
      });
  }),
  // 三种文本框外面挂着一条有处理器的绑定、一条没有处理器的绑定和 `on_key_down`。
  inputs: view(function (m, cx) {
    const c = m["gpui-component"];
    const { v_flex } = m["gpui-base"];
    if (!this.line) {
      this.line = c.InputState.new("line");
      this.area = m["gpui-base"].TextareaState.new({ placeholder: "area" });
      this.count = c.InputState.new("count");
      cx.bind_keys([
        { keystroke: "ctrl-s", action: "save" },
        { keystroke: "z", action: "nobody" },
      ]);
    }
    return v_flex()
      .gap_2()
      .on_action("save", (_e, cx) => this.record(cx, "save"))
      .on_key_down((e, cx) => this.record(cx, e.keystroke))
      .child(c.Input.new(this.line))
      .child(c.Textarea.new(this.area))
      .child(c.NumberInput.new(this.count));
  }),
  outside: view(function (m) {
    const { div } = m["gpui-kit"];
    const { v_flex } = m["gpui-base"];
    return v_flex()
      .gap_4()
      .child(
        div()
          .id("panel")
          .p_4()
          .on_mouse_down_out((_e, cx) => this.record(cx, "out"))
          .child("inside"),
      )
      .child(div().id("away").p_4().child("away"));
  }),
  popovers: view(function (m) {
    const { div } = m["gpui-kit"];
    const base = m["gpui-base"];
    const popover = (button) =>
      base.Popover.new(button)
        .mouse_button(button)
        .trigger(div().child(`${button} trigger`))
        .content(div().child(`${button} content`))
        .on_open_change((open, cx) => this.record(cx, `${button}:${open}`));
    return base.v_flex().gap_4().child(popover("right")).child(popover("middle"));
  }),
  focus: view(function (m, cx) {
    const { div } = m["gpui-kit"];
    const { v_flex } = m["gpui-base"];
    this.handle ??= cx.focus_handle();
    return v_flex()
      .gap_2()
      .child(
        div()
          .id("focuser")
          .child("focus holder")
          .on_click((_e, cx) => {
            this.handle.focus();
            cx.notify();
          }),
      )
      .child(
        div()
          .track_focus(this.handle)
          .tab_stop(false)
          .on_key_down((e, cx) => this.record(cx, e.keystroke))
          .child("holder"),
      )
      .child(div().child(`focused=${this.handle.is_focused()}`));
  }),
  // 内容比 720×800 的窗口宽且高，按钮在右下角。
  oversized: view(function (m) {
    const { div } = m["gpui-kit"];
    const c = m["gpui-component"];
    const { h_flex, v_flex } = m["gpui-base"];
    return div()
      .id("opener")
      .child("open dialog")
      .on_click(() => {
        window.open_dialog(() =>
          v_flex()
            .child(div().h(1200).child("dialog top"))
            .child(
              h_flex()
                .child(div().w(900).child("dialog left"))
                .child(c.Button.new("corner").label("corner").on_click((_e, cx) => this.note(cx, "corner"))),
            ),
        );
      });
  }, note),
  controls: view(function (m) {
    const { div } = m["gpui-kit"];
    const c = m["gpui-component"];
    const flip = (name) => (value, cx) => {
      this[name] = value;
      this.record(cx, `${name}:${value}`);
    };
    return div()
      .id("outer")
      .on_click((_e, cx) => this.record(cx, "outer"))
      .child(c.Switch.new("switch").label("switch").checked(this.switch === true).on_change(flip("switch")))
      .child(c.Toggle.new("toggle").label("toggle").checked(this.toggle === true).on_change(flip("toggle")))
      .child(c.Radio.new("radio").label("radio").checked(this.radio === true).on_change(flip("radio")))
      .child(
        c.RadioGroup.new("group")
          .selected_index(this.group ?? 0)
          .on_change(flip("group"))
          .child(c.Radio.new("first").label("first"))
          .child(c.Radio.new("second").label("second")),
      );
  }),
  // 背后两个打开按钮和一个普通按钮；浮层里一个记录按钮和一个再开一层对话框的按钮。
  layers: view(function (m) {
    const c = m["gpui-component"];
    const { v_flex } = m["gpui-base"];
    const layer = (name) => () =>
      v_flex()
        .gap_2()
        .child(c.Button.new(`${name}-inside`).label(`${name} inside`).on_click((_e, cx) => this.note(cx, name)))
        .child(c.Button.new(`${name}-more`).label(`${name} more`).on_click(() => window.open_dialog(layer("nested"))));
    return v_flex()
      .gap_2()
      .child(c.Button.new("behind").label("behind").on_click((_e, cx) => this.record(cx, "behind")))
      .child(c.Button.new("open-dialog").label("open dialog").on_click(() => window.open_dialog(layer("dialog"))))
      .child(c.Button.new("open-sheet").label("open sheet").on_click(() => window.open_sheet(layer("sheet"))));
  }, note),
  // 按下不抢焦点的控件：输入框应一直留着焦点。
  keep_focus: view(function (m) {
    const c = m["gpui-component"];
    const { v_flex } = m["gpui-base"];
    if (!this.field) {
      this.field = c.InputState.new("field");
      this.field.on("blur", (_e, cx) => this.record(cx, "blur"));
    }
    return v_flex()
      .gap_2()
      .child(c.Input.new(this.field))
      .child(c.Button.new("bold").label("bold").on_click((_e, cx) => this.record(cx, "bold")))
      .child(c.Checkbox.new("check").label("check").on_change((_v, cx) => this.record(cx, "check")))
      .child(c.Radio.new("radio").label("radio").on_change((_v, cx) => this.record(cx, "radio")));
  }),
  // 列表框持焦点，当前选项随点击移动；`report` 读出无障碍树里指向的那个选项。
  active_descendant: view(function (m, cx) {
    const { div } = m["gpui-kit"];
    const { v_flex } = m["gpui-base"];
    this.handle ??= cx.focus_handle();
    this.current ??= 0;
    const option = (index) =>
      div()
        .id(`option-${index}`)
        .role("list_box_option")
        .accessibility_label(`option ${index}`)
        .when(this.current === index, (element) => element.aria_active_descendant(true))
        .on_click((_e, cx) => {
          this.current = index;
          cx.notify();
        })
        .child(`row ${index}`);
    return v_flex()
      .child(v_flex().track_focus(this.handle).role("list_box").child(option(0)).child(option(1)))
      .child(
        div()
          .id("report")
          .child("report")
          .on_click((_e, cx) => this.record(cx, `active:${activeDescendant()}`)),
      );
  }),
  // 手风琴触发器的点击冒泡到父级；禁用与加载中的按钮把按下和点击都吞掉。
  triggers: view(function (m) {
    const { div } = m["gpui-kit"];
    const c = m["gpui-component"];
    const base = m["gpui-base"];
    return div()
      .id("outer")
      .on_mouse_down("left", (_e, cx) => this.record(cx, "down"))
      .on_click((_e, cx) => this.record(cx, "outer"))
      .child(
        c.Accordion.new("accordion")
          .on_toggle((open, cx) => this.record(cx, `toggle:${open}`))
          .child(c.AccordionItem.new().title(div().child("section")).child("section body")),
      )
      .child(c.Button.new("disabled").label("disabled button").disabled(true))
      .child(c.Button.new("loading").label("loading button").loading(true))
      .child(base.Button.new("bare").disabled(true).child("bare button"))
      .child(div().child("plain"));
  }),
};

/** 浮层内容里的回调拿到的是浮层的 `cx`，经 `owner` 重绘打开它的视图。 */
function note() {
  this.note = (cx, entry) => {
    this.log.push(entry);
    cx.spawn((own) => own.notify(), { owner: this });
  };
}

/** `aria-activedescendant` 指向元素的无障碍名称。只有 web 目标有 DOM，画面在应用 iframe 的上层文档里。 */
function activeDescendant() {
  const find = (root) => {
    for (const element of root.querySelectorAll("*")) {
      if (element.hasAttribute("aria-activedescendant")) return element;
      const inner = element.shadowRoot && find(element.shadowRoot);
      if (inner) return inner;
    }
    return null;
  };
  const holder = find(globalThis.parent.document);
  const target = holder?.getRootNode().getElementById(holder.getAttribute("aria-activedescendant"));
  return target?.getAttribute("aria-label") ?? "none";
}
