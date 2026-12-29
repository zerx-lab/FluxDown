// 本组用例的脚本视图：与真实插件一样是纯 JS，只用模块导出。
function attempt(label, body) {
  try {
    body();
    return `${label}:ok`;
  } catch (error) {
    return `${label}:${error.message}`;
  }
}

const ROWS = () => [
  { label: "Mon", value: 42 },
  { label: "Tue", value: 58 },
  { label: "Wed", value: 36 },
  { label: "Thu", value: 71 },
  { label: "Fri", value: 64 },
];

const PATCH = [
  "diff --git a/src/queue.rs b/src/queue.rs",
  "--- a/src/queue.rs",
  "+++ b/src/queue.rs",
  "@@ -12,4 +12,5 @@ impl Queue {",
  " fn drain(&mut self) {",
  "-    self.flush(1);",
  "+    self.flush(2);",
  "+    self.report();",
  "     self.done = true;",
  " }",
  "",
].join("\n");

function errors(m) {
  const { View, div } = m["gpui-kit"];
  const c = m["gpui-component"];
  return class extends View {
    init() {
      const state = c.CarouselState(2);
      this.lines = [
        attempt("chart-child", () => c.BarChart.new(() => []).child("x")),
        attempt("chart-callback", () => c.PieChart.new([])),
        attempt("chart-margin", () => c.LineChart.new(() => []).tick_margin(0)),
        attempt("carousel-index", () => c.CarouselState(2, 2)),
        attempt("carousel-axis", () => c.CarouselState(2, 0, "diagonal")),
        attempt("carousel-child", () => c.Carousel.new("a", state).child(div())),
        attempt("carousel-selected", () => c.Carousel.new("a", state).selected("x")),
        attempt("diff-patch", () => c.DiffState("not a diff")),
        attempt("diff-hunk", () => c.DiffState("--- a/x\n+++ b/x\n@@ -1,2 +1 @@\n-a\n+b\n")),
        attempt("editor-language", () => c.EditorState("x", "go")),
        attempt("editor-tab", () => c.EditorState("x").set_tab_size(0)),
        attempt("editor-range", () => c.EditorState("x😀").set_selected_range({ start: 2, end: 3 })),
        attempt("settings-child", () => c.Settings.new("s").child(c.SettingGroup.new())),
        attempt("settings-page-style", () => c.Settings.new("s").child(c.SettingPage.new("p").p(4))),
        attempt("settings-width", () => c.Settings.new("s").sidebar_width(0)),
        attempt("question-shortcuts", () => c.Questionnaire.new("q").shortcuts("emoji")),
        attempt("question-choice", () => c.QuestionnaireChoice.new("", "x")),
        attempt("released", () => {
          const released = c.EditorState("x");
          released.release();
          released.value();
        }),
      ];
    }
    render() {
      return div().children(this.lines.map((line) => div().text_xs().child(line)));
    }
  };
}

function charts(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex, h_flex } = m["gpui-base"];
  const c = m["gpui-component"];
  const box = (label, chart) => v_flex().gap(4).child(div().text_xs().child(label)).child(chart.w(300).h(180));
  return class extends View {
    render() {
      return h_flex()
        .flex_wrap()
        .items_start()
        .gap(16)
        .p(16)
        .child(box("Bar", c.BarChart.new(ROWS).value_axis(true)))
        .child(box("Line", c.LineChart.new(ROWS).natural().dot()))
        .child(box("Area", c.AreaChart.new(ROWS).linear()))
        .child(box("Pie", c.PieChart.new(ROWS).inner_radius(36).pad_angle(0.02).labels(true)))
        .child(box("Radar", c.RadarChart.new(ROWS).dot()))
        .child(box("Broken", c.BarChart.new(() => [{ label: "a", value: "b" }])));
    }
  };
}

function carousel(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  const c = m["gpui-component"];
  return class extends View {
    init() {
      this.state = c.CarouselState(3);
      this.log = [];
    }
    render() {
      const slide = (n) => div().h(120).flex().items_center().justify_center().border(1).rounded(8).text_size(28).child(`slide ${n}`);
      return v_flex()
        .p(64)
        .gap(12)
        .w(480)
        .child(div().child(`changes=${this.log.join(",")}`))
        .child(
          c.Carousel.new("story", this.state)
            .on_change((index, cx) => {
              this.log.push(index);
              cx.notify();
            })
            .child(
              c.CarouselContent.new(this.state)
                .child(c.CarouselItem.new("a", 0, this.state).child(slide(1)))
                .child(c.CarouselItem.new("b", 1, this.state).child(slide(2)))
                .child(c.CarouselItem.new("c", 2, this.state).child(slide(3))),
            )
            .child(c.CarouselPrevious.new(this.state))
            .child(c.CarouselNext.new(this.state)),
        )
        .child(
          c.CarouselPagination.new()
            .child(c.CarouselPaginationItem.new("p1", 0, this.state).child("1"))
            .child(c.CarouselPaginationItem.new("p2", 1, this.state).child("2"))
            .child(c.CarouselPaginationItem.new("p3", 2, this.state).child("3")),
        );
    }
  };
}

function code(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex, h_flex } = m["gpui-base"];
  const c = m["gpui-component"];
  return class extends View {
    init() {
      this.editor = c.EditorState('fn main() {\n    println!("hello");\n}', "rust");
      this.generated = c.EditorState("// generated, do not edit", "rust");
      this.diff = c.DiffState(PATCH);
      this.split = c.DiffState(PATCH, "split");
      this.seen = "";
    }
    act(cx, body) {
      body();
      const range = this.editor.selected_range();
      this.seen = `${range.start}-${range.end}|${this.editor.value().split("\n")[0]}`;
      cx.notify();
    }
    render() {
      const button = (id, label, body) => c.Button.new(id).outline().label(label).on_click((_e, cx) => this.act(cx, body));
      return v_flex()
        .p(16)
        .gap(12)
        .w(640)
        .child(div().child(`state=${this.seen}`))
        .child(
          h_flex()
            .gap(8)
            .child(button("select", "Select", () => this.editor.set_selected_range({ start: 3, end: 7 })))
            .child(button("replace", "Replace", () => this.editor.replace("start")))
            .child(button("wrap", "No wrap", () => this.editor.set_soft_wrap(false)))
            .child(button("tab", "Tab 8", () => this.editor.set_tab_size(8, true)))
            .child(button("read", "Read", () => {})),
        )
        .child(c.Editor.new(this.editor).aria_label("Source editor").w_full().h(120))
        .child(c.Editor.new(this.generated).readonly(true).aria_label("Generated source").w_full().h(60))
        .child(c.Diff.new(this.diff).w_full().h(180))
        .child(c.Diff.new(this.split).hunk_separator("line_info").change_indicator("bars").w_full().h(180));
    }
  };
}

function settings(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  const c = m["gpui-component"];
  return class extends View {
    init() {
      this.compact = false;
    }
    render() {
      return v_flex()
        .p(16)
        .gap(8)
        .child(div().child(`compact=${this.compact}`))
        .child(
          v_flex()
            .w_full()
            .h(420)
            .child(
              c.Settings.new("story-settings")
                .sidebar_width(200)
                .child(
                  c.SettingPage.new("General")
                    .default_open(true)
                    .description("Basic preferences for this plugin.")
                    .child(
                      c.SettingGroup.new()
                        .title("Appearance")
                        .child(c.SettingItem.new("Theme").description("Choose the application color scheme.").content(c.Button.new("theme").outline().size("small").label("System")))
                        .child(
                          c.SettingItem.new("Compact layout")
                            .description("Reduce spacing in navigation and lists.")
                            .content(
                              c.Switch.new("compact")
                                .checked(this.compact)
                                .on_change((checked, cx) => {
                                  this.compact = checked;
                                  cx.notify();
                                }),
                            ),
                        ),
                    )
                    .child(
                      c.SettingGroup.new()
                        .title("Updates")
                        .child(c.SettingItem.new("Automatic updates").keywords(["release"]).content(c.Switch.new("updates").checked(true))),
                    ),
                )
                .child(
                  c.SettingPage.new("网络与代理 🌐 with a very long page name that must truncate").child(
                    c.SettingGroup.new().child(c.SettingItem.new("Proxy").layout("vertical").content(div().child("proxy-field"))),
                  ),
                ),
            ),
        );
    }
  };
}

function questionnaire(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  const c = m["gpui-component"];
  return class extends View {
    init() {
      this.input = c.InputState.new();
      this.typed = "";
      this.input.on("change", (event, cx) => {
        this.typed = event.value;
        cx.notify();
      });
    }
    render() {
      return v_flex()
        .p(16)
        .gap(8)
        .w(480)
        .child(div().child(`typed=${this.typed}`))
        .child(
          c.Questionnaire.new("q")
            .shortcuts("letters")
            .child(
              c.QuestionnaireItem.new("direction", "What should we prototype next?")
                .required(true)
                .description("Choose a direction or write your own.")
                .child(c.QuestionnaireChoice.new("delegation", "Delegation").description("Hand work to agents and keep an eye on it."))
                .child(c.QuestionnaireChoice.new("questions", "Question prompts"))
                .child(c.QuestionnaireInput.new(this.input, "Another direction")),
            )
            .child(
              c.QuestionnaireItem.new("tone", "What tone should the interface use?")
                .multiple(true)
                .child(c.QuestionnaireChoice.new("direct", "Direct"))
                .child(c.QuestionnaireChoice.new("warm", "Warm")),
            ),
        );
    }
  };
}

/** 截图用：同一页排开本组每个家族。 */
function gallery(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  const parts = [charts, carousel, code, settings, questionnaire].map((scenario) => scenario(m));
  return class extends View {
    init(props, cx) {
      this.parts = parts.map((Part) => cx.new(Part));
    }
    render(cx) {
      const colors = cx.theme().colors;
      return v_flex()
        .w_full()
        .gap(8)
        .bg(colors.background)
        .text_color(colors.foreground)
        .children(this.parts.map((part) => div().w_full().child(part)));
    }
  };
}

export const VIEWS = { errors, charts, carousel, code, settings, questionnaire, gallery };
