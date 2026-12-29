// 脚本视图，与真实插件一样是纯 JS。每个事件往 `log` 追加一行，测试按行断言。

function base(m, build) {
  const { View, div } = m["gpui-kit"];
  const { v_flex } = m["gpui-base"];
  return class extends View {
    init(props, cx) {
      this.log = [];
      this.state = {};
      this.setup?.(cx);
    }
    note(line, cx) {
      this.log.push(line);
      cx.notify();
    }
    set(key, value, cx) {
      this.state[key] = value;
      this.note(`${key}=${JSON.stringify(value)}`, cx);
    }
    render(cx) {
      return v_flex()
        .p(16)
        .gap(12)
        .children(build.call(this, m, cx))
        .child(v_flex().children(this.log.slice(-6).map((line) => div().text_xs().child(line))));
    }
  };
}

function controls(m) {
  const c = m["gpui-component"];
  const { h_flex } = m["gpui-base"];
  const View = base(m, function () {
    const s = this.state;
    return [
      new c.Checkbox("remember")
        .label("Remember me")
        .checked(s.remember ?? false)
        .on_change((v, cx) => this.set("remember", v, cx)),
      new c.Checkbox("locked").label("Locked").disabled(true).on_change((v, cx) => this.set("locked", v, cx)),
      new c.Switch("sync")
        .label("Sync")
        .checked(s.sync ?? false)
        .on_change((v, cx) => this.set("sync", v, cx)),
      new c.Toggle("bold")
        .label("Bold")
        .outline()
        .checked(s.bold ?? false)
        .on_change((v, cx) => this.set("bold", v, cx)),
      new c.RadioGroup("density")
        .selected_index(s.density ?? 0)
        .on_change((v, cx) => this.set("density", v, cx))
        .child(new c.Radio("comfortable").label("Comfortable"))
        .child(new c.Radio("compact").label("Compact")),
      new c.Radio("solo")
        .label("Solo")
        .checked(s.solo ?? false)
        .on_change((v, cx) => this.set("solo", v, cx)),
      h_flex().child(
        new c.Rating("stars")
          .value(s.stars ?? 2)
          .on_change((v, cx) => this.set("stars", v, cx)),
      ),
      new c.Label("Account").secondary("Connected").highlights("count"),
      new c.Label("secret").masked(true),
    ];
  });
  return View;
}

function fields(m) {
  const c = m["gpui-component"];
  const b = m["gpui-base"];
  const View = base(m, function () {
    return [
      new c.NumberInput(this.qty).accessibility_label("qty"),
      b.NumberInput.new(this.raw)
        .input(b.Input.new(this.raw))
        .decrement_button(b.h_flex().size(24).child("-"))
        .increment_button(b.h_flex().size(24).child("+"))
        .on_step((action, cx) => this.note(`step:${action}`, cx)),
      new c.OtpInput(this.code).groups(2),
      new c.Textarea(this.notes).aria_label("notes").on_change((text, cx) => this.note(`area:${JSON.stringify(text)}`, cx)),
      new c.Slider(this.level).accessibility_label("level"),
      b.Slider.new(this.volume).accessibility_label("volume").child(
        b.SliderTrack.new(this.volume).w_full().h(20).child(
          b.SliderIndicator.new(this.volume)
            .w_full()
            .h(6)
            .bg("#cccccc")
            .range_style((fill) => fill.bg("#2563eb"))
            .child(b.SliderThumb.new(this.volume).id("knob").size(16).rounded(8).bg("#2563eb").ml(-8)),
        ),
      ),
      b.h_flex().child(`volume:${this.volume.value()} qty:${this.qty.value()}`),
    ];
  });
  View.prototype.setup = function (cx) {
    this.qty = m["gpui-component"].InputState.new("Quantity", "12");
    this.qty.set_max(13);
    this.qty.on("change", (_e, cx) => this.note(`qty:${this.qty.value()}`, cx));
    this.raw = b.InputState.new({ value: "1" });
    this.raw.set_step(null);
    this.code = b.OtpState.new(4);
    this.code.on("change", (_e, cx) => this.note(`code:${this.code.value()}`, cx));
    this.code.on("complete", (_e, cx) => this.note(`complete:${this.code.value()}`, cx));
    this.notes = b.TextareaState.new({ placeholder: "Notes" });
    this.notes.on("submit", (e, cx) => this.note(`submit:${e.shift}`, cx));
    this.notes.on("change", (_e, cx) => this.note("notes-change", cx));
    this.level = m["gpui-component"].SliderState(40);
    this.volume = b.SliderState.new({ min: 0, max: 10, value: 5 });
    this.volume.on("change", (v, cx) => this.note(`volume-change:${v}`, cx));
    this.volume.on("release", (v, cx) => this.note(`volume-release:${v}`, cx));
  };
  return View;
}

function pickers(m) {
  const c = m["gpui-component"];
  const b = m["gpui-base"];
  const View = base(m, function () {
    return [
      new c.Calendar(this.month),
      new c.DatePicker(this.date).placeholder("Select a date"),
      new c.TimeField(this.time),
      new c.ColorPicker(this.color).label("Accent color"),
      b.DatePicker.new("headless", this.focus)
        .open(this.open ?? false)
        .on_open_change((v, cx) => {
          this.open = v;
          this.note(`open:${v}`, cx);
        })
        .child("headless picker"),
      b.h_flex().child(`days:${this.base.month_days()[0].length} month:${this.base.month()}`),
      b
        .h_flex()
        .id("next")
        .on_click((_e, cx) => {
          this.base.set_value(["2026-03-02", null]);
          this.base.next_month();
          this.note(`value:${JSON.stringify(this.base.value())} now:${this.base.year()}-${this.base.month()}`, cx);
        })
        .child("shift"),
    ];
  });
  View.prototype.setup = function (cx) {
    this.month = c.CalendarState();
    this.date = c.DatePickerState();
    this.time = c.TimeFieldState();
    this.color = c.ColorPickerState();
    this.base = b.CalendarState.new();
    this.base.on("change", (_v, cx) => this.note("base-change", cx));
    this.focus = cx.focus_handle();
    this.open = true;
  };
  return View;
}

function gallery(m) {
  const c = m["gpui-component"];
  const b = m["gpui-base"];
  const View = base(m, function () {
    const row = (...children) => b.h_flex().gap(16).items_center().flex_wrap().children(children);
    return [
      row(
        new c.Checkbox("a").label("Unchecked"),
        new c.Checkbox("b").label("Checked").checked(true),
        new c.Checkbox("c").label("Disabled").disabled(true).checked(true),
        new c.Switch("d").label("Off"),
        new c.Switch("e").label("On").checked(true),
        new c.Switch("f").label("Small").size("small").checked(true),
      ),
      row(
        new c.Toggle("g").label("Toggle"),
        new c.Toggle("h").label("Pressed").checked(true),
        new c.Toggle("i").label("Outline").outline(),
        new c.HorizontalRadioGroup("j")
          .selected_index(1)
          .child(new c.Radio("k").label("One"))
          .child(new c.Radio("l").label("Two")),
      ),
      row(new c.Rating("m").value(3), new c.Label("Account").secondary("已连接 🎉").highlights("acc"), new c.Label("API key").masked(true)),
      new c.VForm()
        .columns(2)
        .child(new c.Field().label("Name").required(true).description("超长说明文字会换行而不撑破布局：very_long_filename_without_spaces_2026.tar.gz").child(new c.NumberInput(this.qty)))
        .child(new c.Field().label("Code").child(new c.OtpInput(this.code)))
        .child(new c.Field().label("Notes").col_span(2).child(new c.Textarea(this.notes))),
      new c.HForm()
        .label_width(96)
        .child(new c.Field().label("Level").child(new c.Slider(this.level)))
        .child(new c.Field().label("Date").child(new c.DatePicker(this.date)))
        .child(new c.Field().label("Time").child(row(new c.TimeField(this.time), new c.ColorPicker(this.color).label("Accent")))),
      row(new c.Slider(this.vertical).vertical().h(100), new c.Calendar(this.month)),
    ];
  });
  View.prototype.setup = function () {
    this.qty = c.InputState.new("Quantity", "12");
    this.code = c.OtpState(6);
    this.notes = c.TextareaState("Ship the component gallery.\n第二行：中文与 emoji 🚀");
    this.level = c.SliderState(36);
    this.vertical = c.SliderState(54);
    this.date = c.DatePickerState();
    this.time = c.TimeFieldState();
    this.color = c.ColorPickerState();
    this.month = c.CalendarState();
  };
  return View;
}

/** 状态在视图重建之间保留；脚本改状态对象不一定跟着 `cx.notify()`。 */
function remount(m) {
  const c = m["gpui-component"];
  const b = m["gpui-base"];
  const View = base(m, function () {
    const action = (id, body) => b.h_flex().id(id).on_click(body).child(id);
    return [
      action("raise", () => this.qty.set_max(20)),
      action("hide", (_e, cx) => {
        this.hidden = !this.hidden;
        cx.notify();
      }),
      action("read", (_e, cx) => this.note(`month:${this.cal.year()}-${this.cal.month()}`, cx)),
      new c.NumberInput(this.qty).accessibility_label("qty"),
      b.h_flex().child(this.hidden ? "hidden" : new c.Calendar(this.cal).number_of_months(2)),
    ];
  });
  View.prototype.setup = function () {
    this.qty = c.InputState.new("Quantity", "13");
    this.qty.set_max(13);
    this.qty.on("change", (_e, cx) => this.note(`qty:${this.qty.value()}`, cx));
    this.cal = c.CalendarState();
    // 固定视图月份：选中再清空，日期与当天无关。
    this.cal.set_value("2026-03-15");
    this.cal.set_value(null);
  };
  return View;
}

/** 取值语义：Label 不响应点击、评分的受控取值、区间日历、取色器的预览与提交。 */
function semantics(m) {
  const c = m["gpui-component"];
  const b = m["gpui-base"];
  const View = base(m, function () {
    const action = (id, body) => b.h_flex().id(id).on_click(body).child(id);
    const stars = (value) => (_e, cx) => {
      this.state.stars = value;
      cx.notify();
    };
    return [
      action("outer", (_e, cx) => this.note("outer", cx))
        .child(new c.Label("Plain").on_click((_e, cx) => this.note("label", cx)))
        .child(new c.Label("Dimmed").disabled(true).on_click((_e, cx) => this.note("label", cx))),
      b.h_flex().child(
        new c.Rating("stars").value(this.state.stars ?? 2).on_change((v, cx) => this.note(`stars:${v}`, cx)),
      ),
      action("three", stars(3)),
      action("two", stars(2)),
      action("read", (_e, cx) => this.note(`range:${JSON.stringify(this.range.value())}`, cx)),
      new c.Calendar(this.range),
      new c.ColorPicker(this.color).label("Accent color"),
    ];
  });
  View.prototype.setup = function () {
    this.color = c.ColorPickerState();
    this.range = c.CalendarState();
    // 固定视图月份，再切到区间模式。
    this.range.set_value("2026-03-15");
    this.range.set_value([null, null]);
    this.range.on("change", (v, cx) => this.note(`change:${JSON.stringify(v)}`, cx));
  };
  return View;
}

/** 指针与按键：外层记 `down` / `click` / `key:*`，控件回调记自己的事件。 */
function pointer(m) {
  const { View, div } = m["gpui-kit"];
  const c = m["gpui-component"];
  const b = m["gpui-base"];
  return class extends View {
    init(_props, cx) {
      this.log = [];
      this.month = c.CalendarState();
      this.month.set_value("2026-03-15");
      this.month.set_value(null);
      this.month.on("change", (v, cx) => this.note(`day:${v}`, cx));
      this.date = c.DatePickerState();
      this.time = c.TimeFieldState();
      this.color = c.ColorPickerState();
      this.code = c.OtpState(4);
      this.code.on("change", (_e, cx) => this.note(`code:${this.code.value()}`, cx));
      this.focus = cx.focus_handle();
    }
    note(line, cx) {
      this.log.push(line);
      cx.notify();
    }
    render() {
      const step = (title) => new c.StepperItem().child(div().child(title));
      // 日志放在最下面：按下时就追加，放上面会把控件推开，抬起落在别处。
      return b
        .v_flex()
        .p(16)
        .gap(8)
        .child(
          b
            .v_flex()
            .id("outer")
            .gap(8)
            .on_click((_e, cx) => this.note("click", cx))
            .on_mouse_down("left", (_e, cx) => this.note("down", cx))
            .on_key_down((e, cx) => this.note(`key:${e.keystroke}`, cx))
            .children([
              new c.Calendar(this.month),
              b.h_flex().child(new c.DatePicker(this.date).placeholder("Select a date").w(220)),
              b.h_flex().child(new c.TimeField(this.time)),
              b.h_flex().child(new c.ColorPicker(this.color).label("Accent")),
              b.h_flex().child(new c.OtpInput(this.code)),
              b.h_flex().child(new c.Rating("stars").value(2).on_change((v, cx) => this.note(`stars:${v}`, cx))),
              new c.Stepper("steps")
                .on_change((v, cx) => this.note(`step:${v}`, cx))
                .child(step("Account"))
                .child(step("Profile")),
              new c.Pagination("pages").current_page(1).total_pages(12).on_change((v, cx) => this.note(`page:${v}`, cx)),
              b.DatePicker.new("headless", this.focus)
                .open(true)
                .on_open_change((v, cx) => this.note(`open:${v}`, cx))
                .child("headless picker"),
              b
                .h_flex()
                .id("focus-picker")
                .on_click(() => this.focus.focus())
                .child("focus picker"),
            ]),
        )
        .child(div().child(`log=${this.log.join("|")}`));
    }
  };
}

export const VIEWS = { controls, fields, pickers, gallery, remount, semantics, pointer };
