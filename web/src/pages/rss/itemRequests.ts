import type { OkResult, RssDownloadResult, RssItemActionParams, RssItemDto } from '../../lib/rpc/protocol'

const PAGE_SIZE = 500
// One torrent-fetch wave; larger selections are sent sequentially with a receipt each.
const DOWNLOAD_BATCH_SIZE = 16

export async function loadItems(
  sourceId: string,
  getItems: (params: { sourceId: string; offset: number }) => Promise<RssItemDto[]>,
  cancelled: () => boolean,
): Promise<RssItemDto[]> {
  const items: RssItemDto[] = []
  const seen = new Set<string>()
  let offset = 0
  while (!cancelled()) {
    const page = await getItems({ sourceId, offset })
    if (offset === 0 && page.length < PAGE_SIZE) return page
    const before = items.length
    for (const item of page) {
      if (seen.has(item.guid)) continue
      seen.add(item.guid)
      items.push(item)
    }
    // Legacy hosts ignore offset; newer hosts can overlap pages during a refresh.
    if (page.length < PAGE_SIZE || items.length === before) break
    offset += page.length
  }
  return items
}

export async function actOnItems(
  sourceId: string,
  guids: string[],
  action: 'download' | 'ignore',
  itemAction: (params: RssItemActionParams) => Promise<OkResult | RssDownloadResult>,
  settled: (batch: string[], complete: boolean) => void,
) {
  let done = 0
  const size = action === 'download' ? DOWNLOAD_BATCH_SIZE : 1
  for (let i = 0; i < guids.length; i += size) {
    const batch = guids.slice(i, i + size)
    let accepted = 0
    try {
      if (action === 'ignore') {
        const result = await itemAction({ sourceId, action, guid: batch[0]! })
        if (result.ok === true) accepted = 1
      } else {
        const result = await itemAction({ sourceId, action, guids: batch })
        if (result.ok === true && 'done' in result &&
          Number.isInteger(result.done) && result.done >= 0 &&
          Number.isInteger(result.failed) && result.failed >= 0 &&
          result.done + result.failed === batch.length) accepted = result.done
      }
    } catch {
      // No receipt: fail this batch without retrying a possibly committed download.
      accepted = 0
    }
    done += accepted
    settled(batch, accepted === batch.length)
  }
  return { done, failed: guids.length - done }
}
