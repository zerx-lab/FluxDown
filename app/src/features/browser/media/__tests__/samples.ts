import type { PageResource } from "../../component";

export const MB = 1024 * 1024;

let ids = 0;

/** 外壳刚发现时的样子：只有地址，其余字段按需给出。 */
export function resource(patch: Partial<PageResource>): PageResource {
  ids += 1;
  return {
    id: `res-${ids}`,
    url: `https://cdn.example.com/${ids}/clip.mp4`,
    kind: "video",
    name: null,
    mime: null,
    size: null,
    width: null,
    height: null,
    durationMs: null,
    protected: false,
    audioUrl: null,
    group: null,
    standalone: false,
    ...patch,
  };
}
