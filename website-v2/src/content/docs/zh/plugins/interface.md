---
title: 插件界面
description: 用 TSX（NSH）写一份插件界面，桌面端、Web 端与手机通用：从创建项目到打包，以及应用接口、控件、主题、权限与调试。
section: plugins
order: 3.5
sourceHash: "ee18d7856f1c"
---

新插件的界面用 **NSH** 编写：一份 TSX 源码编译成一个 `bundle.js`，桌面端、Web 端和手机端运行同一个文件。界面里的逻辑用 `fluxdown-plugin-sdk/nsh` 和 FluxDown 交互，用 `fluxdown-plugin-sdk/nsh/ui` 里跟随主题的控件搭界面。

| | 桌面端 | Web 端 | Android 与 iOS（完整版） |
|---|---|---|---|
| NSH 界面 | 支持 | 支持 | 支持 |

各端运行同一个文件，不需要另出手机包。小尺寸触屏上要注意的事见[手机与平板](#手机与平板)。移动应用的商店版不含插件。

维护旧插件？[可移植视图](/docs/zh/plugins/ui-guide/)和[桌面脚本](/docs/zh/plugins/desktop-ui-guide/)仍然可用，但不再推荐给新插件。

## 准备

- Node.js 20 或更高。
- NSH 0.11 命令行 `nsh`，在 [NSH 发布页](https://github.com/longbridge/nsh/releases)下载，并放进 `PATH`。`nsh --version` 能打印版本号即可。
- FluxDown 0.6.15 或更高。

## 1. 创建项目

```bash
npx fluxdown-plugin-sdk create link-shelf --identity me@link-shelf --name "Link Shelf"
cd link-shelf
npm install
```

```
link-shelf/
├── manifest.json                  插件声明
├── fluxdown-plugin.config.json    哪个源文件编译成哪个文件
├── package.json                   脚本：build、validate、pack、dev、check
├── tsconfig.json                  main 脚本的类型检查
└── src/
    ├── env.d.ts                   全局 flux 的类型
    ├── main.ts                    后台脚本：数据与命令
    └── ui/
        ├── nsh.json               NSH 工程配置
        ├── tsconfig.json          界面的类型配置
        └── dashboard.tsx          界面
```

插件分成两半：

- **`src/main.ts`** 运行在 FluxDown 后台服务里，保存数据、调用 `flux.*`，用 `flux.rpc.handle` 提供函数。
- **`src/ui/*.tsx`** 运行在客户端里，只负责显示和交互，用 `invoke` 调用上面的函数。

### 给现有工程加 NSH 界面

从旧写法迁移时不用重新 `create`，在原工程里补齐下面几样（以一个放在 `src/ui/dashboard.tsx` 的界面为例）。还没有用 SDK 构建的插件（手写的 `main.js`），先用 `create` 生成一个工程，再把 manifest 和脚本挪进去。

1. 升级 SDK：`npm install fluxdown-plugin-sdk@^0.8.0`。
2. 新建 `src/ui/nsh.json`。`name` 填插件名，`id` 是这个界面工程的唯一标识（反向域名形式），`entry` 指向一个界面文件：

   ```json
   {
     "name": "Link Shelf",
     "id": "com.fluxdown.plugin.me-link-shelf",
     "entry": "dashboard.tsx",
     "nsh": ">=0.11, <0.12",
     "capabilities": { "host": ["fluxdown.*"] }
   }
   ```

3. 新建 `src/ui/tsconfig.json`。其中的 `.nsh/` 由 `nsh check` 生成，把 `.nsh/` 加进 `.gitignore`：

   ```json
   {
     "extends": "./.nsh/tsconfig.json",
     "include": ["**/*.ts", "**/*.tsx"]
   }
   ```

4. 在根 `tsconfig.json` 里加 `"exclude": ["src/ui"]`。界面只能用上一步的配置做类型检查；漏掉这一步，`tsc` 会报一串 `Cannot find module 'nsh'`。
5. 在 `fluxdown-plugin.config.json` 里加 `"nsh": { "ui/dashboard/bundle.js": "src/ui/dashboard.tsx" }`，manifest 按[第 2 节](#2-manifest-与构建配置)声明。
6. 让 `package.json` 的检查脚本覆盖界面：`"check": "tsc --noEmit && nsh check src/ui"`。

发布前要知道：FluxDown 0.6.14 及更早版本与 `0.6.15-rc.1` 不支持 `nsh`，它们的插件市场也不比较 `minAppVersion`，仍会向这些用户提示带 NSH 界面的新版本，安装或更新会失败（已装的旧版本保留）。

## 2. manifest 与构建配置

生成的 `manifest.json` 里，视图这样声明：

```json
{
  "minAppVersion": "0.6.15",
  "main": { "entry": "main.js" },
  "contributes": {
    "views": [
      {
        "id": "dashboard",
        "title": "Link Shelf",
        "location": "activity",
        "nsh": { "entry": "ui/dashboard/bundle.js" }
      }
    ]
  }
}
```

| `nsh` 字段 | 说明 |
|---|---|
| `entry` | 编译产物，扩展名 `.js`，必须放在子目录里。整个目录（含 `assets/`）一起发给客户端。 |
| `networkHosts` | 界面可以访问的主机，至多 64 个。小写主机名或 IP，不带协议、端口和通配符。 |
| `width`、`height` | 只用于 `location: "window"`，单位为逻辑像素（240–4096）。 |

`minAppVersion` 至少写 `0.6.15`：更早的版本不认识 `nsh`，会拒绝整个插件（它们的市场仍会提示安装，见[给现有工程加 NSH 界面](#给现有工程加-nsh-界面)末尾）。

`fluxdown-plugin.config.json` 说明编译什么：

```json
{
  "entries": { "main.js": "src/main.ts" },
  "nsh": { "ui/dashboard/bundle.js": "src/ui/dashboard.tsx" },
  "assets": []
}
```

`nsh` 的键就是 manifest 里的 `entry`，必须形如 `<目录>/bundle.js`。每个界面单独一个目录。

## 3. 写一个界面

做一个链接收藏夹：添加、打开、复制、删除链接，中英文跟随应用语言。

`src/main.ts`（整个替换）：

```ts
import { defineMain } from "fluxdown-plugin-sdk/runtime";

defineMain((flux) => {
  const read = async (): Promise<string[]> => JSON.parse((await flux.storage.get("links")) ?? "[]");
  const write = async (links: string[]) => {
    await flux.storage.set("links", JSON.stringify(links));
    return links;
  };

  // 界面用 invoke(名字, 参数) 调用这些函数。
  flux.rpc.handle("list", read);
  flux.rpc.handle("add", async (url) => write([...new Set([...(await read()), String(url)])]));
  flux.rpc.handle("remove", async (url) => write((await read()).filter((link) => link !== url)));

  flux.commands.register("hello", async () => {
    flux.ui.toast("info", `${(await read()).length} links saved`);
  });
});
```

`src/ui/dashboard.tsx`（整个替换）：

```tsx
import { signal, Text, View } from "nsh";
import { copy, invoke, locale, mountView, openUrl, toast } from "fluxdown-plugin-sdk/nsh";
import { Button, DataTable, Input, theme } from "fluxdown-plugin-sdk/nsh/ui";

const EN = {
  title: "Link shelf",
  link: "Link",
  add: "Add",
  open: "Open",
  copy: "Copy",
  remove: "Remove",
  copied: "Copied",
  empty: "No links yet",
  invalid: "Enter an http or https link",
};
const ZH: typeof EN = {
  title: "链接收藏夹",
  link: "链接",
  add: "添加",
  open: "打开",
  copy: "复制",
  remove: "删除",
  copied: "已复制",
  empty: "还没有链接",
  invalid: "请输入 http 或 https 链接",
};
// 读了 locale()，所以调用它的地方会跟随应用语言。
const t = () => (locale().startsWith("zh") ? ZH : EN);

function Shelf() {
  const links = signal<string[]>([]);
  const draft = signal("");

  const request = async (name: string, url?: string) => {
    try {
      links.set(await invoke<string[]>(name, url));
    } catch (error) {
      toast("error", String(error));
    }
  };
  const add = () => {
    const url = draft().trim();
    if (!/^https?:\/\//.test(url)) return toast("warning", t().invalid);
    draft.set("");
    void request("add", url);
  };
  void request("list");

  return (
    <View style={{ padding: theme().space.lg, gap: theme().space.md }}>
      <Text style={{ ...theme().text.lg, fontWeight: 600, color: theme().color.foreground }}>{t().title}</Text>
      <View style={{ flexDirection: "row", gap: theme().space.sm }}>
        <View style={{ flexGrow: 1 }}>
          <Input
            value={draft()}
            onChange={(value) => draft.set(value)}
            onSubmit={add}
            placeholder="https://"
            accessibilityLabel={t().link}
          />
        </View>
        <Button label={t().add} variant="primary" onPress={add} />
      </View>
      <DataTable
        accessibilityLabel={t().title}
        columns={[{ key: "url", title: t().link }]}
        rows={links()}
        rowKey={(url) => url}
        empty={t().empty}
        maxVisibleRows={10}
        cell={(url) => <Text style={{ ...theme().text.sm, color: theme().color.foreground }}>{url()}</Text>}
        actions={{
          width: 220,
          render: (url) => (
            <View style={{ flexDirection: "row", gap: theme().space.xs }}>
              <Button label={t().open} size="sm" variant="ghost" onPress={() => openUrl(url())} />
              <Button
                label={t().copy}
                size="sm"
                variant="ghost"
                onPress={() => {
                  copy(url());
                  toast("success", t().copied);
                }}
              />
              <Button label={t().remove} size="sm" variant="danger" onPress={() => void request("remove", url())} />
            </View>
          ),
        }}
      />
    </View>
  );
}

mountView(() => <Shelf />);
```

可选：`src/ui/dashboard.test.tsx`，不打开 FluxDown 就能测界面。

```tsx
import { expect, open, test } from "nsh/test";

test("adds a link, copies it and removes it", async () => {
  let links: string[] = [];
  const app = await open("./dashboard.tsx", {
    host: {
      // FluxDown 启动界面时传入的参数。
      params: {
        mode: "app",
        identity: "me@link-shelf",
        view: "dashboard",
        taskId: null,
        locale: "en",
        theme: { revision: 1, dark: false, tokens: {} },
        closable: false,
        routes: [],
        privileged: false,
      },
      // 代替 FluxDown 和 main.ts 里的函数。
      handlers: {
        "fluxdown.invoke": (data: unknown) => {
          const { name, args } = data as { name: string; args: string };
          if (name === "add") links = [...links, args];
          if (name === "remove") links = links.filter((link) => link !== args);
          return links;
        },
        "fluxdown.copy": null,
        "fluxdown.toast": null,
      },
    },
  });

  await app.waitFor("No links yet");
  await app.type("label:Link", "https://fluxdown.com");
  await app.press("Add");
  await app.press("Copy");
  expect(app.host!.posts().map((post) => post.name)).toEqual(["fluxdown.copy", "fluxdown.toast"]);
  await app.press("Remove");
  await app.waitFor("No links yet");
});
```

## 4. 检查、安装、打包

```bash
npm run check        # tsc 检查 main，nsh check 检查界面
nsh test src/ui      # 运行界面测试
npm run build        # 编译到 dist/ 并校验
```

在 FluxDown 里安装：**设置 → 扩展 → 插件**，打开**开发模式**，在**从目录安装（开发模式）**中选择 **`dist/`**。活动栏里会出现 **Link Shelf**。

打包：

```bash
npm run pack         # 生成 me@link-shelf-0.1.0.fxplug
```

`build` 不做类型检查，打包前先跑 `npm run check`。

## NSH 写法要点

- **组件函数只运行一次。** 会变的值放进 `signal()`，在 JSX 里读（`{count()}`、`rows={links()}`）才会更新。在函数体里读出来的是当时的快照。
- **`theme()`、`locale()` 是响应式的。** 在 JSX 或函数里调用，主题和语言切换时界面原地更新。
- **元素来自 `nsh`。** `View`、`Text`、`Image`、`Scroll`、`List` 等；长列表用 `List`。弹窗、菜单等无样式组件在 `nsh/base`，见[做复杂界面](#做复杂界面)。没有 DOM、`localStorage` 和 npm UI 库。
- **持久数据放在 `main`。** 界面关掉后状态就没了；用 `invoke` 读写 `flux.storage`。
- **`main` 不能主动推数据给界面。** 需要实时内容时用 `setInterval` 定时 `invoke`。

完整用法见 [NSH 文档](https://nsh.dev)。

## 应用接口

从 `fluxdown-plugin-sdk/nsh` 导入。

| 接口 | 作用 |
|---|---|
| `identity()` | 插件 identity，如 `me@link-shelf`。 |
| `view()` | manifest 中的视图 `id`。同一个 bundle 服务多个视图时用它区分。 |
| `taskId()` | `taskDetail` 视图对应的任务 id；其他位置为 `null`。 |
| `locale()` | 界面语言（`en`、`zh-CN` 等），响应式。 |
| `themeTokens()` | FluxDown 的原始主题 `{ revision, dark, tokens }`，响应式。日常配色和尺寸用 `theme()`。 |
| `invoke<T>(name, args?)` | 调用 `main` 里 `flux.rpc.handle(name, …)` 注册的函数。参数和返回值须可 JSON 序列化。失败时 reject。 |
| `call<T>(method, args?)` | 调用 FluxDown 接口，仅 `daemon.*` 与 `agent.*`，需要 `desktop` 权限。失败时 reject。 |
| `toast(level, text)` | 弹出通知。`level`：`info`、`success`、`warning`、`error`。 |
| `close()` | 关闭承载界面的窗口或弹窗，返回 `true`；嵌在页面里时什么也不做，返回 `false`。 |
| `navigate(target)` | 切换页面：`"downloads"`、`"rss"`、`"webhooks"` 或 `{ view: "<id>" }`（本插件的 `activity` 视图）。目标不存在时抛错。 |
| `copy(text)` | 写入剪贴板。 |
| `openUrl(url)` | 在 FluxDown 之外打开 `http`、`https` 或 `mailto` 链接。 |
| `mountView(content)` | 把界面挂载到 FluxDown 的背景上。每个入口调用一次。 |
| 类型 `ThemeSnapshot`、`ToastLevel` | 主题快照与通知级别。 |

`invoke` 调用的函数在 `main` 里逐个串行执行，单次最多 2 秒 CPU、30 秒墙钟时间。函数抛错时 `invoke` 以同样的 `message` reject，最多 1000 个字符，可以直接显示给用户。其他失败（包括函数因超时或内存超限被中止）的 `error.message` 是带 `code` 的 JSON，被中止时 `code` 为 `internal`；中止后 `main` 存在内存里的内容会丢失。

## 控件

从 `fluxdown-plugin-sdk/nsh/ui` 导入。它们跟随 FluxDown 主题。带 `?` 的属性可省略。

| 控件 | 属性 |
|---|---|
| `Button` | `label`、`onPress`、`variant?`（`primary`、`outline`（默认）、`ghost`、`danger`）、`size?`（`md`、`sm`）、`disabled?`、`loading?`、`color?`、`style?` |
| `Input` | `value`、`onChange`、`accessibilityLabel`、`placeholder?`、`onSubmit?`、`onFocus?`、`onBlur?`、`masked?`、`numeric?`、`disabled?`、`rows?`（设置后为多行） |
| `Checkbox`、`Switch` | `checked`、`onChange`、`label?`、`disabled?`、`accessibilityLabel?` |
| `Select` | `value`、`options`（`{ value, label }[]`）、`onChange`、`accessibilityLabel`、`placeholder?`、`disabled?` |
| `Tabs` | `items`（`{ value, label }[]`）、`value`、`onChange`、`accessibilityLabel`。只画标签条，内容由你渲染。 |
| `DataTable` | `columns`（`{ key, title, width? }[]`）、`rows`、`rowKey`、`cell(row, column, stacked)`、`accessibilityLabel`、`actions?`（`{ width, render(row) }`）、`onRowPress?`、`empty?`、`maxVisibleRows?`（默认 12）。`row`、`column` 是函数，要调用取值。小屏幕上这一行画成卡片时 `stacked` 为 `true`。 |
| `Badge` | `text`、`color` |
| `Alert` | `tone`（`info`、`success`、`warning`、`danger`）、`text`、`title?` |
| `Progress` | `value`（0–1，`null` 为不确定）、`accessibilityLabel` |
| `Spinner` | `size?`、`color?`、`accessibilityLabel?` |
| `Icon` | `name`（`ICONS` 的键：`check`、`chevronDown`、`circleCheck`、`circleX`、`info`、`triangleAlert`）、`color`、`size?` |
| `tooltip(text)` | 生成任意元素的 `tooltip` 属性：`<View tooltip={tooltip("说明")}>` |

控件都是受控的：`value`、`checked` 由你的 signal 决定，在 `onChange` 里更新它。多数控件还接受 `testID`，供测试定位。

## 做复杂界面

插件界面就是普通的 NSH 应用：FluxDown 在桌面端、Web 端和移动应用里直接运行你写的组件，布局不受固定节点集合限制。组件分三层，可以混用：

| 导入 | 提供什么 | 样式 |
|---|---|---|
| `fluxdown-plugin-sdk/nsh/ui` | FluxDown 的常用[控件](#控件)，同样用 NSH 编写 | 跟随主题 |
| `nsh/base` | NSH 的 `Dialog`、`Sheet`、`Popover`、`Menu`、`Select`、`Combobox`、`DatePicker`、`Command` 等，焦点、键盘和关闭行为已处理好；图表零件在 `nsh/base/plot` | 没有外观，每个部分都要传 `style` 或 `class` |
| `nsh` | `View`、`Text`、`Image`、`Scroll`、`List`、`Canvas`、手势与动画 | 没有外观 |

先用第一层，缺什么再往下一层找。界面大了就照常拆成多个文件，构建会跟着相对路径的 `import` 把它们打进同一个入口。

用 `nsh/base/plot` 的零件拼一个图表：

```tsx
// src/ui/WeekChart.tsx
import { View } from "nsh";
import { Bar, Plot, PlotAxis } from "nsh/base/plot";
import { theme } from "fluxdown-plugin-sdk/nsh/ui";

export interface Day {
  label: string;
  value: number;
}

export function WeekChart(props: { days: Day[] }) {
  return (
    <View style={{ height: 180, paddingBottom: 20, alignSelf: "stretch" }}>
      <Plot
        data={props.days}
        y="value"
        xScale={{ type: "band", paddingInner: 0.4, paddingOuter: 0.2 }}
        accessibilityLabel={props.days.map((day) => `${day.label}: ${day.value}`).join(", ")}
        style={{ flexGrow: 1, alignSelf: "stretch" }}
      >
        <Bar value="value" style={{ fill: theme().color.primary }} />
        <PlotAxis
          placement="bottom"
          tickValues={props.days.map((_, index) => index)}
          format={(index) => props.days[index]?.label ?? null}
          labelStyle={{ ...theme().text.xs, color: theme().color.mutedForeground }}
        />
      </Plot>
    </View>
  );
}
```

做一个对话框，行为来自 `nsh/base`，外观来自 `theme()`：

```tsx
// src/ui/RenameDialog.tsx
import { signal, Text, View } from "nsh";
import { Dialog } from "nsh/base";
import { Button, Input, theme } from "fluxdown-plugin-sdk/nsh/ui";

export function RenameDialog(props: {
  open: boolean;
  name: string;
  onClose: () => void;
  onRename: (name: string) => void;
}) {
  const draft = signal(props.name);
  const save = () => {
    const name = draft().trim();
    if (!name) return;
    props.onRename(name);
    props.onClose();
  };
  return (
    <Dialog
      open={props.open}
      onOpenChange={(event) => {
        if (!event.open) props.onClose();
      }}
      accessibilityLabel="Rename"
      style={{
        margin: "auto",
        width: 360,
        maxWidth: "100%",
        gap: theme().space.md,
        padding: theme().space.lg,
        borderRadius: theme().radius.lg,
        borderWidth: 1,
        borderColor: theme().color.border,
        backgroundColor: theme().color.surface,
      }}
    >
      <Text style={{ ...theme().text.lg, color: theme().color.foreground }}>Rename</Text>
      <Input value={draft()} onChange={draft.set} onSubmit={save} accessibilityLabel="Name" />
      <View style={{ flexDirection: "row", justifyContent: "flex-end", gap: theme().space.sm }}>
        <Button label="Cancel" onPress={props.onClose} />
        <Button label="Save" variant="primary" disabled={!draft().trim()} onPress={save} />
      </View>
    </Dialog>
  );
}
```

用法和普通组件一样。`<If>` 让对话框每次打开时重新创建，草稿就从当前名称开始：

```tsx
<WeekChart days={days()} />
<If when={renaming()}>
  <RenameDialog open name={name()} onClose={() => renaming.set(false)} onRename={name.set} />
</If>
```

设计之前先了解限制：

- **不能用网页 UI 库。** React、Ant Design、ECharts 等依赖 DOM 的库都不能运行，用上面三层来画。
- **不能内嵌网页。** `WebView` 不可用，用 `openUrl` 打开页面。
- **`main` 不能主动推数据。** 实时数据用 `invoke` 定时获取，组件消失时用 `cleanup` 停掉定时器。
- **长列表用 `List`。** 它只创建看得见的行，把几千个子元素放进 `Scroll` 则会全部创建。
- **每个入口都有体积上限。** 见[视图位置、多个界面与资源](#视图位置多个界面与资源)。

## 主题与语言

`theme()` 返回当前外观，FluxDown 换主题时自动更新：

| 字段 | 内容 |
|---|---|
| `dark` | 是否深色 |
| `color` | `background`、`foreground`、`surface`、`primary`、`secondary`、`muted`、`mutedForeground`、`accent`、`destructive`、`border`、`input`、`ring`、`success`、`warning`、`info`、`hairline`、`rowHover`、`accentText`、`progressTrack`、`progressFill` 等 |
| `space` | `none`、`xxs`、`xs`、`sm`、`md`、`lg`、`xl`、`xxl` |
| `radius` | `sm`、`md`、`lg` |
| `text` | `caption`、`xs`、`sm`、`md`、`lg`、`xl`（含 `fontSize`、`lineHeight`，可直接展开进 `style`） |
| `mono` | 等宽字体名 |
| `control`、`check` | 控件高度、复选框边长 |

同时导出 `withAlpha(color, alpha)` 用来调透明度。用这些值而不是写死颜色，界面才能跟随浅色、深色和自定义主题。NSH 的语义类名（如 `bg-background`、`text-muted-foreground`）也跟随主题。

语言用 `locale()` 判断，像示例那样按前缀选词条。manifest 里的 `title` 不会自动翻译。

## 手机与平板

为桌面端构建的 bundle 原样运行在 Web 端和 Android、iOS 完整版里，manifest 条目也是同一个。移动应用像桌面端一样把主题和语言交给界面。

### 视图在移动应用里出现在哪里

| `location` | Android 与 iOS |
|---|---|
| `activity` | 设置里「插件」页的最上面，也能从全局搜索打开 |
| `window` | 插件详情页的**打开** |
| `taskDetail` | 任务详情的一个分段 |
| `settings` | 插件详情页里的一行，在声明式设置上方 |
| `auth` | 插件详情页里的一行，代替内置登录流程 |

`taskMenu` 命令在任务菜单里，`palette` 命令在插件视图的**更多**里（没有可打开的视图时在插件详情页），`flux.ui.toast` 的提示会在应用里显示。

### 控件自己做的适配

在手机和平板上（含它们的浏览器），[控件](#控件)会自行调整。使用鼠标时控件保持紧凑尺寸，只有 `DataTable` 还会适应窄窗口。

- `Button`、`Input`、`Select`、`Tabs`、`Checkbox`、`Switch`（带文字时整行）高度不低于 44。
- `DataTable` 在列和操作放不下时把每行画成一张卡片：第一列作标题，其余列写成「列名 + 值」，操作排在最后。触屏和宽度小于 600 的窗口会这样处理。
- `Alert` 标题换行显示，过长的 `Badge` 文字会省略，不把旁边的内容挤出去。
- `tooltip()` 的文字在触屏上看不到，只放可有可无的补充说明。

控件会编进你的 bundle，更新 SDK 后重新构建才能得到这些适配。

### 需要你自己处理的

- **自己滚动。** 应用把标题栏以下的整块区域交给插件，不替它滚动。内容放进 `Scroll` 或 `List`。里面获得焦点的输入框会自动滚到键盘上方，不用写代码；再加 `keyboardShouldPersistTaps="handled"`，键盘弹出时按钮点一下就生效。
- **按宽度排版。** 横排允许换行（`flexWrap: "wrap"`），对话框写 `width: 360, maxWidth: "100%"` 而不是固定尺寸。运行环境用 NSH 自带接口判断，没有需要另学的 SDK 助手：

  ```tsx
  import { horizontalSizeClass, platform } from "nsh";

  const narrow = () => horizontalSizeClass() === "compact"; // 窄于 600；响应式
  const touch = !platform.desktop; // 手机、平板，含它们的浏览器
  ```

- **没有悬停。** 悬停才出现的内容，必须点按也能拿到。

SDK 仓库里的 `feature-demo` 示例有一个按这些写法做的界面（列表、表单、对话框），附手机宽度下的测试。

### 旧式视图

[可移植视图](/docs/zh/plugins/ui-guide/)由同一套控件绘制，不用改。[桌面脚本](/docs/zh/plugins/desktop-ui-guide/)和在 Web 端一样经兼容层运行：它是按电脑窗口排版的，窄屏上需要横向滚动，应用会在上方注明。

## 权限与网络

界面默认只能做这几件事：`invoke` 自己的 `main`、用 `toast` / `close` / `navigate` / `copy` / `openUrl`，以及访问 `networkHosts` 里的主机。

| 能力 | 不声明 `desktop` | 声明 `desktop` |
|---|---|---|
| `fetch` 访问 `networkHosts` | 可以 | 可以 |
| `call("daemon.*" / "agent.*")` | 不可以 | 可以 |
| 读写本机文件 | 不可以 | 仅桌面端 |
| 读剪贴板 | 不可以 | 可以 |
| 启动进程 | 不可以 | 不可以 |

桌面应用之外，界面能用的东西更少。按最小集合写，就不需要分平台的代码：

| 界面能力 | 桌面应用 | Web 端 | Android 与 iOS |
|---|---|---|---|
| `invoke`、`call`、`toast`、`navigate`、`copy`、`openUrl` | 支持 | 支持 | 支持 |
| `fetch` 访问 `networkHosts` | 支持 | 支持，受 CORS 限制 | 支持 |
| 本机文件（`fs`） | 需要 `desktop` | 不支持 | 不支持 |
| 裸 socket、`WebView`、进程 | 不支持 | 不支持 | 不支持 |

- 缺少能力时会报错，不会悄悄什么都不做：`fs` 与 socket 调用以 `error.code === "ERR_ACCESS_DENIED"` reject，`WebView.available()` 返回 `false`。文件操作放在 `main`（`flux.fs`），界面经 `invoke` 调用，任何客户端都能用。
- 打开链接和写剪贴板用 `fluxdown-plugin-sdk/nsh` 的 `openUrl`、`copy`，不要用 NSH 自带模块。

- 访问网络要先列主机：`"nsh": { "entry": "…", "networkHosts": ["api.github.com"] }`。新增主机需要用户重新授权。Web 端的请求还受浏览器 CORS 限制，对方接口要允许跨域。
- 放行的是主机，不限端口。IPv6 字面量（如 `::1`）只在桌面端有效：浏览器的 CSP 不接受 IPv6 字面量，Web 端请改用主机名或 IPv4。
- 读写本机文件与读剪贴板只对运行在本机的插件放开：连着远端主机的桌面端和移动应用不给 NSH 插件这两项能力。
- `desktop` 权限写在顶层 `"permissions": ["desktop"]`。它是**完全信任**级别，只在确实需要时申请，见[权限、授权与审计](/docs/zh/plugins/permissions/)。
- NSH 界面本身不需要 `desktop` 权限。

## 视图位置、多个界面与资源

`location` 可以是 `activity`、`settings`、`taskDetail`、`auth` 或 `window`。`window` 视图在桌面端从插件行打开，在移动应用里从插件详情页打开；Web 端没有入口。视图规则见 [Manifest 参考](/docs/zh/plugins/manifest/#contributes)。

再加一个界面：写 `src/ui/settings.tsx`，在配置的 `nsh` 里加 `"ui/settings/bundle.js": "src/ui/settings.tsx"`，再在 manifest 里加一个视图，`nsh.entry` 指向它。

图片等资源直接 `import`，编译时放进入口旁的 `assets/`：

```tsx
import logo from "./logo.png";
// <Image src={logo} style={{ width: 32, height: 32 }} />
```

每个入口目录合计不超过 4 MiB、512 个文件、8 级（含文件名），超出后 Web 端、移动应用和连接远端主机的桌面端打不开界面；`fluxdown-plugin build` / `validate` 与插件索引准入会直接拒绝。整个插件包的上限见[打包与插件市场](/docs/zh/plugins/packaging/)。

## 调试

- **改代码。** `npm run dev` 监听源码并重建 `dist/`。重建完在插件行点**重新加载**，打开着的界面会换成新版本。改了 `fluxdown-plugin.config.json` 要重启 `dev`。
- **类型检查。** `nsh check src/ui`（`npm run check` 会一起检查 `main`）。
- **无界面测试。** `nsh test src/ui`。`open` 的 `host.params` 和 `host.handlers` 用来模拟 FluxDown，见上面的测试示例。
- **运行时错误。** 界面起不来或停止时，原处显示错误和**重新打开**按钮。桌面端的界面错误写进应用日志（**打开日志目录**）。`main` 的日志在 daemon 日志里，见[调试与排错](/docs/zh/plugins/debugging/)。
- **审计日志。** 界面启动（`desktop.load`）、`invoke`（`desktop.invoke`）和 `call`（`desktop.call`，含被拒绝的）都记在[审计日志](/docs/zh/plugins/permissions/#审计日志)里。

## 常见错误

| 现象 | 原因与处理 |
|---|---|
| ``NSH interfaces need the `nsh` command line`` | 没装 `nsh` 或不在 `PATH`。 |
| `nsh key 'x' must look like 'ui/<view>/bundle.js'` | 配置里 `nsh` 的键要以目录加 `bundle.js` 结尾。 |
| `声明 nsh 视图时 minAppVersion 至少为 0.6.15` | 提高 `minAppVersion`。 |
| `nsh entry '…' 须放在子目录中` | `entry` 不能在包根目录。 |
| `包内缺少文件 '…'` | manifest 的 `nsh.entry` 和配置里的键不一致。 |
| ``fluxdown.call: … is not allowed`` 或 `requires the desktop permission` | 没有 `desktop` 权限，或方法不是 `daemon.*` / `agent.*`。 |
| `fluxdown.navigate: unknown target …` | 目标不是内置页面或本插件的 `activity` 视图。 |
| `invoke` reject | 插件没有 `main`、没注册该名字、插件已停用，或函数抛错。 |
| `fetch` 失败 | 主机没写进 `networkHosts`（重定向目标也要列）；Web 端还要检查 CORS。 |
| 改了数据界面不变 | 值在组件函数体里读了一次。改到 JSX 或函数里读。 |

## 下一步

- [TypeScript 项目](/docs/zh/plugins/typescript-project/)：加上 resolver、hook 和设置。
- [SDK 与 CLI](/docs/zh/plugins/sdk/)、[Manifest 参考](/docs/zh/plugins/manifest/)、[权限](/docs/zh/plugins/permissions/)。
- [打包与插件市场](/docs/zh/plugins/packaging/)。
