---
title: Sharing Themes
description: Design a theme, share it from the FluxDown desktop app, and publish it in the theme market after review.
section: contributing
order: 2
---

The [theme market](/themes/) is run by FluxCloud. You share a theme straight from the FluxDown desktop app; it is reviewed by a maintainer first and goes public once approved. Everyone can then install it in one click from the app, or download its JSON on the website. No GitHub account or pull request is involved.

## 1. Design the theme

Open the [Theme Builder](/theme-builder/), switch to the **GPUI** client, pick a base preset and edit the tokens against the live preview. **Export** writes the theme file (`fluxdown.gpui-theme`, schema v2). You can also create and tune a custom theme directly in the app under **Settings → Appearance**.

Set the theme's metadata — the market shows it on the card:

| Field | Required | Limit |
| --- | --- | --- |
| `meta.id` | Yes | Lowercase letters, digits and `_`, with segments joined by `-`; at most 64 bytes. Identifies the theme across revisions |
| `meta.name` | Yes | At most 80 characters |
| `meta.author` | No | At most 80 characters; defaults to your FluxCloud display name |
| `meta.description` | No | At most 500 characters |
| `meta.version` | No | At most 32 characters; bump it whenever you update the theme |

The file must be a JSON object with `"format": "fluxdown.gpui-theme"` and `"schemaVersion"` 2 or higher, and at most 64 KiB once JSON-escaped. The market renders its color palette from the file itself, so there are no screenshots to prepare.

## 2. Share it from the app

1. Sign in to your FluxCloud account in the desktop app.
2. Open **Settings → Appearance → Cloud themes**.
3. Choose your custom theme and share it.

The theme is submitted for review. It is not visible to anyone else until a maintainer approves it, and the same page lists your shares with their review status and any note from the reviewer.

Limits that keep the queue manageable:

- You can have at most 5 revisions waiting for review at once.
- You can share at most 20 times per hour.
- Sharing a file identical to your currently published revision is rejected as unchanged.

## 3. Review and publishing

A maintainer checks the theme and approves or rejects it. Approved themes appear in the [theme market](/themes/) and in **Settings → Appearance → Cloud themes** for every user. A rejected share keeps the reviewer's note so you can fix it and share again.

## Updating a theme

Share the edited file again with the **same `meta.id`**. It becomes a new revision that goes through review; the previously approved version stays public until the new one is approved. If a revision of the theme is still waiting for review, your new share replaces it instead of using another slot.

Maintainers can take a theme down from the market if it breaks the rules. You can still share it again after fixing it; the new revision is reviewed as usual.

## Installing a theme

- **In the app:** open **Settings → Appearance → Cloud themes** and install with one click.
- **From the website:** download the JSON on the [theme market](/themes/) and import it under **Settings → Appearance**, or open it in the [Theme Builder](/theme-builder/) to adjust it first.
