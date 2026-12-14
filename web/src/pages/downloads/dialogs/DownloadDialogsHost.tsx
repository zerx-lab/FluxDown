// 下载页专属对话框。

import { GroupDetailDialog } from './GroupDetailDialog'
import { QueueManagerDialog } from './QueueManagerDialog'
import { useDialogsState } from './store'
import { AddWebSeedDialog, ChangeSegmentsDialog, ChangeUrlDialog, MoveStorageDialog, RenameDialog, TaskLimitsDialog } from './TaskEditDialogs'
import { TaskPropertiesDialog } from './TaskPropertiesDialog'

export function DownloadDialogsHost() {
  const state = useDialogsState()

  return (
    <>
      {state.queueManager ? <QueueManagerDialog key={state.queueManager.nonce} initialQueueId={state.queueManager.queueId} /> : null}
      {state.groupDetail ? <GroupDetailDialog key={state.groupDetail} groupId={state.groupDetail} /> : null}
      {state.rename ? <RenameDialog key={state.rename} taskId={state.rename} /> : null}
      {state.changeUrl ? <ChangeUrlDialog key={state.changeUrl} taskId={state.changeUrl} /> : null}
      {state.taskEdit ? <TaskPropertiesDialog key={state.taskEdit} taskId={state.taskEdit} /> : null}
      {state.changeSegments ? <ChangeSegmentsDialog key={state.changeSegments} taskId={state.changeSegments} /> : null}
      {state.moveStorage ? <MoveStorageDialog key={state.moveStorage} taskId={state.moveStorage} /> : null}
      {state.taskLimits ? <TaskLimitsDialog key={state.taskLimits} taskId={state.taskLimits} /> : null}
      {state.addWebSeed ? <AddWebSeedDialog key={state.addWebSeed.session} taskId={state.addWebSeed.taskId} session={state.addWebSeed.session} /> : null}
    </>
  )
}
