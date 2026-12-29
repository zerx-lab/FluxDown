# fluxdown-plugin-sdk

TypeScript types, the app API and themed controls for plugin interfaces (NSH), the manifest validator and a CLI for building [FluxDown](https://fluxdown.com) plugins.

## Quick start

```bash
npx fluxdown-plugin-sdk create my-plugin --identity me@my-plugin --name "My Plugin"
cd my-plugin
npm install        # or: bun install
npm run pack       # → me@my-plugin-0.1.0.fxplug
```

Building plugin interfaces needs the NSH 0.11 command line, `nsh`, on your `PATH` ([download](https://github.com/longbridge/nsh/releases)). The template has one activity-bar interface (`src/ui/dashboard.tsx`, a counter), a resident `main` script and one command. It needs FluxDown 0.6.15 or newer.

To try it in FluxDown: run `npm run build`, open **Settings → Extensions → Plugins**, turn **Dev mode** on, choose the project's `dist/` folder under **Install from directory (dev mode)** and press **Install**. Then run `npm run dev` so every save rebuilds `dist/`. After changing `manifest.json`, `main` or an interface, press **Reload** on the plugin row.

## Plugin interfaces

A view with `"nsh": { "entry": "ui/dashboard/bundle.js" }` in `manifest.json` is one TSX program. The same `bundle.js` runs on the desktop app, the Web UI and the full edition of the Android and iOS apps; there is no separate mobile build.

```tsx
import { signal, Text, View } from "nsh";
import { invoke, mountView } from "fluxdown-plugin-sdk/nsh";
import { Button, theme } from "fluxdown-plugin-sdk/nsh/ui";

function App() {
  const count = signal(0);
  void invoke<number>("count").then((value) => count.set(value));
  return (
    <View style={{ padding: theme().space.lg, gap: theme().space.md, alignItems: "flex-start" }}>
      <Text style={{ color: theme().color.foreground }}>Count: {count()}</Text>
      <Button label="Add one" onPress={() => void invoke<number>("add").then((value) => count.set(value))} />
    </View>
  );
}

mountView(() => <App />);
```

`invoke` calls a function `main` registered with `flux.rpc.handle`; when that function throws, `invoke` rejects with the same message. Without the `desktop` permission an interface can only do that and reach the `networkHosts` it declares.

Interfaces run as NSH apps, so the themed controls mix with NSH's own components: `nsh/base` (dialogs, menus, pickers; unstyled), `nsh/base/plot` (charts) and `nsh` (lists, canvas, gestures). DOM libraries such as React do not run. See [Building complex interfaces](https://fluxdown.com/docs/en/plugins/interface/#building-complex-interfaces).

Scripts written for older SDKs keep working: plugins with `desktop` or portable views need no change and no rebuild.

### Phones and tablets

On touch devices the SDK controls adapt by themselves: controls are at least 44 high, and `DataTable` turns rows that do not fit into cards (also in desktop windows narrower than 600). They are compiled into your bundle, so rebuild after updating the SDK. In your own layout:

- Scroll the view yourself (`Scroll` or `List`); NSH keeps a focused input above the keyboard.
- Lay out by width with `horizontalSizeClass()` from `nsh` (`"compact"` is narrower than 600), and tell touch from mouse with `platform.desktop`.
- Do not rely on hover; `tooltip()` text never shows on a touch screen.

Phones have no `fs`, raw sockets or `WebView`: those calls fail with `ERR_ACCESS_DENIED` (`WebView.available()` resolves `false`), never silently. The Web UI is the same. Do file work in `main` (`flux.fs`) and reach it with `invoke`.

`examples/feature-demo/src/ui/panel.tsx` is a worked example with a list, a form, dialogs, theme and language, and a test at phone width. See [Phones and tablets](https://fluxdown.com/docs/en/plugins/interface/#phones-and-tablets).

## FFmpeg and yt-dlp in `main`

With the `ffmpeg` and `tasks` permissions, `main` can process finished tasks: pass the task as `taskId` to `flux.ffmpeg.run`, `flux.ffprobe.run` or `flux.task.recordArtifact`. `flux.ytdlp` needs only the `ytdlp` permission.

```ts
defineMain((flux) => {
  flux.rpc.handle("remux", (args) => {
    const { taskId, input, output } = args as { taskId: string; input: string; output: string };
    // Not awaited: a call into `main` has 30 seconds, the conversion may take longer.
    flux.ffmpeg!.run({ taskId, args: ["-n", "-i", `./${input}`, "-c", "copy", `./${output}`], timeoutMs: 1_800_000 }).then(
      ({ code, stderr }) => {
        // Newer FFmpeg also exits with 0 when -n skips an existing file.
        const ok = code === 0 && !stderr.includes("already exists");
        flux.ui.toast(ok ? "success" : "error", ok ? output : stderr.slice(-200));
      },
      (error) => flux.ui.toast("error", String(error)),
    );
  });
});
```

Android can install both tools; iPhone and iPad cannot run them, so check `available()` first. `examples/media-tools` is a complete plugin; see the [API reference](https://fluxdown.com/docs/en/plugins/api-reference/#fluxffmpeg) for the rules.

## CLI

| Command | |
|---|---|
| `fluxdown-plugin create <dir> [--identity a@b] [--name "Name"] [--sdk <path>]` | Scaffold a project. |
| `fluxdown-plugin build [dir]` | Bundle entries and interfaces into `dist/`, copy manifest and assets, validate. |
| `fluxdown-plugin validate [dir]` | Validate `dist/` with the engine rules. |
| `fluxdown-plugin pack [dir]` | Build, then zip `dist/` into `<identity>-<version>.fxplug`. |
| `fluxdown-plugin dev [dir]` | Watch and rebuild. |

`npm run check` (in a generated project) type-checks the background scripts and runs `nsh check src/ui`; `build` and `pack` do not type-check.

Configuration lives in `fluxdown-plugin.config.json`:

```json
{
  "entries": { "main.js": "src/main.ts", "resolve.js": "src/resolve.ts" },
  "nsh": { "ui/dashboard/bundle.js": "src/ui/dashboard.tsx" },
  "assets": ["rules.json"]
}
```

`entries` are bundled as classic ES2022 IIFE scripts (no `import`/`export` survive); `nsh` entries are compiled by `nsh` (output `<directory>/bundle.js`, with `assets/` next to it); `assets` are copied verbatim. A legacy `desktop` key still bundles GPUI Shell scripts as ES modules with the desktop host modules external.

## Package exports

| Import | Contents |
|---|---|
| `fluxdown-plugin-sdk` | Types (`flux`, view nodes, entry contexts, theme tokens) and the manifest API. |
| `fluxdown-plugin-sdk/manifest` | Zero-dependency `validatePackage` (every install check: manifest, limits, sniff pack, view icons, page scripts and archive entries), `reviewOf`, `validateManifest`, `riskOf`, `networkHostsOf`, `VALID_PERMISSIONS`. The plugin index admits packages with the published copy of this file. |
| `fluxdown-plugin-sdk/runtime` | `defineResolver`, `defineHooks`, `defineInterceptors`, `defineAuth`, `defineSubscription`, `defineArchive`, `defineMain`. `defineInterceptors({ prepare, refresh, probed, selectVariant, selectPeriod, segments, liveSegments, remux, finalize, failed })` installs the single `intercept(ctx)` entry (requires the `intercept` permission and a manifest `interceptors` block). `defineArchive((ctx: ArchiveContext) => ({ folderName }) \| null \| undefined)` installs `globalThis.archive` (sync or async; manifest `contributes.archive` plus the `archive` permission); the archive script only has `flux.settings`, `flux.logger` and `console`. |
| `fluxdown-plugin-sdk/nsh` | The app API for plugin interfaces: `invoke`, `call`, `toast`, `mountView`, `locale`, `theme` and more. |
| `fluxdown-plugin-sdk/nsh/ui` | Themed controls: `Button`, `Input`, `Switch`, `Checkbox`, `Select`, `Tabs`, `Progress`, `Badge`, `Alert`, `Spinner`, `Icon`, `DataTable`, `tooltip`. |
| `fluxdown-plugin-sdk/ui/jsx-runtime` | JSX runtime for legacy portable views; set `"jsxImportSource": "fluxdown-plugin-sdk/ui"`. |
| `fluxdown-plugin-sdk/types/desktop` | Declarations for legacy desktop UI scripts (generated by the desktop runtime). |
| `fluxdown-plugin-sdk/types/page` | Declarations for page scripts (`contributes.pageScripts`). |

Full documentation: [Plugin Interfaces](https://fluxdown.com/docs/en/plugins/interface/), [SDK & CLI](https://fluxdown.com/docs/en/plugins/sdk/), [Views](https://fluxdown.com/docs/en/plugins/views/), [Permissions](https://fluxdown.com/docs/en/plugins/permissions/).

## Working on the SDK

```bash
bun install
bun run gen          # regenerate src/types/view.d.ts and theme.d.ts
bun run gen:check    # fail if the generated files are stale
bun run typecheck
bun test             # includes the shared manifest fixtures used by the Rust engine
bun run build
```

The plugin index vendors `dist/manifest.mjs` from the **published** npm package (its `sync-validator` workflow picks up each release), so a rule change reaches the index by releasing the SDK (`plugin-sdk-v*` tag).

`src/types/view.d.ts` is generated from `native/protocol/src/plugin_view_schema.json`, `src/types/theme.d.ts` from `website-v2/src/lib/gpui-theme/registry.json`, and `types/desktop.d.ts` by the `gen_plugin_typings` example in `crates/plugin_ui`. The manifest tests read `native/engine/src/plugin/fixtures/manifest_cases.json`, the same file the Rust tests use.
