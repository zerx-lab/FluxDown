// 运行时语义用例的脚本视图：宿主调用边界（spawn / cx.new / set_props / release）、
// 渲染后回调里的 cx、虚拟行点击、对话框栈深、Combobox 搜索框与输入框光标。

/** 各视图共用：记录行与可点的文字块。 */
function kit(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  const press = (label, handler) => div().id(label).h(24).on_click(handler).child(label);
  return { View, div, v_flex, press, component: m["gpui-component"] };
}

function spawn(m) {
  const { View, v_flex, press } = kit(m);
  return class extends View {
    init(_props, cx) {
      this.log = [];
      this.busy = false;
      cx.spawn(async () => {
        this.items = ["a"];
      });
    }
    confirm(closeFirst, tag) {
      window.open_dialog(() =>
        press(`ok-${tag}`, (_e, cx) => {
          const run = () =>
            cx.spawn(async () => {
              this.log.push(`invoke:${tag}`);
            });
          if (closeFirst) window.close_dialog();
          run();
          if (!closeFirst) window.close_dialog();
        }),
      );
    }
    render() {
      return v_flex()
        .child(`items=${this.items.length}`)
        .child(`busy=${this.busy}`)
        .child(`log=${this.log.join(",")}`)
        .child(press("show", (_e, cx) => cx.notify()))
        .child(
          press("go", (_e, cx) => {
            cx.notify();
            const pending = cx.spawn(async () => {
              this.busy = true;
              this.log.push("body");
              await new Promise(() => {});
            });
            const plain = cx.spawn(() => {});
            this.log.push(`after:${pending.is_done()}:${plain.is_done()}`);
          }),
        )
        .child(press("close-first", () => this.confirm(true, "close-first")))
        .child(press("spawn-first", () => this.confirm(false, "spawn-first")));
    }
  };
}

function order(m) {
  const { View, v_flex } = kit(m);
  const inits = [];
  class Leaf extends View {
    init(props) {
      inits.push(`leaf:${props.parent.ready}`);
    }
    render() {
      return v_flex().child("leaf");
    }
  }
  class Child extends View {
    init(props, cx) {
      inits.push(`child${props.id}:${props.store.items.length}`);
      this.leaf = cx.new(Leaf, { parent: this });
      this.ready = `child${props.id}`;
    }
    render() {
      return v_flex().child(this.leaf);
    }
  }
  return class extends View {
    init(_props, cx) {
      this.first = cx.new(Child, { id: 1, store: this });
      this.second = cx.new(Child, { id: 2, store: this });
      this.items = [1, 2];
      inits.push("root");
    }
    render() {
      return v_flex().child(`order=${inits.join(",")}`).child(this.first).child(this.second);
    }
  };
}

function entities(m) {
  const { View, v_flex, press } = kit(m);
  class Child extends View {
    init(props) {
      if (props.fail) throw new Error("boom");
      this.v = props.v;
      this.log = props.log;
      this.log.push(`init:${props.v}`);
    }
    update(props) {
      if (props.bad) {
        this.v = -1;
        this.extra = true;
        throw new Error("bad");
      }
      this.v = props.v;
      this.log.push(`update:${props.v}`);
    }
    render() {
      return v_flex().child(`v=${this.v}:${"extra" in this}`);
    }
  }
  class Reader extends View {
    init(props) {
      this.seen = props.store.value;
    }
    render() {
      return v_flex().child(`seen=${this.seen}`);
    }
  }
  return class extends View {
    init(_props, cx) {
      this.log = [];
      this.first = cx.new(Child, { v: 1, log: this.log });
    }
    attempt(body) {
      try {
        body();
      } catch (error) {
        this.log.push(error.message);
      }
    }
    render(cx) {
      if (!this.probed) {
        this.probed = true;
        this.attempt(() => cx.new(Child, {}));
      }
      const root = v_flex().child(`log=${this.log.join("|")}`);
      root
        .child(press("show", (_e, cx) => cx.notify()))
        .child(
          press("make", (_e, cx) => {
            this.made = cx.new(Child, { v: 5, log: this.log });
            this.log.push("after-new");
            this.made.set_props({ v: 6 });
            cx.notify();
          }),
        )
        .child(
          press("bad", (_e, cx) => {
            this.first.set_props({ bad: true });
            this.log.push("after-bad");
            cx.notify();
          }),
        )
        .child(
          press("async", (_e, cx) => {
            cx.spawn(async (later) => {
              await later.sleep(1);
              this.late = later.new(Reader, { store: this });
              this.value = "ready";
              later.notify();
            });
          }),
        )
        .child(
          press("fail", (_e, cx) => {
            this.broken = cx.new(Child, { fail: true, log: this.log });
            this.queued = cx.new(Child, { v: 7, log: this.log });
            this.log.push("after-fail");
            cx.notify();
          }),
        )
        .child(
          press("probe", (_e, cx) => {
            this.attempt(() => this.broken.set_props({}));
            this.attempt(() => this.queued.set_props({}));
            cx.notify();
          }),
        )
        .child(
          press("release", (_e, cx) => {
            this.first.set_props({ v: 9 });
            this.log.push(`release:${this.first.release()}:${this.first.release()}`);
            this.attempt(() => this.first.set_props({ v: 10 }));
            this.attempt(() => cx.notify(this.first));
            this.dropped = true;
            cx.notify();
          }),
        )
        .child(
          press("remount", (_e, cx) => {
            this.dropped = false;
            cx.notify();
          }),
        );
      if (!this.dropped) root.child(this.first);
      if (this.made) root.child(this.made);
      if (this.late) root.child(this.late);
      return root;
    }
  };
}

function callbacks(m) {
  const { View, div, v_flex, component } = kit(m);
  const { uniform_list, list } = m["gpui-kit"];
  const { v_virtual_list } = m["gpui-base"];
  return class extends View {
    render(cx) {
      const row = (label) => div().h(20).text_color(cx.theme().colors.foreground).child(label);
      const range = (prefix) => ({ start, end }) => Array.from({ length: end - start }, (_, i) => row(`${prefix} ${start + i}`));
      return v_flex()
        .child(uniform_list("uniform", 1, (i) => `${cx.theme().appearance}${i}`, range("uniform")).h(30))
        .child(list("list", 1, (i) => `l${i}`, (i) => row(`list ${i}`)).h(30))
        .child(v_virtual_list("virtual", 1, 20, (i) => `v${i}`, range("virtual")).h(30))
        .child(
          component.Select.new(
            "select",
            (inner) => [{ id: "a", label: `Alpha ${cx.theme().appearance} ${inner.theme().appearance}` }],
            (option, inner) => row(`row ${option.label} ${inner.theme().appearance}`),
            () => {},
          ),
        );
    }
  };
}

function clicks(m) {
  const { View, div, v_flex } = kit(m);
  const { uniform_list } = m["gpui-kit"];
  return class extends View {
    init() {
      this.log = [];
    }
    render() {
      const note = (entry) => (_e, cx) => {
        this.log.push(entry);
        cx.notify();
      };
      const line = (id) => div().id(id).h(20).child(id);
      const row = () => [
        div()
          .h(80)
          .child(line("fav").on_click(note("fav")))
          .child(
            line("stop").on_click((_e, cx) => {
              this.log.push("stop");
              cx.stop_propagation();
              cx.notify();
            }),
          )
          .child(line("menu").on_mouse_down("right", note("inner")))
          .child(line("plain")),
      ];
      return v_flex()
        .child(div().h(40).overflow_hidden().child(`log=${this.log.join(",")}`))
        .child(
          div()
            .id("clear")
            .h(24)
            .on_click((_e, cx) => {
              this.log = [];
              cx.notify();
            })
            .child("clear"),
        )
        .child(
          div()
            .on_click(note("outer"))
            .child(
              uniform_list("rows", 1, (i) => `k${i}`, row)
                .h(90)
                .on_item_click((key, cx) => {
                  this.log.push(`item:${key}`);
                  cx.notify();
                })
                .on_item_secondary_click((key, event, cx) => {
                  this.log.push(`secondary:${key}:${Math.floor(event.local_position.y / 20)}:${Math.round(event.bounds.height)}`);
                  cx.notify();
                }),
            ),
        );
    }
  };
}

function depth(m) {
  const { View, div, v_flex, press } = kit(m);
  return class extends View {
    init() {
      this.depths = [];
    }
    render() {
      return v_flex()
        .child(`depths=${this.depths.join(",")}`)
        .child(
          press("go", (_e, cx) => {
            window.push_toast({ title: "x" });
            this.depths.push(window.open_dialog(() => div().child("d1")));
            this.depths.push(window.open_dialog(() => div().child("d2")));
            this.depths.push(window.close_all_dialogs());
            this.depths.push(window.open_dialog(() => div().child("d3")));
            window.close_dialog();
            cx.notify();
          }),
        );
    }
  };
}

function combobox(m) {
  const { View, v_flex, component } = kit(m);
  const rows = () => [
    { id: "a", label: "Alpha" },
    { id: "b", label: "Beta" },
  ];
  const make = (id) => component.Combobox.new(id, rows, () => {}, () => {}).placeholder(id);
  return class extends View {
    render() {
      return v_flex().child(make("searching")).child(make("fixed").searchable(false));
    }
  };
}

function caret(m) {
  const { View, v_flex, component } = kit(m);
  const { Input, InputState } = component;
  return class extends View {
    init() {
      this.state = InputState("first", "hello");
      this.other = InputState("second", "world");
      this.other.set_selected_range({ start: 0, end: 0 });
      this.focused = 0;
      this.other.on("focus", (_e, cx) => {
        this.focused++;
        cx.notify();
      });
      this.state.on("change", (_e, cx) => {
        const value = this.state.value();
        if (value === "hello!") this.state.set_selected_range({ start: 0, end: 0 });
        if (value === "xhello!") {
          this.state.set_selected_range({ start: 0, end: 6 });
          this.state.replace("AB");
        }
        if (value === "ABy!") this.other.focus();
        cx.notify();
      });
      this.other.on("change", (_e, cx) => cx.notify());
    }
    render() {
      return v_flex()
        .child(Input.new(this.state).aria_label("first"))
        .child(Input.new(this.other).aria_label("second"))
        .child(`value=${this.state.value()}`)
        .child(`other=${this.other.value()}`)
        .child(`focused=${this.focused}`);
    }
  };
}

/** 滚动位置在句柄里：隐藏再显示不回到开头，卸载期间仍可读写。 */
function scroll(m) {
  const { View, div, v_flex, press, component } = kit(m);
  const { v_virtual_list, VirtualListScrollHandle } = m["gpui-base"];
  const { Scroll, ScrollbarHandle } = component;
  return class extends View {
    init() {
      this.list = VirtualListScrollHandle.new();
      this.list.scroll_to_item(40);
      this.area = ScrollbarHandle.new();
      this.shown = true;
      this.count = 200;
      this.offset = "";
      this.hit = 0;
    }
    render() {
      const run = (label, body) =>
        press(label, (_e, cx) => {
          body();
          cx.notify();
        });
      const rows = ({ start, end }) => Array.from({ length: end - start }, (_, i) => div().h(20).child(`row ${start + i}`));
      const cells = Array.from({ length: 40 }, (_, i) =>
        div()
          .id(`cell${i}`)
          .h(20)
          .child(`cell ${i}`)
          // 点按的窗口纵坐标随滚动位置变,用它读 `Scroll` 滚到了哪里。
          .on_click((e, cx) => {
            this.hit = Math.round(e.position.y);
            cx.notify();
          }),
      );
      const panels = this.shown
        ? [
            v_virtual_list("rows", this.count, 20, (i) => `k${i}`, rows).h(100).track_scroll(this.list),
            div().h(100).child(Scroll.new(this.area).children(cells)),
          ]
        : [];
      return v_flex()
        .child(run("toggle", () => (this.shown = !this.shown)))
        .child(run("clear", () => (this.hit = 0)))
        .child(run("read", () => (this.offset = String(this.list.offset().y))))
        .child(run("to30", () => this.list.scroll_to_item(30)))
        .child(run("to50", () => this.list.scroll_to_item(50)))
        .child(run("to10", () => this.list.scroll_to_item(10)))
        .child(run("bottom", () => this.list.scroll_to_bottom()))
        .child(
          run("grow", () => {
            this.count += 50;
            this.list.scroll_to_bottom();
          }),
        )
        .child(`offset=${this.offset}`)
        .child(`hit=${this.hit}`)
        .children(panels);
    }
  };
}

/** 一排按钮比窗口宽；段落能折行，不该撑宽。 */
function wide(m) {
  const { View, div, v_flex } = kit(m);
  const { h_flex } = m["gpui-base"];
  const { Button } = m["gpui-component"];
  return class extends View {
    render() {
      const row = h_flex();
      for (let i = 0; i < 8; i++) row.child(Button.new(`b${i}`).label(`Button number ${i}`));
      return v_flex().child(row).child(div().child("words ".repeat(200)));
    }
  };
}

function narrow(m) {
  const { View, div, v_flex } = kit(m);
  return class extends View {
    render() {
      return v_flex().child(div().child("words ".repeat(200)));
    }
  };
}

export const VIEWS = { spawn, order, entities, callbacks, clicks, depth, combobox, caret, scroll, wide, narrow };
