// 在运行中的应用里核对接口全集：脚本能拿到的每个导出与运行时对象的每个成员。
// 缺口逐行画出来（`missing:<id>`），由 surface.test.tsx 对照待办名单。

/** 事件载荷、选项之类只有类型的接口不核对；组件状态对象的成员由各家族自测。 */
export function surfaceView(m, surface, namespaces) {
  const { View, div } = m["gpui-kit"];
  return class extends View {
    init(_props, cx) {
      const missing = [];
      for (const [module, namespace] of Object.entries(namespaces))
        for (const [name, entry] of Object.entries(surface[module] ?? {})) {
          if (entry.kind === "type" || entry.kind === "interface") continue;
          if (namespace[name] === undefined) missing.push(`${module}.${name}`);
          else
            for (const member of entry.statics ?? [])
              if (namespace[name][member] === undefined) missing.push(`${module}.${name}.${member}`);
        }

      const task = cx.spawn(async () => {});
      class Child extends View {
        render() {
          return div();
        }
      }
      const objects = {
        Window: window,
        Context: cx,
        Entity: cx.new(Child),
        Storage: localStorage,
        Task: task,
        Timer: cx.timer,
        FocusHandle: cx.focus_handle(),
        PathBuilder: m["gpui-kit"].PathBuilder.stroke(1),
        Background: m["gpui-kit"].Background.solid("#000000"),
        NativeElement: div(),
      };
      for (const [name, object] of Object.entries(objects))
        for (const member of surface["gpui-kit"][name].members)
          if (!object || !(member in object)) missing.push(`gpui-kit.${name}.${member}`);
      this.missing = missing;
    }
    render() {
      // 完成标记放最前：缺口很多时末尾在视口外，`waitFor` 只认可见内容。
      return div().child("surface:done").children(this.missing.map((id) => `missing:${id}`));
    }
  };
}
