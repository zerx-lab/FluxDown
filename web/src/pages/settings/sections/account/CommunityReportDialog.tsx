// 举报来自社区的文件（GPUI `crates/account/src/dialogs/community_report.rs`）。

import { useEffect, useState } from 'react'
import { useT } from '../../../../i18n'
import { RpcError, rpc } from '../../../../lib/rpc'
import type { CommunityFileDto, CommunityReportParams } from '../../../../lib/rpc/protocol'
import { ConfirmFooter, Dialog, FieldError, FieldHint, Form, FormField, Select, Textarea, toast } from '../../../../ui'
import { accountErrorKey } from './errorText'

type Category = CommunityReportParams['category']

const CATEGORIES: readonly { value: Category; key: string }[] = [
  { value: 'malware', key: 'communityReportMalware' },
  { value: 'copyright', key: 'communityReportCopyright' },
  { value: 'illegal', key: 'communityReportIllegal' },
  { value: 'mismatch', key: 'communityReportMismatch' },
  { value: 'other', key: 'communityReportOther' },
]
const MAX_DETAIL = 2000

export function CommunityReportDialog({ onClose }: { onClose: () => void }) {
  const t = useT()
  const [files, setFiles] = useState<CommunityFileDto[] | null>(null)
  const [mappingId, setMappingId] = useState('')
  const [category, setCategory] = useState<Category>('malware')
  const [detail, setDetail] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [errorKey, setErrorKey] = useState<string | null>(null)

  useEffect(() => {
    let active = true
    rpc.agent.community.files().then(
      ({ files }) => {
        if (!active) return
        setFiles(files)
        setMappingId(files[0]?.mappingId ?? '')
      },
      (error: unknown) => {
        if (active) setErrorKey(accountErrorKey(error))
      },
    )
    return () => {
      active = false
    }
  }, [])

  const text = detail.trim()
  const ready = mappingId !== '' && text !== '' && [...text].length <= MAX_DETAIL
  const close = () => {
    if (!submitting) onClose()
  }
  const submit = async () => {
    if (!ready || submitting) return
    setSubmitting(true)
    setErrorKey(null)
    try {
      await rpc.agent.community.report({ mappingId, category, detail: text })
      toast.key('communityReportDone', 'success')
      onClose()
    } catch (error) {
      const repeated = error instanceof RpcError && error.data?.code === 'conflict'
      setErrorKey(repeated ? 'communityReportDuplicate' : accountErrorKey(error))
      setSubmitting(false)
    }
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => !open && close()}
      title={t('communityReportTitle')}
      modalLocked={submitting}
      footer={
        <ConfirmFooter
          okLabel={t('communityReportSubmit')}
          cancelLabel={submitting ? null : t('cancel')}
          onCancel={close}
          onOk={() => void submit()}
          okDisabled={!ready}
          loading={submitting}
        />
      }
    >
      {files?.length ? (
        <Form onSubmit={() => void submit()}>
          <FormField label={t('communityReportFile')} htmlFor="community-report-file">
            <Select
              id="community-report-file"
              value={mappingId}
              onValueChange={setMappingId}
              disabled={submitting}
              options={files.map((file) => ({ value: file.mappingId, label: file.fileName }))}
            />
          </FormField>
          <FormField label={t('communityReportCategory')} htmlFor="community-report-category">
            <Select
              id="community-report-category"
              value={category}
              onValueChange={setCategory}
              disabled={submitting}
              options={CATEGORIES.map(({ value, key }) => ({ value, label: t(key) }))}
            />
          </FormField>
          <FormField label={t('communityReportDetail')} htmlFor="community-report-detail">
            <Textarea
              id="community-report-detail"
              value={detail}
              onChange={(event) => setDetail(event.target.value)}
              disabled={submitting}
              rows={4}
              placeholder={t('communityReportDetailHint')}
            />
          </FormField>
          {errorKey ? <FieldError>{t(errorKey)}</FieldError> : null}
        </Form>
      ) : errorKey ? (
        <FieldError>{t(errorKey)}</FieldError>
      ) : (
        <FieldHint>{t(files ? 'communityReportEmpty' : 'communityLoading')}</FieldHint>
      )}
    </Dialog>
  )
}
