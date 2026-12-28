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

A view with `"nsh": { "entry": "ui/dashboard/bundle.js" }` in `manifest.json` is one TSX program that runs on the desktop app and the Web UI:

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

`invoke` calls a function `main` registered with `flux.rpc.handle`. Without the `desktop` permission an interface can only do that and reach the `networkHosts` it declares.

Interfaces run as NSH apps, so the themed controls mix with NSH's own components: `nsh/base` (dialogs, menus, pickers; unstyled), `nsh/base/plot` (charts) and `nsh` (lists, canvas, gestures). DOM libraries such as React do not run. See [Building complex interfaces](https://fluxdown.com/docs/en/plugins/interface/#building-complex-interfaces).

Scripts written for older SDKs keep working: plugins with `desktop` or portable views need no change and no rebuild.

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
