import { afterAll, beforeEach, expect, mock, test } from "bun:test";
import {
  AVATAR_SIZE, CROP_MAX_ZOOM, CROP_MIN_ZOOM, avatarCrop, avatarFormat, cropRegion, hasTransparentPixels, initialCropView,
  panCropView, resizeCropView, resolveAvatarUrl, zoomCropView,
} from "../src/lib/account/avatar";
import type { CookieJar, CookieOptions } from "../src/lib/account/session";

process.env.BASE_URL = "/";
mock.module("astro:env/server", () => ({
  GITHUB_TOKEN: "", GITHUB_REPO: "owner/repo", FLUXCLOUD_API_BASE: "http://cloud.test/", DOWNLOAD_PASS_SECRET: undefined,
  CN_CDN_DAILY_BUDGET_GB: 0, CNB_DOWNLOAD_ENABLED: false,
}));
const { handleAccountRequest } = await import("../src/lib/account/routes");
const { resetRefreshCache, ACCESS_COOKIE, REFRESH_COOKIE } = await import("../src/lib/account/session");

test("resolveAvatarUrl: relative paths join the base, absolute urls stay, anything unusable is null", () => {
  const path = "/api/v1/avatars/u1/0123456789abcdef.png";
  expect(resolveAvatarUrl("https://cloud.fluxdown.com", path)).toBe(`https://cloud.fluxdown.com${path}`);
  expect(resolveAvatarUrl("https://cloud.fluxdown.com///", path)).toBe(`https://cloud.fluxdown.com${path}`);
  expect(resolveAvatarUrl("http://127.0.0.1:8720/", "api/v1/avatars/u1/a.png")).toBe("http://127.0.0.1:8720/api/v1/avatars/u1/a.png");
  expect(resolveAvatarUrl("https://cloud.fluxdown.com", "https://cdn.example/a.png")).toBe("https://cdn.example/a.png");
  expect(resolveAvatarUrl("https://cloud.fluxdown.com", null)).toBeNull();
  expect(resolveAvatarUrl("https://cloud.fluxdown.com", undefined)).toBeNull();
  expect(resolveAvatarUrl("https://cloud.fluxdown.com", "  ")).toBeNull();
  expect(resolveAvatarUrl("https://cloud.fluxdown.com", "//evil.example/a.png")).toBeNull();
  expect(resolveAvatarUrl("https://cloud.fluxdown.com", "javascript:alert(1)")).toBeNull();
  expect(resolveAvatarUrl("https://cloud.fluxdown.com", "data:image/png;base64,AAAA")).toBeNull();
  expect(resolveAvatarUrl("", path)).toBeNull();
});

test("avatarCrop: centered square, output capped at 256 and never upscaled", () => {
  expect(avatarCrop(1000, 600)).toEqual({ sx: 200, sy: 0, side: 600, size: AVATAR_SIZE });
  expect(avatarCrop(600, 1001)).toEqual({ sx: 0, sy: 200, side: 600, size: AVATAR_SIZE });
  expect(avatarCrop(256, 256)).toEqual({ sx: 0, sy: 0, side: 256, size: 256 });
  expect(avatarCrop(100, 80)).toEqual({ sx: 10, sy: 0, side: 80, size: 80 });
  expect(avatarCrop(0, 100)).toBeNull();
  expect(avatarCrop(100, Number.NaN)).toBeNull();
});

test("avatarCrop with a user region: pixels from the straightened source, clamped inside the image, invalid regions refused", () => {
  expect(avatarCrop(1000, 600, { x: 0.2, y: 0, size: 1 })).toEqual({ sx: 200, sy: 0, side: 600, size: AVATAR_SIZE });
  expect(avatarCrop(1000, 600, { x: 0.425, y: 0.375, size: 0.25 })).toEqual({ sx: 425, sy: 225, side: 150, size: 150 });
  expect(avatarCrop(1000, 600, { x: 0.9, y: 0, size: 1 })).toEqual({ sx: 400, sy: 0, side: 600, size: AVATAR_SIZE });
  expect(avatarCrop(600, 1000, { x: 0, y: 0.4, size: 1 })).toEqual({ sx: 0, sy: 400, side: 600, size: AVATAR_SIZE });
  expect(avatarCrop(100, 80, { x: 0, y: 0, size: 0.5 })).toEqual({ sx: 0, sy: 0, side: 40, size: 40 });
  for (const bad of [
    { x: 0, y: 0, size: 0 }, { x: 0, y: 0, size: 1.01 }, { x: 1, y: 0, size: 1 }, { x: 0, y: -0.01, size: 1 },
    { x: Number.NaN, y: 0, size: 1 }, { x: 0, y: 0, size: Number.POSITIVE_INFINITY },
  ]) expect(avatarCrop(1000, 600, bad)).toBeNull();
});

const V = 300;

test("crop view: initial 1x is cover and centered, region is the centered square for landscape and portrait", () => {
  const landscape = initialCropView(V, 1000, 600);
  expect(landscape).toEqual({ zoom: 1, ox: -100, oy: 0 });
  const lr = cropRegion(landscape, V, 1000, 600);
  expect(lr.x).toBeCloseTo(0.2, 9);
  expect(lr.y).toBe(0);
  expect(lr.size).toBe(1);

  const portrait = initialCropView(V, 600, 1000);
  expect(portrait).toEqual({ zoom: 1, ox: 0, oy: -100 });
  const pr = cropRegion(portrait, V, 600, 1000);
  expect(pr.x).toBe(0);
  expect(pr.y).toBeCloseTo(0.2, 9);
  expect(pr.size).toBe(1);

  expect(initialCropView(V, 500, 500)).toEqual({ zoom: 1, ox: 0, oy: 0 });
});

test("crop view: panning is clamped so the image always covers the viewport", () => {
  const start = initialCropView(V, 1000, 600);
  const farLeft = panCropView(start, -5000, -5000, V, 1000, 600);
  expect(farLeft).toEqual({ zoom: 1, ox: -200, oy: 0 });
  expect(cropRegion(farLeft, V, 1000, 600).x).toBeCloseTo(0.4, 9);
  expect(panCropView(start, 5000, 5000, V, 1000, 600)).toEqual({ zoom: 1, ox: 0, oy: 0 });

  const tall = initialCropView(V, 600, 1000);
  const bottom = panCropView(tall, -5000, -5000, V, 600, 1000);
  expect(bottom).toEqual({ zoom: 1, ox: 0, oy: -200 });
  expect(cropRegion(bottom, V, 600, 1000).y).toBeCloseTo(0.4, 9);
});

test("crop view: 4x zoom keeps the centre fixed and gives size 0.25, zoom is clamped to 1-4x", () => {
  const start = initialCropView(V, 1000, 600);
  const zoomed = zoomCropView(start, 4, V, 1000, 600);
  expect(zoomed).toEqual({ zoom: 4, ox: -850, oy: -450 });
  const region = cropRegion(zoomed, V, 1000, 600);
  expect(region.size).toBe(0.25);
  expect(region.x).toBeCloseTo(0.425, 9);
  expect(region.y).toBeCloseTo(0.375, 9);
  // 裁剪框中心仍是图片中心。
  expect((region.x * 1000 + (region.size * 600) / 2)).toBeCloseTo(500, 6);

  expect(zoomCropView(start, 9, V, 1000, 600).zoom).toBe(CROP_MAX_ZOOM);
  expect(zoomCropView(zoomed, 0.2, V, 1000, 600).zoom).toBe(CROP_MIN_ZOOM);
  expect(zoomCropView(start, Number.NaN, V, 1000, 600).zoom).toBe(CROP_MIN_ZOOM);
});

test("crop view: zooming out from a corner re-clamps, zoom focus point stays put, resize keeps the same region", () => {
  const start = initialCropView(V, 1000, 600);
  const corner = panCropView(zoomCropView(start, 4, V, 1000, 600), -5000, -5000, V, 1000, 600);
  expect(corner).toEqual({ zoom: 4, ox: -1700, oy: -900 });
  expect(zoomCropView(corner, 1, V, 1000, 600)).toEqual({ zoom: 1, ox: -200, oy: 0 });

  // 以视口左上角为焦点放大:左上角下的图像点不动。
  const anchored = zoomCropView(start, 2, V, 1000, 600, { x: 150, y: 0 });
  expect(anchored).toEqual({ zoom: 2, ox: -350, oy: 0 });

  const resized = resizeCropView(start, V, 150, 1000, 600);
  expect(resized).toEqual({ zoom: 1, ox: -50, oy: 0 });
  expect(cropRegion(resized, 150, 1000, 600).x).toBeCloseTo(cropRegion(start, V, 1000, 600).x, 9);
});

test("avatar export: any non-opaque pixel selects PNG, fully opaque selects JPEG 0.9", () => {
  const opaque = new Uint8ClampedArray([1, 2, 3, 255, 4, 5, 6, 255]);
  const translucent = new Uint8ClampedArray([1, 2, 3, 255, 4, 5, 6, 254]);
  expect(hasTransparentPixels(opaque)).toBe(false);
  expect(hasTransparentPixels(translucent)).toBe(true);
  expect(avatarFormat(true)).toEqual({ mime: "image/png", quality: undefined });
  expect(avatarFormat(false)).toEqual({ mime: "image/jpeg", quality: 0.9 });
});

class Jar implements CookieJar {
  store = new Map<string, { value: string; options?: CookieOptions }>([
    [ACCESS_COOKIE, { value: "at-0" }],
    [REFRESH_COOKIE, { value: "rt-0" }],
  ]);
  get(name: string) {
    const entry = this.store.get(name);
    return entry ? { value: entry.value } : undefined;
  }
  set(name: string, value: string, options: CookieOptions) {
    this.store.set(name, { value, options });
  }
  delete(name: string) {
    this.store.delete(name);
  }
}

const originalFetch = globalThis.fetch;
interface Seen { url: string; method: string; headers: Record<string, string>; body: unknown }
let seen: Seen[] = [];
let reply: () => Response = () => Response.json({});
const ME = { id: "u1", email: "a@example.com", nickname: "Ann", avatarUrl: "/api/v1/avatars/u1/0123456789abcdef.png", isInternal: true };

beforeEach(() => {
  resetRefreshCache();
  seen = [];
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    seen.push({
      url: String(input),
      method: init?.method ?? "GET",
      headers: Object.fromEntries(new Headers(init?.headers).entries()),
      body: init?.body,
    });
    return reply();
  }) as typeof fetch;
});
afterAll(() => {
  globalThis.fetch = originalFetch;
  mock.restore();
});

function avatarRequest(method: string, body?: Uint8Array<ArrayBuffer>, type = "image/png") {
  const request = new Request("https://site.example/api/account/me/avatar", {
    method,
    headers: { "X-Fluxdown-Account": "1", "Sec-Fetch-Site": "same-origin", ...(body ? { "Content-Type": type } : {}) },
    body,
  });
  return handleAccountRequest(request, "me/avatar", new Jar(), "203.0.113.7");
}

test("PUT me/avatar: forwards the raw bytes with their Content-Type and returns the profile with an absolute avatarUrl", async () => {
  reply = () => Response.json(ME);
  const bytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3]);
  const res = await avatarRequest("PUT", bytes, "image/png; charset=binary");
  expect(res.status).toBe(200);
  const body = await res.json();
  expect(body.avatarUrl).toBe("http://cloud.test/api/v1/avatars/u1/0123456789abcdef.png");
  expect(body.isInternal).toBeUndefined();
  expect(seen[0]?.url).toBe("http://cloud.test/api/v1/me/avatar");
  expect(seen[0]?.method).toBe("PUT");
  expect(seen[0]?.headers["content-type"]).toBe("image/png");
  expect(seen[0]?.headers.authorization).toBe("Bearer at-0");
  expect(Array.from(seen[0]?.body as Uint8Array)).toEqual(Array.from(bytes));
});

test("PUT me/avatar: wrong type, empty and oversized bodies are refused before any upstream call", async () => {
  const gif = await avatarRequest("PUT", new Uint8Array([1]), "image/gif");
  expect(gif.status).toBe(400);
  expect((await avatarRequest("PUT", new Uint8Array(0))).status).toBe(400);
  const big = await avatarRequest("PUT", new Uint8Array(1024 * 1024 + 1));
  expect(big.status).toBe(400);
  expect(await big.json()).toEqual({ code: "bad_request" });
  expect(seen).toHaveLength(0);
});

test("PUT me/avatar: storage_unavailable from FluxCloud passes through with its status", async () => {
  reply = () => Response.json({ code: "storage_unavailable" }, { status: 503 });
  const res = await avatarRequest("PUT", new Uint8Array([1, 2, 3]));
  expect(res.status).toBe(503);
  expect(await res.json()).toEqual({ code: "storage_unavailable" });
});

test("DELETE me/avatar: proxies to FluxCloud and a missing avatarUrl becomes null", async () => {
  reply = () => Response.json({ id: "u1", email: "a@example.com", nickname: "Ann", avatarUrl: null });
  const res = await avatarRequest("DELETE");
  expect(res.status).toBe(200);
  expect((await res.json()).avatarUrl).toBeNull();
  expect(seen[0]?.method).toBe("DELETE");
  expect(seen[0]?.url).toBe("http://cloud.test/api/v1/me/avatar");
});
