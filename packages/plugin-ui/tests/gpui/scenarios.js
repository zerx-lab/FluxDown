// 核心用例的脚本视图：与真实插件一样是纯 JS，只用脚本能拿到的模块导出。

function lifecycle(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  return class extends View {
    init(_props, cx) {
      this.log = [`init:${cx.phase()}`];
      this.count = 0;
    }
    attempt(label, body) {
      try {
        body();
        this.log.push(`${label}:ok`);
      } catch (error) {
        this.log.push(`${label}:${error.message}`);
      }
    }
    render(cx) {
      this.stale ??= cx;
      if (!this.checked) {
        this.checked = true;
        this.attempt("reuse", () => {
          const child = div();
          div().child(child);
          div().child(child);
        });
        this.attempt("notify", () => cx.notify());
        this.attempt("typo", () => div().items_centre());
        this.attempt("deep", () => {
          let node = div();
          for (let i = 0; i < 70; i++) node = div().child(node);
        });
      }
      return v_flex()
        .child(div().child(`count=${this.count}`))
        .children(this.log.map((line) => div().child(line)))
        .child(
          div()
            .id("outer")
            .on_click((_e, cx) => {
              this.log.push("outer");
              cx.notify();
            })
            .child(
              div()
                .id("add")
                .on_click((event, cx) => {
                  this.count += event.click_count;
                  cx.stop_propagation();
                  cx.notify();
                })
                .child("add"),
            )
            .child(div().id("bubble").on_click(() => this.log.push("bubble")).child("bubble")),
        )
        .child(
          div()
            .id("expired")
            .on_click((_e, cx) => {
              this.attempt("stale", () => this.stale.notify());
              cx.spawn(async (later) => {
                await later.sleep(10);
                this.log.push("slept");
                later.notify();
              });
              cx.notify();
            })
            .child("expired"),
        );
    }
  };
}

function lists(m) {
  const { View, div, uniform_list } = m["gpui-kit"];
  const { v_flex, v_virtual_list, VirtualListScrollHandle } = m["gpui-base"];
  return class extends View {
    init() {
      this.rendered = new Set();
      this.clicked = "none";
      this.handle = VirtualListScrollHandle.new();
    }
    render() {
      const row = ({ start, end }) => {
        const rows = [];
        for (let i = start; i < end; i++) {
          this.rendered.add(i);
          rows.push(div().h(24).child(`row ${i}`));
        }
        return rows;
      };
      const fixed = ({ start, end }) => Array.from({ length: end - start }, (_, i) => div().child(`fixed ${start + i}`));
      return v_flex()
        .size_full()
        .child(div().id("report").on_click((_e, cx) => cx.notify()).child(`rendered=${this.rendered.size}`))
        .child(`clicked=${this.clicked}`)
        .child(uniform_list("uniform", 5000, (i) => `u${i}`, row).h(120).track_scroll(this.handle))
        .child(
          v_virtual_list("virtual", 3, 30, (i) => `v${i}`, fixed)
            .h(120)
            .on_item_click((key, cx) => {
              this.clicked = key;
              cx.notify();
            }),
        );
    }
  };
}

function overlays(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  const { Button } = m["gpui-component"];
  return class extends View {
    init() {
      this.events = [];
      this.count = 0;
    }
    attempt(body) {
      try {
        body();
      } catch (error) {
        this.events.push(error.message);
      }
    }
    render() {
      const open = (label, body) =>
        Button.new(label)
          .label(label)
          .on_click((_e, cx) => {
            body();
            cx.notify();
          });
      if (!this.probed) {
        this.probed = true;
        this.attempt(() => window.push_toast({ title: "no" }));
      }
      return v_flex()
        .children(this.events.map((line) => div().child(line)))
        .child(
          open("dialog", () =>
            window.open_dialog(() =>
              v_flex()
                .child(`dialog count ${this.count}`)
                .child(open("bump", () => this.count++))
                .child(open("close", () => window.close_dialog())),
            ),
          ),
        )
        .child(open("toast", () => window.push_toast({ title: "Saved", description: "all good", level: "success", timeout: null, id: "a" })))
        .child(open("bad-toast", () => this.attempt(() => window.push_toast({ title: "x", colour: 1 }))))
        .child(open("sheet", () => window.open_sheet(() => div().child("sheet body"))));
    }
  };
}

function inputs(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  const { Input, InputState, Button, Spinner, Separator, Skeleton } = m["gpui-component"];
  const { fluxdown } = m;
  return class extends View {
    init() {
      this.log = [];
      this.state = InputState("type here");
      this.state.on("change", (_e, cx) => cx.notify());
      this.state.on("submit", (_e, cx) => {
        this.log.push(`submit ${this.state.value()}`);
        cx.notify();
      });
    }
    render() {
      return v_flex()
        .child(Input.new(this.state).aria_label("query"))
        .child(div().child(`value=${this.state.value()}`))
        .children(this.log.map((line) => div().child(line)))
        .child(Button.new("off").label("off").disabled(true).on_click(() => this.log.push("off-clicked")))
        .child(
          Button.new("nav")
            .label("nav")
            .on_click((_e, cx) => {
              try {
                fluxdown.navigate("nowhere");
              } catch (error) {
                this.log.push(error.message);
              }
              this.log.push(`closed=${fluxdown.close()}`);
              cx.notify();
            }),
        )
        .child(Spinner.new().size("small"))
        .child(Separator.new().label("or"))
        .child(Skeleton.new().w(80));
    }
  };
}

export const SCENARIOS = { lifecycle, lists, overlays, inputs };
