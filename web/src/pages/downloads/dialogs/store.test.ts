import { expect, test } from 'bun:test'
import { rpcStore, type AgentSnapshot } from '../../../lib/rpc'
import {
  canEditTaskNow, closeAddWebSeed, closeChangeSegments, closeChangeUrl, closeRename, closeTaskEdit,
  getDialogsState, openAddWebSeed, openChangeSegments, openChangeUrl, openRename, openTaskEdit,
} from './store'

test('edit actions recheck the task after a stale menu or already-open form', () => {
  const taskId = 'recording'
  const setTask = (status: number, recordFlv: boolean) => {
    const tasks = [{ taskId, status, recordFlv, url: 'https://example.test/stream' }]
    rpcStore.update((state) => ({ ...state, snapshot: { daemon: { tasks } } as unknown as AgentSnapshot }), true)
  }
  try {
    setTask(2, false)
    openTaskEdit(taskId)
    expect(getDialogsState().taskEdit).toBe(taskId)
    setTask(2, true)
    for (const action of ['taskEdit', 'rename', 'changeUrl', 'changeSegments'] as const) {
      expect(canEditTaskNow(taskId, action)).toBe(false)
    }
    closeTaskEdit()
    openTaskEdit(taskId)
    openRename(taskId)
    openChangeUrl(taskId)
    openChangeSegments(taskId)
    expect(getDialogsState()).toMatchObject({ taskEdit: null, rename: null, changeUrl: null, changeSegments: null })
    setTask(3, true)
    openTaskEdit(taskId)
    openRename(taskId)
    expect(getDialogsState()).toMatchObject({ taskEdit: taskId, rename: taskId })
    expect(canEditTaskNow(taskId, 'changeUrl')).toBe(false)
    expect(canEditTaskNow(taskId, 'changeSegments')).toBe(false)
  } finally {
    closeTaskEdit()
    closeRename()
    closeChangeUrl()
    closeChangeSegments()
    rpcStore.reset()
  }
})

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
