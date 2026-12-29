// 本组用例的脚本视图：与真实插件一样是纯 JS，只用模块导出。
function attempt(label, body) {
  try {
    body();
    return `${label}:ok`;
  } catch (error) {
    return `${label}:${error.message}`;
  }
}

function controls(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex, h_flex, Link: BaseLink, TextView } = m["gpui-base"];
  const c = m["gpui-component"];
  return class extends View {
    init() {
      this.log = [];
      this.errors = [
        attempt("image-url", () => new c.Image("https://example.com/a.png")),
        attempt("kbd-empty", () => c.Kbd.new("")),
        attempt("list-child", () => c.DescriptionList.new().child(div())),
        attempt("item-child", () => c.DescriptionItem.new("a").child("b")),
        attempt("alert-id", () => new c.Alert("", "x")),
        attempt("href", () => new c.Link("a").href("javascript:alert(1)")),
        attempt("columns", () => c.DescriptionList.new().columns(11)),
        attempt("empty-slot", () => c.Empty.new().header(div())),
        attempt("tag", () => c.Tag.new().variant("loud")),
        attempt("icon-path", () => c.Icon.new("../secret.svg")),
      ];
    }
    push(cx, entry) {
      this.log.push(entry);
      cx.notify();
    }
    render() {
      return v_flex()
        .w(520)
        .p(16)
        .gap(8)
        .items_start()
        .on_click((_event, cx) => this.push(cx, "outer"))
        .child(div().child(`log=${this.log.join(",")}`))
        .children(this.errors.map((line) => div().text_xs().child(line)))
        .child(c.Link.new("docs").href("https://gpui.rs/docs").child("Docs link").on_click((event, cx) => this.push(cx, `link:${event.click_count}`)))
        .child(new c.Link("off").disabled(true).child("Disabled link").on_click((_e, cx) => this.push(cx, "bad")))
        .child(BaseLink.new("base").child("Base link").on_click((_e, cx) => this.push(cx, "base-link")))
        .child(new c.Badge().count(150).child(div().child("inbox")))
        .child(new c.Kbd("ctrl-alt-delete"))
        .child(new c.LiveRegion("live", "3 downloads finished"))
        .child(new c.Clipboard("copy").value("token-123").tooltip("Copy token"))
        .child(new c.Alert("hidden", "you cannot see me").visible(false))
        .child(new c.Breadcrumb(["Home", "Downloads", "Movies"]))
        .child(
          new c.Notification("done", "Notify", () => {})
            .title("Saved")
            .message("All changes stored")
            .type("success")
            .autohide(false)
            .on_click((cx) => this.push(cx, "notify-click"))
            .on_close((cx) => this.push(cx, "notify-close")),
        )
        .child(new c.TitleBar().child("Title").on_close_window((cx) => this.push(cx, "close-window")))
        .child(new c.StatusBar().left_content(c.Text.new("left-side")).child("middle").right_content(c.Text.new("right-side")))
        .child(
          h_flex()
            .h(120)
            .w_full()
            .child(TextView.markdown("md", "Read [the guide](https://example.com/guide) now").on_link_click((url, cx) => this.push(cx, `md:${url}`))),
        );
    }
  };
}

function scroller(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex, h_flex } = m["gpui-base"];
  const c = m["gpui-component"];
  return class extends View {
    init() {
      this.state = c.MessageScrollerState.new(40);
      this.result = "";
    }
    action(id, body) {
      return new c.Button(id).label(id).on_click((_e, cx) => {
        this.result = String(body());
        cx.notify();
      });
    }
    render() {
      const s = this.state;
      return v_flex()
        .w(420)
        .p(12)
        .gap(8)
        .child(div().child(`count=${s.item_count()} following=${s.is_following_tail()} result=${this.result}`))
        .child(
          h_flex()
            .gap(8)
            .child(this.action("top", () => s.scroll_to_item(0)))
            .child(this.action("append", () => s.append(2)))
            .child(this.action("prepend", () => s.prepend(1)))
            .child(this.action("splice", () => s.splice({ start: 0, end: 3 }, 1)))
            .child(this.action("bad", () => s.scroll_to_item(999)))
            .child(this.action("end", () => (s.scroll_to_end(), "end"))),
        )
        .child(
          v_flex()
            .h(200)
            .w_full()
            .child(new c.MessageScroller("log", s, (index) => div().h(32).child(`row ${index}`)).jump_button_label("Newest")),
        );
    }
  };
}

function fps(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  const c = m["gpui-component"];
  const f = m["gpui-fps"];
  return class extends View {
    init() {
      this.result = "";
    }
    action(id, body) {
      return new c.Button(id).label(id).on_click((_e, cx) => {
        this.result = String(body());
        cx.notify();
      });
    }
    render() {
      return v_flex()
        .w(420)
        .h(300)
        .relative()
        .p(12)
        .gap(8)
        .child(div().child(`result=${this.result}`))
        .child(this.action("show", () => (f.show_fps_monitor({ anchor: "bottom_left", frame_budget: 8.33 }), f.fps_monitor_visible())))
        .child(this.action("hide", () => f.hide_fps_monitor()))
        .child(this.action("typo", () => attempt("show", () => f.show_fps_monitor({ anchr: "x" }))))
        .child(this.action("embed", () => (this.embedded = true)))
        .when(this.embedded, (el) => el.child(f.fps_monitor()));
    }
  };
}

function gallery(m) {
  const { View, div } = m["gpui-kit"];
  const { v_flex, h_flex, Avatar, AvatarFallback, Progress, ProgressTrack, ProgressIndicator, TextView } = m["gpui-base"];
  const c = m["gpui-component"];
  const long = "一个特别长的文件名 — quarterly-financial-report-final-v2-🚀.tar.gz";
  return class extends View {
    init() {
      this.state = c.MessageScrollerState.new(3);
    }
    render(cx) {
      const colors = cx.theme().colors;
      const row = () => h_flex().gap(8).items_center().flex_wrap();
      const section = (title, ...kids) =>
        v_flex().gap(8).w_full().child(div().text_xs().text_color(colors.muted_foreground).child(title)).children(kids);
      const left = v_flex()
        .w(420)
        .gap(16)
        .child(
          section(
            "Attachment",
            c.Attachment.new("f1").status("complete").child(div().child("report.pdf")).child(div().text_xs().child("2.4 MB")),
            c.Attachment.new("f2").status("failed").size("small").child(div().truncate().child(long)),
            row()
              .child(c.Attachment.new("f3").status("uploading").axis("vertical").child(div().child("photo.png")))
              .child(c.Attachment.new("f4").status("pending").size("xsmall").child(div().child("queued.bin"))),
          ),
        )
        .child(
          section(
            "Message / Bubble",
            c.Message.new().child(c.Bubble.new().variant("muted").child("下载好了吗？")),
            c.Message.new().alignment("end").child(c.Bubble.new().alignment("end").child("Yes — 3 files, all verified ✅")),
            row()
              .children(["secondary", "tinted", "outline", "ghost", "destructive"].map((v) => c.Bubble.new().variant(v).child(v))),
            c.Marker.new("m1").variant("separator").child("Today"),
            c.Marker.new("m2").loading(true).child("Thinking"),
            c.ShimmerText.new("Loading context…"),
          ),
        )
        .child(
          section(
            "Empty",
            c.Empty.new()
              .header(
                c.EmptyHeader.new()
                  .media(c.EmptyMedia.new().variant("icon").child(c.Icon.new("icons/folder.svg")))
                  .title(c.EmptyTitle.new().child("No projects yet"))
                  .description(c.EmptyDescription.new().child("Create a project to get started with your downloads.")),
              )
              .content(c.EmptyContent.new().child(new c.Button("create").primary().label("Create project"))),
          ),
        )
        .child(
          section(
            "Badge / Tag / Link / Kbd",
            row()
              .gap(20)
              .child(c.Badge.new().count(3).child(c.Icon.new("icons/bell.svg").size("large")))
              .child(c.Badge.new().count(150).child(c.Icon.new("icons/inbox.svg").size("large")))
              .child(c.Badge.new().dot().color("green-500").child(c.Icon.new("icons/user.svg").size("large"))),
            row().children(
              ["primary", "secondary", "danger", "success", "warning", "info"].map((v) => c.Tag.new().variant(v).child(v)),
            ),
            row()
              .child(c.Tag.new().outline().variant("primary").child("outline"))
              .child(c.Tag.new().rounded_full().size("small").child("pill"))
              .child(c.Link.new("l").href("https://gpui.rs").child("Component link"))
              .child(c.Kbd.new("cmd-shift-p"))
              .child(c.Kbd.new("escape").outline()),
          ),
        )
        .child(
          section(
            "Avatar / Icon / Text",
            row()
              .child(c.Avatar.new().name("Ada Lovelace"))
              .child(c.Avatar.new().name("张伟").size("small"))
              .child(c.Avatar.new())
              .child(Avatar.new().w(40).h(40).rounded_full().overflow_hidden().fallback(AvatarFallback.new().size_full().child("AL")))
              .child(c.Icon.new("icons/check.svg").color("#22c55e"))
              .child(c.Icon.new("icons/arrow-right.svg").rotate(Math.PI / 2))
              .child(c.Text.new("Plain text value")),
          ),
        );
      const right = v_flex()
        .w(440)
        .gap(16)
        .child(
          section(
            "Alert",
            c.Alert.new("a0", "Default alert message."),
            c.InfoAlert.new("a1", "A new version is available.").title("Update"),
            c.SuccessAlert.new("a2", "All files were verified."),
            c.WarningAlert.new("a3", `Disk space is low while saving ${long}`).title("Warning"),
            c.ErrorAlert.new("a4", "The server refused the connection.").banner(),
          ),
        )
        .child(
          section(
            "Breadcrumb / Clipboard / GroupBox",
            c.Breadcrumb.new(["Home", "Downloads", long]),
            row().child(c.Clipboard.new("c1").value("x")).child(div().text_sm().child("copy")),
            c.GroupBox.new().title("Outline group").variant("outline").child("Grouped content"),
            c.GroupBox.new().title("Fill group").variant("fill").child("Grouped content"),
          ),
        )
        .child(
          section(
            "Progress",
            c.Progress.new("p1").value(40),
            c.Progress.new("p2").value(70).size("large").bg(colors.destructive),
            Progress.new("p3").value(60).child(
              ProgressTrack.new().w_full().h(6).rounded_full().bg(colors.muted).child(ProgressIndicator.new().w_3_4().h_full().rounded_full().bg(colors.primary)),
            ),
          ),
        )
        .child(
          section(
            "DescriptionList",
            c.DescriptionList.new()
              .columns(2)
              .child(c.DescriptionItem.new("Owner").value("Ada Lovelace"))
              .child(c.DescriptionItem.new("Status").value("Active"))
              .child(c.DescriptionItem.new("Path").value(long).span(2)),
            c.DescriptionList.new().vertical().bordered(false).child(c.DescriptionItem.new("Region").value("eu-west-1")),
          ),
        )
        .child(
          section(
            "Toolbar / StatusBar / TitleBar / TextView",
            c.TitleBar.new().child("FluxDown plugin").on_close_window(() => {}),
            c.Toolbar.new("tb").child(new c.Button("b1").ghost().label("Back")).child(new c.Button("b2").ghost().label("Reload")),
            c.StatusBar.new().left_content(c.Text.new("main")).child("0 errors").right_content(c.Text.new("saved")),
            TextView.markdown("md", "**Bold** and `code` with [a link](https://gpui.rs).\n\n- one\n- two"),
            c.Notification.new("n", "Show notification", () => {}).title("Saved"),
          ),
        );
      return h_flex().w_full().p(16).gap(24).items_start().bg(colors.background).text_color(colors.foreground).child(left).child(right);
    }
  };
}

export const VIEWS = { controls, scroller, fps, gallery };
