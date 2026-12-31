---
title: Server Setup
description: Build and run the headless FluxDown server (fluxdown-agent --server + fluxdownd), configure it with environment variables, and expose it safely.
section: headless-server
order: 1
---

The headless server is `fluxdown-agent --server` plus its sibling `fluxdownd` download daemon: no desktop UI, no tray, no file associations. It exposes the same Rust engine (HTTP/HTTPS, FTP, BitTorrent, HLS, DASH) through a Web UI baked into the `fluxdown-agent` executable and a JSON-RPC endpoint (`/rpc`, the same protocol the desktop client uses), so you can run it on a NAS, a home server, or a VPS and manage downloads remotely from a browser. Releases ship **two binaries in one folder** — `fluxdown-agent` (with the Web UI embedded) and `fluxdownd`. Keep them in the same directory: the agent starts `fluxdownd` as a child process, and stops it again on `SIGTERM`/`SIGINT`.

For most deployments the prebuilt Docker image is the easiest path — see [Docker & NAS](/docs/en/headless-server/docker/). This page covers building and running from the workspace source with Cargo, plus configuration that applies to both.

## Build and run

The agent lives in `native/agent` (package `fluxdown_agent`, binary `fluxdown-agent`) and the daemon in `native/daemon` (package `fluxdown_daemon`, binary `fluxdownd`). Build **both** into the same target directory, then start the agent in server mode. From the repository root:

```bash
# Production build (Web UI embedded in the agent via the web-ui feature)
cargo build --release -p fluxdown_agent --features web-ui
cargo build --release -p fluxdown_daemon
# binaries in target/release/: fluxdown-agent and fluxdownd (.exe on Windows)

# Run (default bind [::]:17800, IPv4 + IPv6)
./target/release/fluxdown-agent --server
```

The agent spawns its sibling `fluxdownd`, which opens its own SQLite (or PostgreSQL) database and runs the download engine, while the agent serves the Web UI from bytes embedded in its executable — no separate database server, static file directory, or reverse proxy is required to get started.

## Building the web front end

Only needed when you build the server yourself — official release binaries and Docker images already contain the UI.

The Web UI is a separate SPA in `web/` (React 19 + TanStack, built with [Bun](https://bun.sh)). Its build output is embedded into `fluxdown-agent` **at compile time**, so it must exist *before* you build the agent. The build also needs the [NSH CLI](https://github.com/longbridge/nsh/releases/tag/v0.12.0) on `PATH` — exactly version 0.12.0, it builds the plugin view runtime:

```bash
cd web
bun install
bun run build      # outputs to web/dist

cd ..
cargo build --release -p fluxdown_agent --features web-ui   # embeds web/dist
```

Rebuild the agent after every front-end change — the running binary keeps serving the bytes it was compiled with (or set `FLUXDOWN_WEBROOT` to serve a directory live). Two compile-time knobs:

- `FLUXDOWN_EMBED_WEBROOT` — embed a different directory instead of `web/dist` (used by CI, which builds the SPA in a separate job).
- If the directory is missing or empty, the build still succeeds with a warning; the server then answers browser requests with a `503` page explaining how to fix it, while `/rpc` and the HTTP API keep working normally.

<!-- TODO(screenshot): browser showing the first-run “Initialize FluxDown Server” wizard -->

## Environment variables

Deployment options are read from environment variables at startup. The host's saved log level is an exception.

| Variable | Default | Description |
|---|---|---|
| `FLUXDOWN_BIND` | `[::]:17800` | TCP address the HTTP/WebSocket server listens on. `[::]` accepts both IPv4 and IPv6 (needed for IPv6 DDNS and fnOS FN Connect) and falls back to `0.0.0.0` when the system has no IPv6; an explicit `0.0.0.0:<port>` listens on IPv4 only. |
| `FLUXDOWN_DATA_DIR` | Platform auto-detected (see below) | Root data directory. The daemon/engine data (database, logs) live directly in it; the agent's own state lives in `<root>/agent`. |
| `FLUXDOWN_SAVE_DIR` | unset — platform download directory | Initial default save directory, applied only on first start (seeded, by the daemon, when no `default_save_dir` is stored yet). A directory later chosen in Settings always wins. The Synology package uses it to point at the shared folder picked in the install wizard. |
| `FLUXDOWN_DROP_FOLDER` | unset | Dedicated, read-only inbox on macOS or Linux. Requires `FLUXDOWN_DROP_OUTPUT`. |
| `FLUXDOWN_DROP_OUTPUT` | unset | Fixed writable directory for downloads submitted through the inbox. |
| `FLUXDOWN_DATABASE_URL` | unset — uses a SQLite file inside the data dir | Explicit connection string: `sqlite:/path/to/file.db` or `postgres://user:pass@host/db`. |
| `FLUXDOWN_WEBROOT` | unset — serves the embedded Web UI | Optional override: serve the SPA from this directory instead of the embedded copy (custom front end, or a hot-swapped `bun run build` output). There is **no** implicit `./web` lookup next to the executable. |
| `FLUXDOWN_TOKEN` | unset — first-run Web setup wizard | Optional pre-set management access key (this is the gateway user token the Web UI and API authenticate with). Applied only when no key is stored yet (value is trimmed; must satisfy the key rules below, otherwise ignored with a warning). Use for unattended docker-compose / k8s / CI deploys that skip the wizard. See `FLUXDOWN_TOKEN_FORCE` below to override an existing key instead. |
| `FLUXDOWN_TOKEN_FORCE` | unset — `FLUXDOWN_TOKEN` only seeds an empty key | Truthy value (`1`/`true`/`yes`/`on`) makes `FLUXDOWN_TOKEN` override the stored key on every boot, instead of only when no key is set yet. Use when an orchestrator (Kubernetes Secret, docker-compose env) is the single source of truth for the key and Web UI key changes should not stick across restarts. |
| `FLUXDOWN_ALLOW_LOCAL_PLATFORM` | unset (off) | Allows every authenticated WebSocket client to invoke “open file” / “show in folder” on the server OS. Direct browser connections to literal `localhost` or a loopback address get this capability automatically; public reverse-proxy origins do not. **Leave this unset on remotely accessible servers**: enabling it lets remote users trigger the OS opener for downloaded files. |
| `FLUXDOWN_DEMO` | unset (off) | Truthy value (`1`/`true`/`yes`/`on`) turns on demo mode: only a built-in, generated 64 MiB file can be downloaded. Useful for public demos. |
| `FLUXDOWN_DEMO_URL` | unset (off) | Overrides demo mode's allowed URL with a specific one instead of the built-in generated file. |
| `FLUXDOWN_LANG` | unset (falls back to browser language) | Fallback language reported by `/ping` (`en`/`zh`) for the Web UI's first load. Users who pick a language in their browser always keep their own choice. |
| `FLUXDOWN_MDNS` | on | Device-link mDNS advertisement switch. Set to a falsy value to stop announcing this server on the LAN. |
| `FLUXDOWN_LINK_NAME` | `FluxDown Server` | Device name shown to other FluxDown clients when link discovery is on. |
| `FLUXDOWN_LINK_ADVERTISE_ADDR` | unset (auto-detect) | Overrides the reachable address(es) this server reports to other FluxDown devices when pairing and exchanging device info. Comma-separated `host[:port]` or `http(s)://` URLs (a missing port defaults to the actual listen port). Set it when running in Docker / behind NAT / on a multi-NIC host, where the auto-detected address is an internal one other devices cannot reach — for example `192.168.1.5:8080`. |
| `FLUXDOWN_ANALYTICS` | on | Anonymous usage statistics switch (only active in builds that carry an app key; official builds do). Set to a falsy value to disable. |
| `FLUXDOWN_LOG_LEVEL` | unset | Startup override (`error` / `warn` / `info` / `debug` / `trace`, case-insensitive). A valid `RUST_LOG` directive takes precedence. |

To set a host-wide level, use **Settings → About → Logs** or edit `logging.conf` in the engine data directory (for example, `/data/logging.conf` in Docker). Set `log_level=auto`, `debug`, `info`, `warn`, or `error`. `auto` selects Debug in development builds and Info in release builds. Restart the agent and daemon; refreshing the browser does not apply the change.

When `FLUXDOWN_DATA_DIR` is not set, the data directory is auto-detected the same way the desktop app does:

| Platform | Directory |
|---|---|
| Windows (portable build) | next to the executable |
| Windows (installed) | `%LOCALAPPDATA%\FluxDown\` |
| Linux | `$XDG_DATA_HOME/fluxdown/` |
| macOS | `~/Library/Application Support/fluxdown/` |

For a headless deployment you almost always want to set `FLUXDOWN_DATA_DIR` explicitly to a stable, backed-up path instead of relying on auto-detection.

```bash
FLUXDOWN_BIND=0.0.0.0:8080 \
FLUXDOWN_DATA_DIR=/srv/fluxdown/data \
./fluxdown-agent --server
```

## Authorize Linux folder subscriptions

Stop the service and run these commands as its user with the same data directory and database configuration. Use paths inside the container for container deployments. Input, output and data directories must exist, must not overlap and must not traverse symlinks.

```sh
fluxdownd subscription-folder authorize /srv/inbox /srv/downloads
fluxdownd subscription-folder list
```

Restart the service and select the authorized folder in Web subscriptions. To revoke access, stop the service and run `fluxdownd subscription-folder revoke UUID` with the ID returned by `authorize`. You can list and revoke grants even if a folder is no longer available. The original directory remains authorized after a reboot or remount when its path, inode and creation time remain unchanged. A filesystem without creation times also requires the original device number. FAT, exFAT and ntfs-3g drives cannot prove that they are still the same drive. After one is unplugged and reconnected, or the host reboots, importing stops until you confirm it: check what is on the drive, stop the service, run `fluxdownd subscription-folder confirm UUID`, then start the service again. The grant ID, subscription and history stay the same. Confirming also accepts the current download and data directories, so check those paths too. This check needs Linux 5.15 or later and a readable `/sys`; otherwise such drives cannot be authorized as an input folder. If only the download or data directory is on such a drive, reconnecting it needs no confirmation. Elsewhere, re-authorize if the inode changes or the identity cannot be verified; merely mounting a different disk at the old path does not grant access. Grants from an older build are upgraded only after an exact match to their old identity (including device number); if the device number has already changed, explicitly authorize again.

## Submit downloads through a shared folder

Give **only trusted writers** access: they can trigger requests from this host, including to intranet addresses. Do not submit secrets or private URLs. Back up your data before upgrading. To downgrade, stop the services and restore the backup; older engines do not enforce pending BT decisions.

1. Set both variables above to existing, absolute paths without symlinks. Keep the inbox, output and data directories separate, not nested. Protect their parents. Use a read-only mount or a separate publishing account: the daemon must be able to read but not write the inbox or its files. Reserve the output tree for downloads and do not mount aliases inside it. If the inbox is on a FAT, exFAT or ntfs-3g drive, reconnecting it or rebooting the host stops importing; check the drive, then turn automatic import off and on again to approve it. An inbox on such a drive needs Linux 5.15 or later and does not work on macOS. An output directory on such a drive keeps working after it is reconnected.
2. Restart the service and open **Settings → Downloads → Shared drop folder** in the Web or desktop client. Enable **Import downloads automatically**. Sessions with control access can see the paths, change the switches and rescan, but cannot grant another directory.
3. For torrents and magnets, enable BitTorrent first. Next to **BT file selection rules**, select **Edit**, enable the rules, and enter extensions without dots (for example, `mkv, mp4`) and a minimum size in MiB. An empty include list allows all types. With no exclusions and a minimum of `0`, that selects every file. Keeping subtitles bypasses the include list and minimum size, but never the exclusion list. Select **Save rules**, then turn on **Allow torrents and magnet links** and confirm. Rules apply on this host; enabling them can resume previously authorized imports.
4. In the inbox, write and close a temporary file, then rename it atomically to `links.txt` (UTF-8, one HTTP(S) GET URL or magnet per line) or a `.torrent` file. Publish its SHA-256 digest the same way as `links.txt.ready` or `name.torrent.ready` (64 hexadecimal digits, optional final newline). For example, run this as the writer on macOS:

```sh
printf '%s\n' 'https://example.org/file.zip' > links.tmp
mv links.tmp links.txt
shasum -a 256 links.txt | cut -d ' ' -f 1 > ready.tmp
mv ready.tmp links.txt.ready
```

Import counts describe task creation, not completed downloads. Check Downloads for progress. To match a BT refusal to a scan, compare the source number and, for text lists, the original line number. The source number is based on the filename, not the contents (`printf %s links.txt | shasum -a 256 | cut -c1-12`). If you reused a filename, check the task ID before retrying.

**No files matched?** If no files match or the rules change before selection, the task stops before payload download. Use **Refresh status**, check the rejected task ID, then **Edit** the rules (for example, add `mp4` to an `mkv`-only list). **Save rules** and select **Retry** on the original task. Saving alone does not retry rejected tasks.

Refresh to see results. If an approved directory is temporarily unavailable (including when the host starts before its mount), the watcher retries, waiting from 30 seconds up to 10 minutes between attempts, and recovers automatically once the original directory returns; rescan the drop folder manually to retry at once. Enabled directory-subscription watches retry on the same schedule; refreshing a subscription manually fetches its content once but does not restore the watch any sooner. Healthy watchers do not poll; scheduled subscription refreshes remain independent. If a network mount misses a change, rescan manually. After an inode change or an unverifiable identity, turn off the old drop-folder authorization and explicitly approve the intended directory again; an old authorization is never transferred merely because the path matches. An older drop-folder grant is upgraded only while its original device and inode information still matches. Originals stay in place. Archive old pairs yourself: the inbox allows 2,048 entries, 128 published pairs and 32 MiB total; a list allows 256 KiB, 256 links and 8 KiB per line, a torrent 4 MiB. Split batches above 1,024 candidates. Rescan when one of four in-flight BT imports finishes. A successful submission is remembered per output and complete URL or infohash even after task deletion. To download it again, create a regular task.

## First run: set the access key in the Web UI

Fresh installations enable the compatibility API groups (takeover, aria2, management, MCP), with CORS off by default; only `FLUXDOWN_BIND` determines the listener. While no access key is set, `/download`, `/download/batch`, and `/jsonrpc` (POST/WS upgrade) return HTTP 403 (`setup required: set the access key first`); management and MCP also reject an empty key. aria2 and script takeover are therefore unavailable before first setup. The Web page and `GET /api/v1/setup/status` remain reachable (503 until startup is ready). Headless does not apply desktop LAN/CORS automatic token generation.

Open `http://<server-ip>:17800/`. The login page becomes an **Initialize FluxDown Server** wizard (not a normal sign-in form). Paste the one-time setup code from the agent data directory (see below), enter an access key, confirm it, optionally click the button to random-generate one, optionally check “Remember this device”, then save. You are signed into the main UI immediately — no server restart.

Key rules (enforced the same way in the Web UI and the API):

- ASCII printable characters only (no spaces, no non-ASCII)
- Length 8–128
- Must contain both letters and digits

Once saved, the key is stored in the agent's state (`<data dir>/agent`) and survives restarts as long as the data directory persists. Use it to:

- Sign in to the Web UI (see [Web UI](/docs/en/headless-server/web-ui/)).
- Authenticate management API calls with `Authorization: Bearer <token>` (see [API Overview](/docs/en/api/overview/)).

The setup code is written to a file because NAS users (Synology, QNAP, Unraid, and similar) often cannot see container or package stderr. A secret printed only once to stderr would lock them out. The file is the operator channel; the startup log prints the path and value once as a supplement.

NAS and router packages also expose a copy where users can reach it without a shell (set via `FLUXDOWN_SETUP_CODE_COPY=<path>`; the parent directory must exist, and the agent deletes the copy once setup succeeds): Synology and fnOS write `FluxDown-setup-code.txt` into the download shared folder, QNAP into the `Public` share (`/share/Public`), and OpenWrt shows the code in LuCI next to the access key. The copy is a plain file that inherits its folder's permissions, so anyone who can read that folder can read the code until setup completes. Finish the setup before sharing the folder.

### Unattended deploys

To skip the wizard (docker-compose, Kubernetes, CI), preset the key with `FLUXDOWN_TOKEN`. It is adopted only when the database still has no key, and no setup code is created:

```bash
FLUXDOWN_TOKEN='replace-with-strong-key-2026' ./fluxdown-agent --server
```

To instead force the environment variable to always win — even after someone changes the key from the Web UI — also set `FLUXDOWN_TOKEN_FORCE=1`:

```bash
FLUXDOWN_TOKEN='replace-with-strong-key-2026' FLUXDOWN_TOKEN_FORCE=1 ./fluxdown-agent --server
```

### Security note

The wizard is not open to the network. While the access key is still empty and `FLUXDOWN_TOKEN` is not preset, startup writes a one-time setup code to `<data dir>/agent/setup-bootstrap` (mode `0600`) and prints the path and value once in the startup log. `POST /api/v1/setup` requires that code (`bootstrap` in the JSON body, or the `X-FluxDown-Bootstrap` header). A correct code sets the key once and deletes the file; a wrong code does not change anything. Read the file from the host (Docker: `docker exec <container> cat /data/agent/setup-bootstrap`) before exposing the port if you cannot reach the data volume another way. Preset `FLUXDOWN_TOKEN` to skip this step entirely.

### Resetting the access key

If you lose the key or suspect it leaked, change it in the Web UI (**Settings → API Service**) while signed in. If you can no longer sign in, restart the server once with `FLUXDOWN_TOKEN=<new key>` and `FLUXDOWN_TOKEN_FORCE=1`: the environment value overwrites the stored key on start-up (it must satisfy the key rules above, otherwise it is ignored with a warning). Remove `FLUXDOWN_TOKEN_FORCE` afterwards if you want Web UI changes to stick.

The new key takes effect immediately; the old one is invalidated at the same moment.

## Database: SQLite and PostgreSQL

By default the server opens a SQLite database file inside the data directory — no setup needed. For multi-instance or higher-throughput deployments, point it at PostgreSQL instead:

```bash
FLUXDOWN_DATABASE_URL=postgres://fluxdown:password@localhost/fluxdown \
./fluxdown-agent --server
```

The connection string's scheme (`sqlite:` vs `postgres:`) selects the backend; both share the same schema and migrations. Credentials in `FLUXDOWN_DATABASE_URL` are masked in the server's own log output, but treat the environment variable itself like any other secret (avoid putting it in shell history or committing it to a process manager's config in plaintext where avoidable).

## Exposing it safely (reverse proxy & TLS)

`FLUXDOWN_BIND` defaults to `[::]:17800`, listening on every interface over both IPv4 and IPv6. Desktop defaults to loopback but can explicitly enable LAN; headless does not use that desktop LAN switch. **The deployment owner is responsible for the network boundary**:

- The management access key is the only thing standing between the internet and full remote control of your server (create/delete downloads, stream any completed file back). Treat it like a root password: don't share it, don't log it, rotate it if it may have leaked.
- If the server is reachable beyond a trusted LAN, put it behind a reverse proxy (nginx, Caddy, Traefik) terminating TLS, and only expose HTTPS. The Web UI sends the key in a WebSocket sub-protocol header and, for file downloads, a query string; on plain HTTP that is visible to anyone on the network path.
- The WebSocket endpoint (`/rpc`, used by the Web UI) needs `Upgrade`/`Connection` headers forwarded by the proxy. A minimal nginx snippet:

  ```nginx
  location / {
      proxy_pass http://127.0.0.1:17800;
      proxy_http_version 1.1;
      proxy_set_header Upgrade $http_upgrade;
      proxy_set_header Connection "upgrade";
      proxy_set_header Host $http_host;
  }
  ```

  The `/rpc` handshake checks the browser's `Origin`: the `Host` (or `X-Forwarded-Host`) the proxy forwards must be the hostname the browser used, not a LAN IP or `127.0.0.1`; otherwise the handshake is rejected (403) and the Web UI only shows "Cannot reach the FluxDown service." `$http_host` keeps the browser's host and port as-is; on Synology DSM add the WebSocket entries under "Custom Header", and in Nginx Proxy Manager enable "Websockets Support".

- Prefer binding to a private interface (`FLUXDOWN_BIND=127.0.0.1:17800` and letting the reverse proxy sit in front, or a VPN/Tailscale address) over exposing the port directly to the public internet, even with TLS.

## Running as a systemd service

A minimal unit file for a Linux deployment (adjust paths and user):

```ini
[Unit]
Description=FluxDown headless download server (agent + daemon)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=fluxdown
Group=fluxdown
WorkingDirectory=/opt/fluxdown
Environment=FLUXDOWN_BIND=[::]:17800
Environment=FLUXDOWN_DATA_DIR=/var/lib/fluxdown
ExecStart=/opt/fluxdown/fluxdown-agent --server
Restart=on-failure
RestartSec=5
NoNewPrivileges=true

[Install]
WantedBy=multi-user.target
```

Extract the release archive into `/opt/fluxdown` so that `fluxdown-agent` and `fluxdownd` sit side by side (the agent carries the Web UI inside it — nothing else to install; `systemctl stop` sends `SIGTERM`, and the agent shuts `fluxdownd` down with it), create the `fluxdown` system user and `/var/lib/fluxdown`, then:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now fluxdown-server   # the unit name is whatever you saved the file as
sudo journalctl -u fluxdown-server -f
```

Then open `http://<host>:17800/` in a browser and complete the Initialize FluxDown Server wizard (or preset `FLUXDOWN_TOKEN` in the unit file for unattended setup).

## Upgrading from the legacy `fluxdown-server`

Earlier releases shipped a single `fluxdown-server` binary. Server releases (the `fluxdown-server` Docker image and the `FluxDown-Server-*` archives/NAS packages keep their names; they are now attached to the regular `vX.Y.Z` GitHub release, older versions live under `server-v*`) now ship `fluxdown-agent` + `fluxdownd` instead.

- **Same data, same settings**: keep the same data volume / `FLUXDOWN_DATA_DIR`; `FLUXDOWN_BIND`, `FLUXDOWN_DATA_DIR`, `FLUXDOWN_SAVE_DIR`, `FLUXDOWN_DATABASE_URL`, `FLUXDOWN_TOKEN`, `FLUXDOWN_TOKEN_FORCE`, `FLUXDOWN_WEBROOT`, `FLUXDOWN_LANG`, `FLUXDOWN_DEMO*` keep their names and meaning. Your existing access key carries over.
- **Change the start command**: `fluxdown-server` → `fluxdown-agent --server` (both binaries in one directory). The Docker image, Synology / QNAP / OpenWrt packages already do this for you — just upgrade in place.
- **Removed extension REST endpoints** (they only existed on the old server): `/api/v1/config`, queue create/update/delete and start/stop/schedule/order, `/api/v1/stats`, `/api/v1/fs/list`, components, webhooks, logs, and `/api/v1/token/regenerate`. Manage these from the built-in Web UI (which now talks JSON-RPC over `/rpc`) or call the JSON-RPC protocol directly. The core API — `/ping`, `/download`, `/jsonrpc` (aria2), `/mcp`, `/api/v1/info`, tasks, queue listing — is kept.
- `FLUXDOWN_SERVER_VERSION` is gone; the reported version is the agent's crate version.

## Next steps

- [Web UI](/docs/en/headless-server/web-ui/) — sign in and manage downloads from a browser.
- [API Overview](/docs/en/api/overview/) — automate the server from scripts or other tools.
