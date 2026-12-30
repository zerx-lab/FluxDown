---
title: HLS / DASH
description: Streaming video downloads — quality selection, AES-128 decryption and segment merging for M3U8 and MPD.
section: protocols
order: 3
---

HLS (HTTP Live Streaming, `.m3u8` playlists) and DASH (Dynamic Adaptive Streaming over HTTP, `.mpd` manifests) are the two formats most video sites use to serve streaming video: instead of one file, the video is split into many small segments listed in a playlist/manifest, often at several quality levels. FluxDown's engine reads the playlist, downloads every segment, and reassembles them into a single playable file — so you don't have to grab dozens or hundreds of tiny chunks yourself.

## Detecting streams

HLS/DASH downloads are most often started from the **FluxDown browser extension**, which sniffs network traffic per-tab and flags HLS/DASH manifests (including HLS's `application/vnd.apple.mpegurl` content type) as you browse or play a video, so you can grab them with one click. You can also paste a direct `.m3u8` or `.mpd` URL into the New Download dialog manually if you already have one.

Some sites serve an HLS playlist from a signed URL with no `.m3u8` suffix. Play the video, then select the stream in the [extension's resource panel](/docs/en/browser-extension/usage/). The extension keeps the signed URL intact and tells FluxDown to read it as HLS. Pasting the address alone may download only the playlist. If no name was supplied, FluxDown uses the first playlist response when the task starts to determine the output name. The playlist's size is not the video's size.

## Replacing an expired HLS link

When you replace the source and resume the task, FluxDown checks what the new link returns. A valid HLS playlist continues through the stream downloader. A direct file starts a file download without mixing in old video segments. If the new link returns a sign-in page or another unrecognized response, get a fresh link from the player and retry. The existing segment progress is kept. If the replacement playlist exceeds 16 MiB, choose another playlist link. This limit applies only to the playlist. The video can be much larger.

## Quality selection

When a playlist offers more than one bitrate — a master playlist in HLS, multiple Representations in DASH — FluxDown shows a quality-selection dialog before downloading starts. Each option lists its bandwidth (e.g. "5.2 Mbps") and resolution, with friendly labels for common heights (4K, 2K, 1080p, 720p, 480p, 360p). Pick one and the download begins at that quality.

If the dialog can't be shown (for example, the app window isn't ready), FluxDown automatically picks the highest-bandwidth option rather than blocking the download.

<!-- TODO(screenshot): HLS quality-selection dialog listing multiple bandwidth/resolution options -->

## AES-128 decryption (HLS)

Many HLS streams encrypt their segments with AES-128-CBC, as specified by RFC 8216. FluxDown fetches the decryption key referenced by the playlist automatically — keys are cached so segments sharing the same key don't trigger repeated fetches — and decrypts every segment as it downloads. There's nothing to configure; encrypted and unencrypted playlists are handled the same way from your perspective.

For your privacy, cookies are only forwarded to segment and key requests that share the same origin as the playlist itself — they're never sent to a different, cross-origin CDN host even if one is referenced from the playlist.

## Segment download & merging

Segments download with bounded concurrency (by default up to 8 in parallel, capped at 16, tunable via *Settings → Download → Default Threads* — the same knob used for HTTP downloads) and are decrypted as they arrive, but always written to the output file strictly in playlist order, so the final file is identical to what a plain sequential download would produce. A segment that fails to download is retried up to 3 times with exponential backoff (2s, then 4s) before the whole task fails.

## Output format

When FluxDown finishes an HLS or DASH download into one file, the container comes from **Settings → Download → Files → Video Stream Output Format**. Streams are only repackaged (stream copy), never re-encoded by default; anything other than a plain MP4 needs `ffmpeg`.

| Option | Result |
|---|---|
| **MP4** (default) | MP4 for the best compatibility. A separate audio track the MP4 container cannot hold as-is is converted to AAC. |
| **Auto** | A single-track source that is already MP4 / WebM / MKV keeps its container (only the extension is corrected). TS sources and video + audio pairs are copied into MP4, and into MKV when MP4 cannot hold the streams. |
| **MKV** | Stream copy into MKV, keeping subtitle tracks of single-track sources. Needs `ffmpeg`; if it is unavailable or fails, FluxDown falls back to MP4 and logs a warning in the task's activity. |
| **Original** | No remuxing: HLS TS keeps `.ts`, fMP4 is renamed `.mp4`, DASH is renamed to its real container. A separate audio track still has to be merged, which then behaves like **Auto**. |

[Plugins](/docs/en/plugins/interceptors-guide/#the-remux-stage) can override the format per task or produce the final file themselves.

## DASH support

DASH support is more basic than HLS: FluxDown parses the MPD manifest and downloads the segments for the Representation you selected. DASH streams commonly split audio and video into separate tracks; when that happens, FluxDown automatically merges them into a single file using the system's `ffmpeg` (a fast stream copy — no re-encoding) if it's installed. If `ffmpeg` isn't available on your system, the audio and video are kept as two separate files (for example `video.mp4` and `video.audio.m4a`) that you'll need to merge yourself.

## Limitations & FAQ

**The video and audio downloaded as two separate files.** This happens when `ffmpeg` isn't installed on your system — FluxDown needs it to merge DASH's separate audio/video tracks into one file. Install `ffmpeg` and future DASH downloads will merge automatically; for files already downloaded, you can mux them yourself with `ffmpeg -i video.mp4 -i video.audio.m4a -c copy output.mp4`.

**A quality option I expected isn't listed.** FluxDown lists exactly what the master playlist or manifest advertises. If a site restricts higher qualities to a logged-in session, make sure the download was captured with your browser session's cookies (via the browser extension) rather than pasted in manually.

## Recording a live stream

For HLS and DASH, paste the playlist or manifest URL. Once **Recording** appears, **Stop and save recording** finishes the complete media received so far. Deleting the task instead can discard the recording. No file is completed if no playable media arrived. On Windows, live recording (including HLS) requires sufficient permission to flush the output volume; recording is unavailable if that permission is denied.

- **HLS:** Recording starts in the available window, skips gaps and uses complete segments rather than low-latency parts. An end marker closes the recording.
- **Dynamic DASH:** Use a single period with a finite, explicit SegmentTimeline and SegmentTemplate. An accurate device clock is required. DRM and incompatible track changes are not supported.
- **HTTP-FLV:** In a blank new download, select **Record HTTP-FLV live stream** before pasting one direct HTTP(S) URL. A normal download never starts recording just because its name ends in .flv. Stopping saves an FLV file. After an interruption, recovery can only finish the local recording, not append a new connection. Older hosts must be upgraded; do not downgrade with unfinished recordings.
