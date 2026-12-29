---
title: Plugin Interfaces
description: Write one plugin interface in TSX (NSH) for desktop, web and phones, from project creation to packaging, with the app API, controls, theming, permissions and debugging.
section: plugins
order: 3.5
---

New plugins write their interface with **NSH**: one TSX source compiles to a single `bundle.js`, and the desktop app, the web client and the mobile apps run the same file. Use `fluxdown-plugin-sdk/nsh` to talk to FluxDown and `fluxdown-plugin-sdk/nsh/ui` for controls that follow the theme.

| | Desktop | Web | Android and iOS (full edition) |
|---|---|---|---|
| NSH interfaces | Yes | Yes | Yes |

The same file runs everywhere; there is no separate mobile build. What to watch for on a small touch screen is in [Phones and tablets](#phones-and-tablets). The store editions of the mobile apps do not include plugins.

Maintaining an older plugin? [Portable views](/docs/en/plugins/ui-guide/) and [desktop scripts](/docs/en/plugins/desktop-ui-guide/) still work, but new plugins should not use them.

## Requirements

- Node.js 20 or newer.
- The NSH 0.11 command line, `nsh`. Download it from the [NSH releases page](https://github.com/longbridge/nsh/releases) and put it on your `PATH`; `nsh --version` should print the version.
- FluxDown 0.6.15 or newer.

## 1. Create a project

```bash
npx fluxdown-plugin-sdk create link-shelf --identity me@link-shelf --name "Link Shelf"
cd link-shelf
npm install
```

```
link-shelf/
├── manifest.json                  plugin declaration
├── fluxdown-plugin.config.json    which source builds which file
├── package.json                   scripts: build, validate, pack, dev, check
├── tsconfig.json                  type check for the main script
└── src/
    ├── env.d.ts                   types for the global flux
    ├── main.ts                    background script: data and commands
    └── ui/
        ├── nsh.json               NSH project configuration
        ├── tsconfig.json          type configuration for the interface
        └── dashboard.tsx          the interface
```

A plugin has two halves:

- **`src/main.ts`** runs in FluxDown's background service. It stores data, calls `flux.*` and offers functions with `flux.rpc.handle`.
- **`src/ui/*.tsx`** runs in the client. It only displays and reacts, and calls those functions with `invoke`.

### Adding an NSH interface to an existing project

When you move over from a legacy approach you don't run `create` again; add the pieces below to your project (the example is an interface in `src/ui/dashboard.tsx`). A plugin that is not built with the SDK yet (a hand-written `main.js`) is easiest to move by creating a project with `create` and bringing the manifest and scripts over.

1. Upgrade the SDK: `npm install fluxdown-plugin-sdk@^0.8.0`.
2. Add `src/ui/nsh.json`. `name` is the plugin name, `id` a unique identifier of this interface project (reverse-domain style) and `entry` one interface file:

   ```json
   {
     "name": "Link Shelf",
     "id": "com.fluxdown.plugin.me-link-shelf",
     "entry": "dashboard.tsx",
     "nsh": ">=0.11, <0.12",
     "capabilities": { "host": ["fluxdown.*"] }
   }
   ```

3. Add `src/ui/tsconfig.json`. `nsh check` generates the `.nsh/` it refers to; add `.nsh/` to `.gitignore`:

   ```json
   {
     "extends": "./.nsh/tsconfig.json",
     "include": ["**/*.ts", "**/*.tsx"]
   }
   ```

4. Add `"exclude": ["src/ui"]` to the root `tsconfig.json`. Only the configuration from the previous step can type-check the interface; without this `tsc` reports a series of `Cannot find module 'nsh'` errors.
5. Add `"nsh": { "ui/dashboard/bundle.js": "src/ui/dashboard.tsx" }` to `fluxdown-plugin.config.json`, and declare the view as in [section 2](#2-manifest-and-build-configuration).
6. Make the check script in `package.json` cover the interface: `"check": "tsc --noEmit && nsh check src/ui"`.

Before you publish: FluxDown 0.6.14 and earlier, and `0.6.15-rc.1`, do not support `nsh`, and their plugin market does not compare `minAppVersion`. Those users are still offered your new version with the NSH interface, and installing or updating fails (an installed older version stays).

## 2. Manifest and build configuration

This is how the generated `manifest.json` declares the view:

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

| `nsh` field | Meaning |
|---|---|
| `entry` | The compiled file, ending in `.js`, inside a subdirectory. That whole directory (including `assets/`) is sent to the client. |
| `networkHosts` | Hosts the interface may reach, at most 64. Lowercase host names or IPs, without scheme, port or wildcard. |
| `width`, `height` | Only for `location: "window"`, in logical pixels (240–4096). |

Set `minAppVersion` to at least `0.6.15`: earlier versions do not know `nsh` and reject the whole plugin (their market still offers it, see the end of [Adding an NSH interface to an existing project](#adding-an-nsh-interface-to-an-existing-project)).

`fluxdown-plugin.config.json` says what to build:

```json
{
  "entries": { "main.js": "src/main.ts" },
  "nsh": { "ui/dashboard/bundle.js": "src/ui/dashboard.tsx" },
  "assets": []
}
```

The key under `nsh` is the manifest `entry` and must look like `<directory>/bundle.js`. Give each interface its own directory.

## 3. Write an interface

Build a link shelf: add, open, copy and remove links, in English or Chinese following the app language.

Replace `src/main.ts`:

```ts
import { defineMain } from "fluxdown-plugin-sdk/runtime";

defineMain((flux) => {
  const read = async (): Promise<string[]> => JSON.parse((await flux.storage.get("links")) ?? "[]");
  const write = async (links: string[]) => {
    await flux.storage.set("links", JSON.stringify(links));
    return links;
  };

  // The interface calls these with invoke(name, args).
  flux.rpc.handle("list", read);
  flux.rpc.handle("add", async (url) => write([...new Set([...(await read()), String(url)])]));
  flux.rpc.handle("remove", async (url) => write((await read()).filter((link) => link !== url)));

  flux.commands.register("hello", async () => {
    flux.ui.toast("info", `${(await read()).length} links saved`);
  });
});
```

Replace `src/ui/dashboard.tsx`:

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
// Reads locale(), so every place that calls it follows the app language.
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

Optional: `src/ui/dashboard.test.tsx` tests the interface without opening FluxDown.

```tsx
import { expect, open, test } from "nsh/test";

test("adds a link, copies it and removes it", async () => {
  let links: string[] = [];
  const app = await open("./dashboard.tsx", {
    host: {
      // What FluxDown passes to the interface at start.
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
      // Stands in for FluxDown and for the functions in main.ts.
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

## 4. Check, install, pack

```bash
npm run check        # tsc checks main, nsh check checks the interface
nsh test src/ui      # run the interface tests
npm run build        # compile into dist/ and validate
```

Install it in FluxDown: open **Settings → Extensions → Plugins**, turn on **developer mode**, and choose **`dist/`** under **Install from directory (developer mode)**. **Link Shelf** appears in the activity bar.

Pack it:

```bash
npm run pack         # writes me@link-shelf-0.1.0.fxplug
```

`build` does not type-check, so run `npm run check` before packing.

## Writing NSH

- **A component function runs once.** Keep changing values in `signal()` and read them in JSX (`{count()}`, `rows={links()}`) so the screen updates. A value read in the function body is a snapshot.
- **`theme()` and `locale()` are reactive.** Call them in JSX or in a function and the interface updates in place when the theme or language changes.
- **Elements come from `nsh`.** `View`, `Text`, `Image`, `Scroll`, `List` and more; use `List` for long lists. Unstyled dialogs, menus and the like are in `nsh/base`; see [Building complex interfaces](#building-complex-interfaces). There is no DOM, no `localStorage` and no npm UI library.
- **Keep persistent data in `main`.** Interface state is gone when the view closes; read and write `flux.storage` through `invoke`.
- **`main` cannot push data to the interface.** For live content, call `invoke` on a `setInterval` timer.

The [NSH documentation](https://nsh.dev) covers the rest.

## App API

Import from `fluxdown-plugin-sdk/nsh`.

| API | What it does |
|---|---|
| `identity()` | The plugin identity, such as `me@link-shelf`. |
| `view()` | The view `id` from the manifest. Use it when one bundle serves several views. |
| `taskId()` | The task of a `taskDetail` view; `null` elsewhere. |
| `locale()` | The interface language (`en`, `zh-CN`, …). Reactive. |
| `themeTokens()` | FluxDown's raw theme `{ revision, dark, tokens }`. Reactive. For everyday colors and sizes use `theme()`. |
| `invoke<T>(name, args?)` | Calls a function `main` registered with `flux.rpc.handle(name, …)`. Arguments and result must be JSON-serialisable. Rejects on failure. |
| `call<T>(method, args?)` | Calls a FluxDown method, `daemon.*` and `agent.*` only; needs the `desktop` permission. Rejects on failure. |
| `toast(level, text)` | Shows a notification. `level`: `info`, `success`, `warning`, `error`. |
| `close()` | Closes the window or dialog holding the interface and returns `true`; in an embedded page it does nothing and returns `false`. |
| `navigate(target)` | Opens a page: `"downloads"`, `"rss"`, `"webhooks"` or `{ view: "<id>" }` (an `activity` view of this plugin). Throws for an unknown target. |
| `copy(text)` | Writes to the clipboard. |
| `openUrl(url)` | Opens an `http`, `https` or `mailto` link outside FluxDown. |
| `mountView(content)` | Mounts the interface on FluxDown's background. Call it once per entry. |
| Types `ThemeSnapshot`, `ToastLevel` | The theme snapshot and notification levels. |

Functions called by `invoke` run one at a time in `main`, each within 2 s of CPU and 30 s of wall time. When a function throws, `invoke` rejects with the same `message` (up to 1000 characters), so you can show it to the user. In every other case, including a function stopped at the time or memory limit, `error.message` is JSON with a `code` (`internal` when stopped); after a stop, whatever `main` kept in memory is gone.

## Controls

Import from `fluxdown-plugin-sdk/nsh/ui`. They follow the FluxDown theme. Props marked `?` are optional.

| Control | Props |
|---|---|
| `Button` | `label`, `onPress`, `variant?` (`primary`, `outline` (default), `ghost`, `danger`), `size?` (`md`, `sm`), `disabled?`, `loading?`, `color?`, `style?` |
| `Input` | `value`, `onChange`, `accessibilityLabel`, `placeholder?`, `onSubmit?`, `onFocus?`, `onBlur?`, `masked?`, `numeric?`, `disabled?`, `rows?` (makes it multi-line) |
| `Checkbox`, `Switch` | `checked`, `onChange`, `label?`, `disabled?`, `accessibilityLabel?` |
| `Select` | `value`, `options` (`{ value, label }[]`), `onChange`, `accessibilityLabel`, `placeholder?`, `disabled?` |
| `Tabs` | `items` (`{ value, label }[]`), `value`, `onChange`, `accessibilityLabel`. Draws the tab strip only; render the content yourself. |
| `DataTable` | `columns` (`{ key, title, width? }[]`), `rows`, `rowKey`, `cell(row, column, stacked)`, `accessibilityLabel`, `actions?` (`{ width, render(row) }`), `onRowPress?`, `empty?`, `maxVisibleRows?` (default 12). `row` and `column` are functions; call them to read the value. `stacked` is `true` when the row is drawn as a card on a small screen. |
| `Badge` | `text`, `color` |
| `Alert` | `tone` (`info`, `success`, `warning`, `danger`), `text`, `title?` |
| `Progress` | `value` (0–1, `null` for indeterminate), `accessibilityLabel` |
| `Spinner` | `size?`, `color?`, `accessibilityLabel?` |
| `Icon` | `name` (a key of `ICONS`: `check`, `chevronDown`, `circleCheck`, `circleX`, `info`, `triangleAlert`), `color`, `size?` |
| `tooltip(text)` | Builds the `tooltip` prop of any element: `<View tooltip={tooltip("Help")}>` |

Controls are controlled: your signal decides `value` or `checked`, so update it in `onChange`. Most controls also take `testID` for tests.

## Building complex interfaces

A plugin interface is an ordinary NSH app: FluxDown runs your components directly on desktop, web and mobile, and no fixed set of nodes limits the layout. Three layers of components mix freely:

| Import | What it gives you | Styling |
|---|---|---|
| `fluxdown-plugin-sdk/nsh/ui` | FluxDown's everyday [controls](#controls), written in NSH | Follows the theme |
| `nsh/base` | NSH's `Dialog`, `Sheet`, `Popover`, `Menu`, `Select`, `Combobox`, `DatePicker`, `Command` and more, with focus, keyboard and dismissal handled; chart parts in `nsh/base/plot` | None; pass `style` or `class` to every part |
| `nsh` | `View`, `Text`, `Image`, `Scroll`, `List`, `Canvas`, gestures and animation | None |

Start with the first layer and go down a layer only for what it lacks. Split a large interface into files as usual; the build follows relative imports and bundles them into the one entry.

A chart, from the parts in `nsh/base/plot`:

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

A dialog, with the behavior from `nsh/base` and the look from `theme()`:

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

Use them like any component. `<If>` creates the dialog each time it opens, so its draft starts from the current name:

```tsx
<WeekChart days={days()} />
<If when={renaming()}>
  <RenameDialog open name={name()} onClose={() => renaming.set(false)} onRename={name.set} />
</If>
```

Know the limits before you design:

- **No web libraries.** React, Ant Design, ECharts and anything else that needs a DOM do not run. Draw with the layers above.
- **No embedded web pages.** `WebView` is not available; open pages with `openUrl`.
- **No push from `main`.** Poll with `invoke` for live data, and stop the timer with `cleanup` when the component goes away.
- **Long lists need `List`.** It creates only the visible rows; `Scroll` with thousands of children does not.
- **Every entry has a size limit.** See [Locations, more views and assets](#locations-more-views-and-assets).

## Theme and language

`theme()` returns the current look and updates when FluxDown's theme changes:

| Field | Content |
|---|---|
| `dark` | Whether the theme is dark |
| `color` | `background`, `foreground`, `surface`, `primary`, `secondary`, `muted`, `mutedForeground`, `accent`, `destructive`, `border`, `input`, `ring`, `success`, `warning`, `info`, `hairline`, `rowHover`, `accentText`, `progressTrack`, `progressFill` and more |
| `space` | `none`, `xxs`, `xs`, `sm`, `md`, `lg`, `xl`, `xxl` |
| `radius` | `sm`, `md`, `lg` |
| `text` | `caption`, `xs`, `sm`, `md`, `lg`, `xl` (each with `fontSize` and `lineHeight`; spread into `style`) |
| `mono` | Monospace font name |
| `control`, `check` | Control height and checkbox size |

`withAlpha(color, alpha)` is exported too. Use these values instead of hard-coded colors so the interface follows light, dark and custom themes. NSH's semantic classes (such as `bg-background` and `text-muted-foreground`) follow the theme as well.

Pick strings by `locale()`, matching a prefix as the example does. The manifest `title` is not translated.

## Phones and tablets

The bundle you build for the desktop app also runs in the Web UI and in the full edition of the Android and iOS apps, with the same manifest entry. The apps pass in the theme and language as the desktop does.

### Where views appear in the mobile apps

| `location` | Android and iOS |
|---|---|
| `activity` | Listed at the top of the Plugins page in Settings and in global search |
| `window` | **Open** on the plugin's page |
| `taskDetail` | A segment of the task details |
| `settings` | A row on the plugin's page, above the declared settings |
| `auth` | A row on the plugin's page, in place of the built-in login |

`taskMenu` commands are in the task menu, `palette` commands are under **More** on the plugin's view (on the plugin's page if it has no view to open), and `flux.ui.toast` messages appear in the app.

### What the controls do by themselves

On phones and tablets, including their browsers, the [controls](#controls) adapt. With a mouse the controls keep their compact size; only `DataTable` also adapts to narrow windows.

- `Button`, `Input`, `Select`, `Tabs`, `Checkbox` and `Switch` (the whole labelled row) are at least 44 high.
- `DataTable` draws each row as a card when its columns and actions do not fit: the first column is the title, the others read as name and value, and the actions come last. This happens on touch screens and in windows narrower than 600.
- `Alert` titles wrap and long `Badge` text is shortened instead of pushing its neighbors out.
- `tooltip()` text never shows on a touch screen. Put only optional help there.

The controls are compiled into your bundle, so update the SDK and rebuild to get these.

### What is up to you

- **Scroll the view yourself.** The app gives the plugin the whole area below its title bar and does not scroll it. Put the content in a `Scroll` or a `List`. A focused input inside one is scrolled above the keyboard without any code; add `keyboardShouldPersistTaps="handled"` so buttons react while the keyboard is open.
- **Lay out by width.** Let rows wrap (`flexWrap: "wrap"`) and give dialogs `width: 360, maxWidth: "100%"` rather than a fixed size. NSH tells you what you are running on; there is no SDK helper to learn:

  ```tsx
  import { horizontalSizeClass, platform } from "nsh";

  const narrow = () => horizontalSizeClass() === "compact"; // narrower than 600; reactive
  const touch = !platform.desktop; // phones and tablets, including their browsers
  ```

- **No hover.** Anything that appears on hover must also be reachable by pressing.

The `feature-demo` example in the SDK repository has an interface with a list, a form and dialogs written this way, plus a test at phone width.

### Older kinds of view

[Portable views](/docs/en/plugins/ui-guide/) are drawn by the same controls and need no change. A [desktop script](/docs/en/plugins/desktop-ui-guide/) runs through the compatibility layer, as on the web: it was laid out for a computer window, so on a narrow screen it scrolls sideways and the app says so above it.

## Permissions and network

By default an interface can only `invoke` its own `main`, use `toast` / `close` / `navigate` / `copy` / `openUrl`, and reach the hosts in `networkHosts`.

| Capability | Without `desktop` | With `desktop` |
|---|---|---|
| `fetch` to `networkHosts` | Yes | Yes |
| `call("daemon.*" / "agent.*")` | No | Yes |
| Read and write local files | No | Desktop app only |
| Read the clipboard | No | Yes |
| Run processes | No | No |

The interface has less to work with outside the desktop app. Write for the smallest set and you need no per-platform code:

| Interface capability | Desktop app | Web UI | Android and iOS |
|---|---|---|---|
| `invoke`, `call`, `toast`, `navigate`, `copy`, `openUrl` | Yes | Yes | Yes |
| `fetch` to `networkHosts` | Yes | Yes, subject to CORS | Yes |
| Local files (`fs`) | With `desktop` | No | No |
| Raw sockets, `WebView`, processes | No | No | No |

- A missing capability is an error, never a silent no-op: `fs` and socket calls reject with `error.code === "ERR_ACCESS_DENIED"`, and `WebView.available()` resolves `false`. File work belongs in `main` (`flux.fs`), reached through `invoke`; it then works from every client.
- Use `openUrl` and `copy` from `fluxdown-plugin-sdk/nsh` rather than NSH's own modules.

- List hosts before using the network: `"nsh": { "entry": "…", "networkHosts": ["api.github.com"] }`. New hosts need the user's consent again. On the web the browser's CORS rules also apply, so the server must allow cross-origin requests.
- A listed host is allowed on any port. IPv6 literals (such as `::1`) work only in the desktop app: the browser's CSP does not accept them, so use a host name or IPv4 for the Web UI.
- Local files and clipboard reads are only opened to a plugin running on the same machine: a desktop or mobile app connected to a remote host gives NSH plugins neither.
- Declare the permission at the top level: `"permissions": ["desktop"]`. It is **full trust**; ask for it only when you need it. See [Permissions, Consent & Audit](/docs/en/plugins/permissions/).
- An NSH interface by itself does not need the `desktop` permission.

## Locations, more views and assets

`location` can be `activity`, `settings`, `taskDetail`, `auth` or `window`. A `window` view opens from the plugin row in the desktop app and from the plugin's page in the mobile apps; the Web UI has no entry for it. See the [Manifest Reference](/docs/en/plugins/manifest/#contributes) for view rules.

To add another interface, write `src/ui/settings.tsx`, add `"ui/settings/bundle.js": "src/ui/settings.tsx"` under `nsh` in the configuration, and add a manifest view whose `nsh.entry` points to it.

`import` images and other assets directly; the build puts them in `assets/` beside the entry:

```tsx
import logo from "./logo.png";
// <Image src={logo} style={{ width: 32, height: 32 }} />
```

Each entry directory may hold at most 4 MiB, 512 files and 8 levels (counting the file name); above that the web client, the mobile apps and a desktop app connected to a remote host cannot open the interface, so `fluxdown-plugin build` / `validate` and the plugin index reject the package. For whole-package limits see [Packaging & Plugin Market](/docs/en/plugins/packaging/).

## Debugging

- **Edit.** `npm run dev` watches sources and rebuilds `dist/`. After a rebuild, click **Reload** on the plugin row; open views switch to the new version. Restart `dev` after changing `fluxdown-plugin.config.json`.
- **Type check.** `nsh check src/ui` (`npm run check` also checks `main`).
- **Headless tests.** `nsh test src/ui`. `host.params` and `host.handlers` of `open` play FluxDown, as in the test above.
- **Runtime errors.** An interface that cannot start or stops shows the error in place with a **Reopen** button. The desktop app writes interface errors to its own log (**Open log folder**). `main` logs to the daemon log; see [Debugging & Troubleshooting](/docs/en/plugins/debugging/).
- **Audit log.** Interface starts (`desktop.load`), `invoke` (`desktop.invoke`) and `call` (`desktop.call`, including denied ones) appear in the [audit log](/docs/en/plugins/permissions/#audit-log).

## Common errors

| Symptom | Cause and fix |
|---|---|
| ``NSH interfaces need the `nsh` command line`` | `nsh` is missing or not on `PATH`. |
| `nsh key 'x' must look like 'ui/<view>/bundle.js'` | A key under `nsh` in the configuration must be a directory plus `bundle.js`. |
| `声明 nsh 视图时 minAppVersion 至少为 0.6.15` | "A view with `nsh` needs `minAppVersion` 0.6.15 or newer." Raise it. |
| `nsh entry '…' 须放在子目录中` | The `entry` must not sit at the package root. |
| `包内缺少文件 '…'` | "File missing from package": the manifest `nsh.entry` and the configuration key differ. |
| ``fluxdown.call: … is not allowed`` or `requires the desktop permission` | No `desktop` permission, or the method is not `daemon.*` / `agent.*`. |
| `fluxdown.navigate: unknown target …` | The target is not a built-in page or an `activity` view of this plugin. |
| `invoke` rejects | No `main`, the name is not registered, the plugin is disabled, or the function threw. |
| `fetch` fails | The host is not in `networkHosts` (redirect targets too); on the web also check CORS. |
| Data changes but the screen does not | The value was read once in the component body. Read it in JSX or a function. |

## Next

- [TypeScript Project](/docs/en/plugins/typescript-project/): add a resolver, a hook and settings.
- [SDK & CLI](/docs/en/plugins/sdk/), [Manifest Reference](/docs/en/plugins/manifest/), [Permissions](/docs/en/plugins/permissions/).
- [Packaging & Plugin Market](/docs/en/plugins/packaging/).
