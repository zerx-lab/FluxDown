import { expect, test } from 'bun:test'
import { clearSelectionFocus, closeAddWebSeed, focusSelection, getDialogsState, openAddWebSeed } from './store'

function focusConflict(requestId: string) {
  focusSelection({
    request: {
      requestId, taskId: `task-${requestId}`, deadlineUnixMs: 1000,
      kind: { type: 'fileExists', fileName: 'a.bin', saveDir: '/dl', renamePreview: 'a (1).bin', actions: ['rename'] },
      defaultChoice: { kind: 'fileExists', action: 'rename' },
    },
    current: () => true,
  })
  return getDialogsState().focusedSelection!
}

for (const nextId of ['B', 'A']) {
  test(`a late conflict A receipt cannot close a new focus on ${nextId}`, async () => {
    const original = focusConflict('A')
    try {
      const receipt = Promise.resolve().then(() => clearSelectionFocus(original.request.requestId, original.nonce))
      const next = focusConflict(nextId)
      expect(await receipt).toBe(false)
      expect(getDialogsState().focusedSelection).toBe(next)
      expect(clearSelectionFocus('unrelated', next.nonce)).toBe(false)
      expect(getDialogsState().focusedSelection).toBe(next)
      expect(clearSelectionFocus(nextId, next.nonce)).toBe(true)
      expect(getDialogsState().focusedSelection).toBeNull()
    } finally {
      focusSelection(null)
    }
  })
}

test('a late success cannot close a reopened dialog for the same torrent', async () => {
  const taskId = 'torrent-stale-close'
  openAddWebSeed(taskId)
  try {
    const original = getDialogsState().addWebSeed
    if (!original) throw new Error('Expected the original dialog to open')
    const oldSuccess = Promise.resolve().then(() => closeAddWebSeed(original.session))

    closeAddWebSeed(original.session)
    expect(getDialogsState().addWebSeed).toBeNull()
    openAddWebSeed(taskId)
    const reopened = getDialogsState().addWebSeed
    if (!reopened) throw new Error('Expected the replacement dialog to open')

    await oldSuccess
    expect(getDialogsState().addWebSeed).toEqual(reopened)

    closeAddWebSeed(reopened.session)
    expect(getDialogsState().addWebSeed).toBeNull()
  } finally {
    const active = getDialogsState().addWebSeed
    if (active?.taskId === taskId) closeAddWebSeed(active.session)
  }
})
