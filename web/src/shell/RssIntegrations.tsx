import { RSS_SOURCES_SCOPE } from '../lib/syncMember'
import { FsPickerDialog } from '../pages/downloads/dialogs/FsPickerDialog'
import { SyncDraftRows, SyncedBadge } from '../pages/settings/sections/account/SyncMemberMark'

export function SourceSyncBadge({ sourceId }: { sourceId: string }) {
  return <SyncedBadge scopeKey={RSS_SOURCES_SCOPE} id={sourceId} />
}

export function SourceSyncDrafts() {
  return <SyncDraftRows scopeKey={RSS_SOURCES_SCOPE} />
}

export function SourceDirectoryPicker({ open, onOpenChange, saveDir, onSelect }: {
  open: boolean
  onOpenChange: (open: boolean) => void
  saveDir: string
  onSelect: (path: string) => void
}) {
  return (
    <FsPickerDialog
      open={open}
      onOpenChange={onOpenChange}
      initialPath={saveDir.trim()}
      onSelect={(path) => {
        onSelect(path)
        onOpenChange(false)
      }}
    />
  )
}
