// 测试脚本视图：和插件一样只用模块导出。`this.log` 记录脚本收到的事件与参数。
const logged = (View, v_flex, div, body) =>
  class extends View {
    init(_props, cx) {
      this.log = [];
      this.state = {};
      this.setup?.(cx);
    }
    record(cx, ...parts) {
      this.log.push(parts.map(String).join(":"));
      cx.notify();
    }
    render(cx) {
      return v_flex()
        .bg(cx.theme().colors.background)
        .text_color(cx.theme().colors.foreground)
        .size_full()
        .p_4()
        .gap_2()
        .child(div().child(`log=${this.log.join("|")}`))
        .child(body.call(this, cx));
    }
  };

const view = (body) => (m) => {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  return logged(View, v_flex, div, function (cx) {
    return body.call(this, m["gpui-component"], m["gpui-base"], { div, v_flex }, cx);
  });
};

export const VIEWS = {
  gallery: view(function (c, _b, { div, v_flex }) {
    const rows = () => [{ id: "a", label: "Alpha" }];
    const h = () => div().flex().flex_row().gap_2().items_center();
    const command = this.state.command ?? (this.state.command = c.CommandState.new());
    return v_flex()
      .gap_3()
      .child(
        c.Accordion.new("acc")
          .child(c.AccordionItem.new().title(div().child("Open section")).open(true).child(div().child("Section body with a very-long-file-name-that-must-not-overflow-the-container-中文文件名-🎬.mkv")))
          .child(c.AccordionItem.new().title(div().child("Closed section")).child(div().child("x"))),
      )
      .child(
        c.TabBar.new("tabs")
          .selected_index(0)
          .menu(true)
          .child(c.Tab.new().label("Overview"))
          .child(c.Tab.new().label("Files"))
          .child(c.Tab.new().label("Locked").disabled(true)),
      )
      .child(c.TabBar.new("seg").variant("segmented").selected_index(1).child(c.Tab.new().label("Day")).child(c.Tab.new().label("Week")))
      .child(
        c.Stepper.new("steps")
          .selected_index(1)
          .child(c.StepperItem.new().child(div().child("Account")))
          .child(c.StepperItem.new().child(div().child("Profile")))
          .child(c.StepperItem.new().child(div().child("Done"))),
      )
      .child(c.Pagination.new("pages").current_page(5).total_pages(12))
      .child(
        h()
          .child(c.MenuBar.new("bar").child(c.Menu.new("File").child(c.MenuItem.new("Save", "doc.save"))).child(c.Menu.new("Edit")))
          .child(c.DropdownMenu.new("drop", "Actions"))
          .child(c.DropdownButton.new("split", "Run").variant("primary"))
          .child(c.DropdownButton.new("split2", "Export").outline())
          .child(c.Tooltip.new("tip", "Help", "More about this")),
      )
      .child(
        h()
          .child(c.Select.new("select", rows, () => null, () => {}).placeholder("Pick one"))
          .child(c.Dialog.new("dialog", "Dialog", () => {}).content(div().child("x")))
          .child(c.Sheet.new("sheet", "Sheet", () => {}).content(div().child("x"))),
      )
      .child(
        div()
          .flex()
          .flex_row()
          .gap_2()
          .h(240)
          .child(
            c.Sidebar.new("side")
              .header(c.SidebarHeader.new().child("Workspace"))
              .footer(c.SidebarFooter.new().child("v1.0"))
              .child(
                c.SidebarMenu.new()
                  .child(c.SidebarMenuItem.new("Home").icon("home").selected(true))
                  .child(c.SidebarMenuItem.new("Projects").icon("components").default_open(true).child(c.SidebarMenuItem.new("Archive")))
                  .child(c.SidebarMenuItem.new("Settings").icon("settings").disabled(true)),
              ),
          )
          .child(c.SidebarToggleButton.new().accessibility_label("Toggle"))
          .child(
            div()
              .flex_1()
              .child(
                c.Command.new(command)
                  .child(c.CommandGroup.new("Window").child(c.CommandItem.new("Close window").checked(true)).child(c.CommandItem.new("Zoom").disabled(true)))
                  .child(c.CommandSeparator.new())
                  .child(c.CommandGroup.new("File").child(c.CommandItem.new("Open file"))),
              ),
          ),
      )
      .child(
        h()
          .justify_end()
          .child(c.Popover.new("pop", "Edge popover").default_open(true).content(div().child("Stays inside the view near the edge."))),
      );
  }),
  disclosure: view(function (c, b, { div, v_flex }) {
    const open = this.state.open ?? (this.state.open = [0]);
    return v_flex()
      .gap_2()
      .child(
        c.Accordion.new("acc")
          .multiple(true)
          .on_toggle((indices, cx) => {
            this.state.open = indices;
            this.record(cx, "toggle", indices.join(","));
          })
          .child(c.AccordionItem.new().title(div().child("First")).open(open.includes(0)).child(div().child("body one")))
          .child(c.AccordionItem.new().title(div().child("Second")).open(open.includes(1)).child(div().child("body two"))),
      )
      .child(c.Collapsible.new().open(true).child(div().child("summary")).content(div().child("revealed")))
      .child(b.Collapsible.new().open(false).content(div().child("hidden part")));
  }),
  navigation: view(function (c, _b, { div, v_flex }) {
    const s = this.state;
    return v_flex()
      .gap_3()
      .child(
        c.TabBar.new("tabs")
          .selected_index(s.tab ?? 0)
          .menu(true)
          .on_change((i, cx) => {
            s.tab = i;
            this.record(cx, "tab", i);
          })
          .child(c.Tab.new().label("Overview"))
          .child(c.Tab.new().label("Files"))
          .child(c.Tab.new().label("Locked").disabled(true)),
      )
      .child(
        c.Stepper.new("steps")
          .selected_index(s.step ?? 0)
          .on_change((i, cx) => {
            s.step = i;
            this.record(cx, "step", i);
          })
          .child(c.StepperItem.new().child(div().child("Account")))
          .child(c.StepperItem.new().child(div().child("Profile"))),
      )
      .child(
        c.Pagination.new("pages")
          .current_page(s.page ?? 1)
          .total_pages(3)
          .on_change((page, cx) => {
            s.page = page;
            this.record(cx, "page", page);
          }),
      );
  }),
  menus: view(function (c, _b, { div, v_flex }) {
    return v_flex()
      .gap_2()
      .on_action("doc.save", (event, cx) => this.record(cx, "action", event.action))
      .child(c.MenuBar.new("bar").child(c.Menu.new("File").child(c.MenuItem.new("Save", "doc.save")).child(c.MenuSeparator.new())))
      .child(c.NativeMenuTrigger.new("native", "Native").child(c.NativeMenuItem.new("Save native", "doc.save")))
      .child(c.DropdownMenu.new("drop", "Actions").item("Rename", (cx) => this.record(cx, "rename")))
      .child(
        c.DropdownButton.new("split", "Run")
          .on_click((_event, cx) => this.record(cx, "run"))
          .menu_item("Run all", (cx) => this.record(cx, "all")),
      )
      .child(c.Tooltip.new("tip", "Help", "More about this"));
  }),
  command: view(function (c, _b, { div }) {
    const state = this.state.command ?? (this.state.command = c.CommandState.new());
    return c.Command.new(state)
      .placeholder("Find a command")
      .on_query((query, cx) => this.record(cx, "query", query))
      .on_confirm((section, row, cx) => this.record(cx, "confirm", section, row))
      .on_cancel((cx) => this.record(cx, "cancel"))
      .child(c.CommandItem.new("Open file"))
      .child(c.CommandGroup.new("Window").child(c.CommandItem.new("Close window")).child(c.CommandItem.new("Zoom").disabled(true)));
  }),
  dialogs: view(function (c, _b, { div, v_flex }) {
    const report = (cx) => this.record(cx, "error");
    return v_flex()
      .gap_2()
      .child(
        c.Dialog.new("dialog", "Edit", report)
          .title("Edit profile")
          .content(div().child("dialog body"))
          .on_ok((cx) => this.record(cx, "ok"))
          .on_cancel((cx) => this.record(cx, "cancel"))
          .on_close((cx) => this.record(cx, "close")),
      )
      .child(
        c.AlertDialog.new("alert", "Delete", report)
          .title("Delete file?")
          .description("This cannot be undone.")
          .show_cancel(true)
          .on_ok((cx) => this.record(cx, "deleted"))
          .on_close((cx) => this.record(cx, "alert-closed")),
      )
      .child(
        c.Sheet.new("sheet", "Panel", report)
          .placement("left")
          .content(div().child("sheet body"))
          .on_close((cx) => this.record(cx, "sheet-closed")),
      );
  }),
  popovers: view(function (c, b, { div, v_flex }) {
    const s = this.state;
    return v_flex()
      .gap_2()
      .child(
        c.Popover.new("pop", "Details")
          .content(div().child("popover body"))
          .on_open_change((open, cx) => this.record(cx, "popover", open)),
      )
      .child(
        b.Popover.new("base-pop")
          .open(s.open === true)
          .trigger(b.Button.new("base-trigger").child("Toggle base"))
          .content(div().child("base body"))
          .on_open_change((open, cx) => {
            s.open = open;
            this.record(cx, "base", open);
          }),
      )
      .child(c.HoverCard.new("card").trigger_element(div().child("hover me")).content(div().child("card body")).open_delay(0))
      .child(b.Popup.new("popup", div().child("popup trigger")).content(div().child("popup body")));
  }),
  select: view(function (c, b, { div, v_flex }) {
    const rows = () => [
      { id: "a", label: "Alpha" },
      { id: "b", label: "Beta" },
    ];
    return v_flex()
      .gap_2()
      .child(
        c.Select.new(
          "select",
          rows,
          () => null,
          (value, cx) => this.record(cx, "selected", value),
        ).placeholder("Pick one"),
      )
      .child(
        c.Combobox.new(
          "combo",
          rows,
          (value, cx) => this.record(cx, "changed", value),
          (value, cx) => this.record(cx, "confirmed", value),
        )
          .placeholder("Search one")
          .searchable(true),
      )
      .child(
        b.Select.new("base-select")
          .accessibility_label("Country")
          .on_open_change((open, cx) => this.record(cx, "open", open))
          .child(b.Button.new("select-trigger").child("Base trigger")),
      );
  }),
  sidebar: view(function (c, _b, { div }) {
    const s = this.state;
    return div()
      .flex()
      .flex_row()
      .gap_2()
      .h(360)
      .child(
        c.Sidebar.new("side")
          .collapsed(s.collapsed === true)
          .header(c.SidebarHeader.new().child("Workspace"))
          .footer(c.SidebarFooter.new().child("v1"))
          .child(
            c.SidebarMenu.new().child(
              c.SidebarMenuItem.new("Projects")
                .icon("components")
                .default_open(true)
                .on_click((event, cx) => this.record(cx, "projects", event.click_count))
                .child(c.SidebarMenuItem.new("Archive").on_click((_e, cx) => this.record(cx, "archive"))),
            ),
          ),
      )
      .child(
        c.SidebarToggleButton.new()
          .accessibility_label("Toggle sidebar")
          .collapsed(s.collapsed === true)
          .on_click((_event, cx) => {
            s.collapsed = !s.collapsed;
            cx.notify();
          }),
      )
      .child(
        div()
          .w(200)
          .h(200)
          .child(c.List.new("list", () => [{ id: "one", name: "Row one" }, { id: "two", name: "Row two" }], (row) => div().child(row.name))),
      );
  }),
};
