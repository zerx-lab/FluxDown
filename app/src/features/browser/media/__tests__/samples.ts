import type { PageEvents, PageResource } from "../../component";
import { bindResources } from "../resources";

let batches = 0;

export function unexpectedGap(): never {
  throw new Error("资源批次意外断档");
}

export function receiveResources(tab: string, batch: Pick<PageEvents["resources"], "reset" | "added">, documentId = tab): void {
  const binding = bindResources(tab, unexpectedGap);
  const previousVersion = batch.reset ? null : binding.version;
  binding.receive({ documentId, version: String(++batches).padStart(19, "0"), previousVersion, ...batch });
  binding.detach();
}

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
