// data 组脚本视图：与真实插件一样是纯 JS，只用脚本能拿到的模块导出。事件与参数都画成文字供断言。

function coverage(m, members) {
  const { View, div } = m["gpui-kit"];
  const base = m["gpui-base"];
  const ui = m["gpui-component"];
  return class extends View {
    init() {
      const missing = [];
      const need = (label, object, names) => {
        for (const name of names) if (!object || object[name] === undefined) missing.push(`${label}.${name}`);
      };
      const refuses = (label, element, names) => {
        for (const name of names) {
          try {
            element[name]();
            missing.push(`${label}.${name}:not-refused`);
          } catch (error) {
            if (!/does not declare|does not implement|does not accept/.test(error.message)) missing.push(`${label}.${name}:${error.message}`);
          }
        }
      };
      for (const [name, statics] of Object.entries(members.componentStatics)) need(`component.${name}`, ui[name], statics);
      for (const [name, statics] of Object.entries(members.baseStatics)) need(`base.${name}`, base[name], statics);
      need("base", base, members.baseExports);
      const table = ui.DataTableState.new(["a"]);
      const handle = ui.ScrollbarHandle.new();
      const grid = ui.GridLayoutState.new();
      const states = { DataTableState: table, ScrollbarHandle: handle, GridLayoutState: grid };
      for (const [name, methods] of Object.entries(members.componentStates)) need(name, states[name], methods);
      const dock = base.DockArea.new("coverage");
      need("DockArea", dock, members.dockArea);
      need("DockAreaElement", base.dock_area(dock), members.dockElement);
      const make = {
        DataTable: () => ui.DataTable.new(table, () => [], () => div()),
        Tree: () => ui.Tree.new("tree"),
        TreeItem: () => ui.TreeItem.new("id", "label"),
        Resizable: () => ui.Resizable.new("group"),
        Scroll: () => ui.Scroll.new(handle),
        Scrollbar: () => ui.Scrollbar.new("bar", handle),
        GridLayout: () => ui.GridLayout.new("grid", grid),
        GridItem: () => ui.GridItem.new("item"),
        GridDragHandle: () => ui.GridDragHandle.new(grid, "item"),
      };
      for (const [name, spec] of Object.entries(members.elements)) {
        const element = (make[name] ?? (() => ui[name].new()))();
        need(`${name}Element`, element, spec.methods);
        refuses(`${name}Element`, element, spec.refused);
      }
      this.missing = missing;
    }
    render() {
      return div().child(`coverage:${this.missing.length}`).children(this.missing.map((id) => `missing:${id}`));
    }
  };
}

function attempts(log, list) {
  for (const [label, body] of list) {
    try {
      body();
      log.push(`${label}:ok`);
    } catch (error) {
      log.push(`${label}:${error.message}`);
    }
  }
}

function tables(m) {
  const { View, div } = m["gpui-kit"];
  const base = m["gpui-base"];
  const { Table, TableHeader, TableBody, TableFooter, TableRow, TableHead, TableCell, TableCaption } = m["gpui-component"];
  return class extends View {
    init() {
      this.log = [];
      attempts(this.log, [
        ["child", () => Table.new().child(div())],
        ["row", () => TableRow.new().child(TableRow.new())],
        ["span", () => TableCell.new().col_span(0)],
        ["size", () => Table.new().size("huge")],
        ["index", () => base.TableRow.new("r", 0)],
      ]);
    }
    render() {
      return div()
        .flex()
        .flex_col()
        .gap(16)
        .p(16)
        .child(
          Table.new()
            .accessibility_label("发票")
            .child(
              TableHeader.new().child(
                TableRow.new().child(TableHead.new().child("文件名")).child(TableHead.new().text_right().child("大小")),
              ),
            )
            .child(
              TableBody.new()
                .child(
                  TableRow.new()
                    .child(TableCell.new().child("一个很长很长很长很长很长很长很长很长的中文文件名 🚀 final-final-v2.tar.zst"))
                    .child(TableCell.new().text_right().child("4.2 GB")),
                )
                .child(TableRow.new().child(TableCell.new().child("report.pdf")).child(TableCell.new().text_right().child("180 KB"))),
            )
            .child(TableFooter.new().child(TableRow.new().child(TableCell.new().col_span(2).child("合计 2 个文件"))))
            .child(TableCaption.new().child("最近下载")),
        )
        .child(
          base.Table.new("plain")
            .row_count(1)
            .column_count(2)
            .accessibility_label("plain")
            .child(
              base.TableBody.new("b").child(
                base.TableRow.new("r", 1)
                  .flex()
                  .gap(8)
                  .child(base.TableCell.new("c1", 1).child("base-a"))
                  .child(base.TableCell.new("c2", 2).child("base-b")),
              ),
            ),
        )
        .children(this.log.map((line) => div().child(line)));
    }
  };
}

function datatable(m) {
  const { View, div } = m["gpui-kit"];
  const { DataTable, DataTableState } = m["gpui-component"];
  const rows = Array.from({ length: 10000 }, (_, i) => ({ name: `file-${i}.bin`, size: `${i} MB`, state: i % 3 ? "done" : "queued" }));
  return class extends View {
    init() {
      this.state = DataTableState.new(["name", "size", "state"]);
      this.built = new Set();
      this.log = [];
      attempts(this.log, [
        ["duplicate", () => DataTableState.new(["a", "a"])],
        ["columns", () => DataTableState.new("a")],
        ["bool", () => DataTable.new(this.state, () => [], () => div()).stripe()],
      ]);
    }
    render() {
      return div()
        .flex()
        .flex_col()
        .size_full()
        .p(16)
        .gap(8)
        .children(this.log.map((line) => div().child(line)))
        .child(
          div()
            .id("count")
            .on_click((_e, cx) => cx.notify())
            .child(`built=${this.built.size}`),
        )
        .child(
          div()
            .h(360)
            .flex()
            .flex_col()
            .child(
              DataTable.new(
                this.state,
                () => rows,
                (row, column) => {
                  this.built.add(row.name);
                  return div().child(row[column]);
                },
              )
                .accessibility_label("下载列表")
                .stripe(true)
                .cell_selectable(false),
            ),
        );
    }
  };
}

function tree(m) {
  const { View, div } = m["gpui-kit"];
  const { Tree, TreeItem } = m["gpui-component"];
  return class extends View {
    init() {
      this.log = [];
      attempts(this.log, [
        ["empty", () => TreeItem.new("", "x")],
        ["child", () => Tree.new("t").child(div())],
        ["style", () => Tree.new("t").disabled(true)],
      ]);
    }
    render() {
      return div()
        .flex()
        .flex_col()
        .p(16)
        .gap(8)
        .children(this.log.map((line) => div().child(line)))
        .child(
          div()
            .h(320)
            .w(280)
            .flex()
            .flex_col()
            .border(1)
            .child(
              Tree.new("files")
                .child(
                  TreeItem.new("src", "src")
                    .expanded(true)
                    .child(TreeItem.new("main", "main.rs"))
                    .child(TreeItem.new("lib", "很长的库文件名称很长的库文件名称很长的库文件名称.rs")),
                )
                .child(TreeItem.new("docs", "docs").child(TreeItem.new("readme", "README.md")))
                .child(TreeItem.new("lock", "Cargo.lock").disabled(true)),
            ),
        );
    }
  };
}

function layout(m) {
  const { View, div } = m["gpui-kit"];
  const base = m["gpui-base"];
  const ui = m["gpui-component"];
  return class extends View {
    init() {
      this.handle = ui.ScrollbarHandle.new();
      this.grid = ui.GridLayoutState.new(4, "vertical");
      this.log = [];
      this.events = [];
      attempts(this.log, [
        ["panel", () => ui.Resizable.new("x").child(div())],
        ["range", () => base.resizable_panel().size_range(200, 100)],
        ["panel-size", () => ui.ResizablePanel.new().size(0)],
        ["axis", () => ui.Scroll.new(this.handle).scroll_axis("z")],
        ["grid-span", () => ui.GridItem.new("a").col_span(0)],
        ["handle", () => ui.Scroll.new({})],
      ]);
    }
    render(cx) {
      const item = (id, col) =>
        ui.GridItem.new(id)
          .col(col)
          .col_span(2)
          .row_span(2)
          .child(div().size_full().border(1).p(8).child(`card ${id}`));
      return div()
        .flex()
        .flex_col()
        .p(16)
        .gap(8)
        .child(div().flex().flex_wrap().gap(8).children(this.log.map((line) => div().text_size(11).child(line))))
        .child(div().id("events").child(`events=${this.events.join("|")}`))
        .child(
          div()
            .h(120)
            .w_full()
            .border(1)
            .child(
              base
                .h_resizable("split")
                .on_resize((sizes, cx) => {
                  this.events.push(`resize:${sizes.length}:${sizes[0] > 200}`);
                  cx.notify();
                })
                .child(base.resizable_panel().size(200).size_range(120, 400).child(div().p(8).child("left pane")))
                .child(div().p(8).child("right pane")),
            ),
        )
        .child(
          div()
            .h(100)
            .w_full()
            .border(1)
            .child(
              ui.Resizable.new("vertical")
                .axis("vertical")
                .child(ui.ResizablePanel.new().size(120).child(div().px(8).child("top pane")))
                .child(ui.ResizablePanel.new().visible(false).child("hidden pane"))
                .child(ui.ResizablePanel.new().child(div().px(8).child("bottom pane"))),
            ),
        )
        .child(
          div()
            .flex()
            .gap(8)
            .child(
              div()
                .relative()
                .h(96)
                .w(220)
                .border(1)
                .flex()
                .flex_col()
                .child(ui.Scroll.new(this.handle).children(Array.from({ length: 20 }, (_, i) => div().child(`scroll row ${i}`))))
                .child(ui.Scrollbar.new("bar", this.handle).mode("always")),
            )
            .child(
              div()
                .relative()
                .h(96)
                .w(220)
                .border(1)
                .flex()
                .flex_col()
                .child(
                  div()
                    .id("named")
                    .size_full()
                    .overflow_y_scroll()
                    .children(Array.from({ length: 20 }, (_, i) => div().child(`named row ${i}`))),
                )
                .child(base.Scrollbar.vertical("named").mode("always").absolute().inset_0()),
            ),
        )
        .child(
          ui.GridLayout.new("board", this.grid)
            .row_height(2)
            .gap(8)
            .on_change((layout, cx) => {
              this.events.push(`change:${layout.map((a) => a.join(",")).join(";")}`);
              cx.notify();
            })
            .on_select((id, cx) => {
              this.events.push(`select:${id}`);
              cx.notify();
            })
            .child(item("a", 0))
            .child(item("b", 2))
            .child(
              ui.GridItem.new("c")
                .row(2)
                .col_span(4)
                .drag_handle_only(true)
                .child(
                  div()
                    .flex()
                    .gap(8)
                    .child(ui.GridDragHandle.new(this.grid, "c").child("⋮⋮"))
                    .child("card c"),
                ),
            ),
        );
    }
  };
}

function dock(m) {
  const { View, div } = m["gpui-kit"];
  const { DockArea, dock_area, dock_content, h_flex, v_flex } = m["gpui-base"];
  class Panel extends View {
    init(props) {
      this.title = props?.title ?? "restored";
    }
    serialize() {
      return { title: this.title };
    }
    deserialize(data) {
      this.title = data.title;
    }
    render() {
      return div().p(8).child(`body of ${this.title}`);
    }
  }
  const short = (name) => name.slice(name.lastIndexOf("/") + 1);
  return class extends View {
    init(_props, cx) {
      this.log = [];
      this.changes = 0;
      DockArea.register_panel("files", Panel);
      DockArea.register_panel("main", Panel);
      DockArea.register_panel("app", Panel);
      this.dock = DockArea.new("test", { version: 3 });
      this.dock.add_panel(cx.new(Panel, { title: "files" }), { name: "files", placement: "left", size: 180 });
      this.dock.add_panel(cx.new(Panel, { title: "main" }), { name: "main" });
      this.dock.add_panel(cx.new(Panel, { title: "app" }), { name: "app" });
      this.dock.on("layout_changed", (context) => {
        this.changes += 1;
        context.notify();
      });
      attempts(this.log, [
        ["event", () => this.dock.on("other", () => {})],
        ["name", () => this.dock.add_panel(cx.new(Panel, {}), {})],
        ["view", () => this.dock.add_panel(div(), { name: "x" })],
        ["placement", () => this.dock.toggle_dock("middle")],
      ]);
    }
    act(label, body) {
      return div()
        .id(label)
        .px(8)
        .border(1)
        .on_click((_e, cx) => {
          body();
          cx.notify();
        })
        .child(label);
    }
    render(cx) {
      const tab = (group, panel, cx) =>
        h_flex()
          .id(`tab-${short(panel.name)}`)
          .h(28)
          .px(8)
          .gap(6)
          .items_center()
          .bg(panel.active ? cx.theme().colors.background : cx.theme().colors.secondary)
          .select_tab(group, panel.index)
          .drag_tab(group, panel.index)
          .drop_tab(group, panel.index)
          .child(short(panel.name))
          .child(div().id(`close-${short(panel.name)}`).close_panel(group, panel.id).child("×"));
      return v_flex()
        .size_full()
        .p(8)
        .gap(4)
        .child(div().flex().flex_wrap().gap(8).children(this.log.map((line) => div().text_size(11).child(line))))
        .child(div().child(`changes=${this.changes} left=${this.dock.dock_size("left")} open=${this.dock.is_dock_open("left")}`))
        .child(div().id("layout").child(`layout=${this.dump ?? ""}`))
        .child(
          h_flex()
            .gap(4)
            .child(this.act("dump", () => (this.saved = this.dock.dump())))
            .child(this.act("show", () => (this.dump = JSON.stringify(this.dock.dump()))))
            .child(this.act("panels", () => (this.dump = this.dock.panels().map((p) => `${short(p.name)}@${p.placement}:${p.node}`).join(" "))))
            .child(this.act("load", () => this.dock.load(this.saved)))
            .child(this.act("toggle", () => this.dock.toggle_dock("left")))
            .child(this.act("lock", () => this.dock.set_locked(!this.dock.is_locked()))),
        )
        .child(
          dock_area(this.dock)
            .h(360)
            .w_full()
            .border(1)
            .tab_bar((group, cx) =>
              h_flex()
                .id(`bar-${group.tabs.map((t) => short(t.name)).join("-")}`)
                .h(28)
                .w_full()
                .drop_tab(group)
                .children(group.tabs.filter((t) => t.visible).map((t) => tab(group, t, cx)))
                .child(div().id(`zoom-${short(group.tabs[0]?.name ?? "")}`).px(8).toggle_zoom(group).child(group.zoomed ? "restore" : "zoom")),
            )
            .empty_group(() => div().p(8).child("nothing open"))
            .drop_indicator((drop) =>
              div().absolute().left(drop.to.x).top(drop.to.y).w(drop.to.width).h(drop.to.height).bg("#3b82f644"),
            )
            .dock((region) =>
              v_flex()
                .size_full()
                .relative()
                .child(div().h(24).px(8).toggle_dock(region).child("EXPLORER"))
                .child(dock_content().flex_1())
                .child(div().id("resize").absolute().top(0).right(0).h_full().w(6).resize_dock(region)),
            ),
        );
    }
  };
}

function gallery(m) {
  const { View, div } = m["gpui-kit"];
  const base = m["gpui-base"];
  const ui = m["gpui-component"];
  class Panel extends View {
    init(props) {
      this.title = props?.title;
    }
    render(cx) {
      return div().p(8).text_size(12).text_color(cx.theme().colors.muted_foreground).child(`${this.title} 面板内容`);
    }
  }
  const short = (name) => name.slice(name.lastIndexOf("/") + 1);
  const rows = Array.from({ length: 10000 }, (_, i) => ({
    name: i % 2 ? `资料-很长很长很长很长的文件名称-${i} 🚀.tar.zst` : `file-${i}.bin`,
    size: `${(i * 37) % 900} MB`,
    state: i % 3 ? "完成" : "排队中",
  }));
  return class extends View {
    init(_props, cx) {
      this.state = ui.DataTableState.new(["name", "size", "state"]);
      this.scroll = ui.ScrollbarHandle.new();
      this.grid = ui.GridLayoutState.new(4);
      this.dock = base.DockArea.new("gallery");
      this.dock.add_panel(cx.new(Panel, { title: "资源" }), { name: "资源", placement: "left", size: 150 });
      this.dock.add_panel(cx.new(Panel, { title: "main.js" }), { name: "main.js" });
      this.dock.add_panel(cx.new(Panel, { title: "app.js" }), { name: "app.js" });
    }
    render(cx) {
      const colors = cx.theme().colors;
      const box = () => div().border(1).border_color(colors.border).rounded(6).overflow_hidden().flex().flex_col();
      return div()
        .size_full()
        .flex()
        .flex_col()
        .gap(12)
        .p(12)
        .bg(colors.background)
        .child(
          div()
            .flex()
            .gap(12)
            .child(
              box()
                .flex_1()
                .child(
                  ui.Table.new()
                    .child(
                      ui.TableHeader.new().child(
                        ui.TableRow.new().child(ui.TableHead.new().child("成员")).child(ui.TableHead.new().text_right().child("角色")),
                      ),
                    )
                    .child(
                      ui.TableBody.new()
                        .child(ui.TableRow.new().child(ui.TableCell.new().child("Ada Lovelace")).child(ui.TableCell.new().text_right().child("Owner")))
                        .child(ui.TableRow.new().child(ui.TableCell.new().child("名字很长很长很长很长很长很长的协作者 🚀")).child(ui.TableCell.new().text_right().child("Maintainer"))),
                    )
                    .child(ui.TableFooter.new().child(ui.TableRow.new().child(ui.TableCell.new().col_span(2).child("共 2 人"))))
                    .child(ui.TableCaption.new().child("当前项目成员")),
                ),
            )
            .child(
              box()
                .w(220)
                .h(170)
                .child(
                  ui.Tree.new("gallery-tree")
                    .child(
                      ui.TreeItem.new("src", "src")
                        .expanded(true)
                        .child(ui.TreeItem.new("main", "main.rs"))
                        .child(ui.TreeItem.new("long", "很长的库文件名称很长的库文件名称很长的库文件名称.rs")),
                    )
                    .child(ui.TreeItem.new("docs", "docs").child(ui.TreeItem.new("readme", "README.md")))
                    .child(ui.TreeItem.new("lock", "Cargo.lock").disabled(true)),
                ),
            ),
        )
        .child(box().h(150).child(ui.DataTable.new(this.state, () => rows, (row, column) => div().child(row[column])).stripe(true)))
        .child(
          div()
            .flex()
            .gap(12)
            .h(110)
            .child(
              box()
                .flex_1()
                .child(
                  base
                    .h_resizable("gallery-split")
                    .child(base.resizable_panel().size(140).child(div().p(8).child("项目")))
                    .child(div().p(8).child("拖动分隔线调整宽度")),
                ),
            )
            .child(
              box()
                .relative()
                .w(220)
                .child(ui.Scroll.new(this.scroll).children(Array.from({ length: 20 }, (_, i) => div().px(8).child(`滚动行 ${i + 1}`))))
                .child(ui.Scrollbar.new("gallery-bar", this.scroll).mode("always")),
            ),
        )
        .child(
          ui.GridLayout.new("gallery-grid", this.grid)
            .row_height(2)
            .gap(8)
            .child(ui.GridItem.new("revenue").col_span(2).row_span(2).child(box().size_full().p(8).child("营收 $48,210")))
            .child(ui.GridItem.new("orders").col(2).col_span(2).row_span(2).locked(true).child(box().size_full().p(8).child("订单(锁定)"))),
        )
        .child(
          box().h(150).child(
            base
              .dock_area(this.dock)
              .tab_bar((group, cx) =>
                base
                  .h_flex()
                  .h(28)
                  .w_full()
                  .flex_none()
                  .border_b(1)
                  .border_color(cx.theme().colors.border)
                  .drop_tab(group)
                  .children(
                    group.tabs.map((panel) =>
                      base
                        .h_flex()
                        .id(`gallery-tab-${short(panel.name)}`)
                        .px(10)
                        .h(28)
                        .items_center()
                        .text_size(12)
                        .bg(panel.active ? cx.theme().colors.background : cx.theme().colors.secondary)
                        .text_color(panel.active ? cx.theme().colors.foreground : cx.theme().colors.muted_foreground)
                        .select_tab(group, panel.index)
                        .drag_tab(group, panel.index)
                        .child(short(panel.name)),
                    ),
                  ),
              ),
          ),
        );
    }
  };
}

/** 点按后执行 `body` 再 `cx.notify()` 的按钮。 */
function button(div, id, body) {
  return div()
    .id(id)
    .px(8)
    .border(1)
    .on_click((_e, cx) => {
      body(cx);
      cx.notify();
    })
    .child(id);
}

/** 脚本原地改数组与对象后 `cx.notify()`：原生每次渲染重新取快照。 */
function snapshot(m) {
  const { View, div } = m["gpui-kit"];
  const { DataTable, DataTableState, List, Select, BarChart } = m["gpui-component"];
  return class extends View {
    init() {
      this.table = DataTableState.new(["name"]);
      this.rows = [{ id: "a", name: "alpha" }];
      this.options = [{ id: "a", label: "a", note: "first" }];
    }
    render(cx) {
      // 元素回调在渲染之后才执行，外层的 `cx` 在里面仍可用。
      const text = (value) => div().text_color(cx.theme().colors.foreground).child(value);
      const current = () => (cx.theme(), this.rows);
      return div()
        .flex()
        .flex_col()
        .p(8)
        .gap(8)
        .child(button(div, "push", () => this.rows.push({ id: "b", name: "beta" })))
        .child(button(div, "edit", () => (this.rows[0].name = "renamed")))
        .child(
          button(div, "later", (cx) =>
            cx.timer.after(700, (cx) => {
              this.options[0].note = "live";
              cx.notify();
            }),
          ),
        )
        .child(Select.new("pick", () => this.options, (row) => div().child(`row:${row.note}`), () => {}))
        .child(div().h(140).flex().flex_col().child(DataTable.new(this.table, current, (row) => text(`cell:${row.name}`))))
        .child(div().h(140).flex().flex_col().child(List.new("list", current, (row) => text(`item:${row.name}`))))
        .child(div().w(200).h(120).child(BarChart.new(() => (cx.theme(), [{ label: "bar", value: 1 }]))));
    }
  };
}

/** 回调出错时与原生一样在原位显示错误文字。 */
function errors(m) {
  const { View, div } = m["gpui-kit"];
  const { DataTable, DataTableState, List } = m["gpui-component"];
  return class extends View {
    init() {
      this.table = DataTableState.new(["name"]);
    }
    render() {
      const box = (child) => div().h(120).flex().flex_col().child(child);
      return div()
        .flex()
        .flex_col()
        .child(box(DataTable.new(this.table, () => null, () => div())))
        .child(box(List.new("shape", () => "nope", () => div())))
        .child(
          box(
            List.new(
              "row",
              () => [{ id: "x" }],
              () => {
                throw new Error("boom");
              },
            ),
          ),
        );
    }
  };
}

/** 表格与消息列表隐藏再显示，state 对象不变。 */
function retention(m) {
  const { View, div } = m["gpui-kit"];
  const { DataTable, DataTableState, MessageScroller, MessageScrollerState } = m["gpui-component"];
  return class extends View {
    init() {
      this.table = DataTableState.new(["name"]);
      this.rows = Array.from({ length: 60 }, (_, i) => ({ name: `row-${i}` }));
      this.chat = MessageScrollerState.new(30);
      this.messages = Array.from({ length: 30 }, (_, i) => `msg-${i}`);
      this.hidden = false;
      this.following = "";
    }
    render(cx) {
      const root = div()
        .flex()
        .flex_col()
        .size_full()
        .child(button(div, "hide", () => (this.hidden = !this.hidden)))
        .child(button(div, "read", () => (this.following = String(this.chat.is_following_tail()))))
        .child(
          button(div, "prepend", () => {
            this.messages.unshift("old-a", "old-b");
            this.chat.prepend(2);
          }),
        )
        .child(div().child(`following=${this.following}`));
      if (this.hidden) return root;
      return root
        .child(div().h(150).flex().flex_col().child(DataTable.new(this.table, () => this.rows, (row) => div().child(`cell:${row.name}`))))
        .child(div().h(200).flex().flex_col().child(MessageScroller.new("chat", this.chat, (i) => (cx.theme(), div().child(this.messages[i])))));
    }
  };
}

/** `TreeItem.expanded` 只决定新出现项的初始值。 */
function treeState(m) {
  const { View, div } = m["gpui-kit"];
  const { Tree, TreeItem } = m["gpui-component"];
  return class extends View {
    init() {
      this.names = ["a", "b"];
    }
    render() {
      const tree = Tree.new("t");
      this.names.forEach((name, i) =>
        tree.child(TreeItem.new(name, name).expanded(i === 0).child(TreeItem.new(`${name}-leaf`, `${name}-leaf`))),
      );
      return div()
        .flex()
        .flex_col()
        .child(button(div, "prepend", () => this.names.unshift("z")))
        .child(button(div, "remove", () => (this.names = this.names.filter((name) => name !== "z"))))
        .child(div().h(300).flex().flex_col().child(tree));
    }
  };
}

/** `dump()` 与 `load()` 取调用时的值，之后脚本改手里的对象不影响。 */
function dockSnapshot(m) {
  const { View, div } = m["gpui-kit"];
  const { DockArea, dock_area } = m["gpui-base"];
  const info = { title: "kept" };
  class Panel extends View {
    serialize() {
      return info;
    }
    render() {
      return div().child("panel body");
    }
  }
  return class extends View {
    init(_props, cx) {
      DockArea.register_panel("main", Panel);
      DockArea.register_panel("extra", Panel);
      this.dock = DockArea.new("snapshot");
      this.dock.add_panel(cx.new(Panel), { name: "main" });
      this.out = "";
    }
    render(cx) {
      return div()
        .flex()
        .flex_col()
        .size_full()
        .child(
          button(div, "dump", () => {
            this.saved = this.dock.dump();
            info.title = "changed";
            this.out = JSON.stringify(this.saved);
          }),
        )
        .child(button(div, "add", (cx) => this.dock.add_panel(cx.new(Panel), { name: "extra" })))
        .child(
          button(div, "load", () => {
            const state = JSON.parse(JSON.stringify(this.saved));
            this.dock.load(state);
            state.center = null;
          }),
        )
        .child(button(div, "count", () => (this.out = `panels=${this.dock.panels().length}`)))
        .child(div().child(this.out))
        .child(dock_area(this.dock).h(300).w_full().tab_bar((group) => (cx.theme(), div().child(`tabs=${group.tabs.length}`))));
    }
  };
}

export const SCENARIOS = { coverage, tables, datatable, tree, layout, dock, gallery, snapshot, errors, retention, treeState, dockSnapshot };
