import { useEffect, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { Select } from '../../../components/Select.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { formatApiError } from './shared.tsx'
import { readableName } from '../../../lib/file-names.ts'
import './messages.ts'

const ROUTE = '/api/account/images'
const FORMATS = ['png', 'jpg', 'gif', 'bmp', 'webp'] as const
const IMAGE_NAME = /\.(?:png|jpe?g|gif|bmp|webp)$/i

export const isImageName = (name: string) => IMAGE_NAME.test(name)

interface ImageResult {
  readonly path: string
  readonly width: number
  readonly height: number
}

type ImageOperation = 'scale' | 'convert' | 'thumbnail'

/** Resizes or converts one image; for a folder, converts its images or makes their thumbnails. */
export function ImageToolsDialog({ entry, onClose, onChanged }: {
  readonly entry: { readonly path: string; readonly name: string; readonly kind: string }
  readonly onClose: () => void
  readonly onChanged: () => Promise<void>
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const folder = entry.kind === 'directory'
  const [operation, setOperation] = useState<ImageOperation>(folder ? 'thumbnail' : 'scale')
  const [size, setSize] = useState<{ width: string; height: string } | null>(folder ? { width: '20', height: '20' } : null)
  const [ratio, setRatio] = useState(1)
  const [keepAs, setKeepAs] = useState('')
  const [format, setFormat] = useState<string>('webp')
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)

  useEffect(() => {
    let current = true
    const read = async () => {
      const { engine } = await apiGet<{ engine: boolean }>(ROUTE)
      if (!engine) throw new Error(translate(locale, 'xpanelFiles.imageToolsDialog.imageProcessingNotInstalledServer'))
      if (folder) return
      const { results } = await apiPost<{ results: readonly ImageResult[] }>(ROUTE, { op: 'read', path: entry.path })
      const image = results[0]
      if (!current || !image) return
      setSize({ width: String(image.width), height: String(image.height) })
      setRatio(image.height / image.width)
    }
    read().catch((err: unknown) => { if (current) setProblem(formatApiError(err, locale).message) })
    return () => { current = false }
  }, [entry.path, folder, locale])

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (busy || !size) return
    const [width, height] = [Number(size.width), Number(size.height)]
    setBusy(true)
    setProblem(null)
    try {
      const { results } = await apiPost<{ results: readonly ImageResult[] }>(ROUTE, operation === 'scale'
        ? { op: 'scale', path: entry.path, width, height, keepAs: keepAs.trim() || null }
        : operation === 'convert'
          ? { op: 'convert', path: entry.path, format }
          : { op: 'thumbnail', path: entry.path, widthPercent: width, heightPercent: height })
      await onChanged()
      pushToast({ tone: 'ok', title: translate(locale, 'xpanelFiles.imageToolsDialog.imagesWrittenResultscount', { resultsCount: results.length }) })
      onClose()
    } catch (err) {
      setProblem(formatApiError(err, locale).message)
    } finally {
      setBusy(false)
    }
  }

  const operations = [
    folder
      ? { value: 'thumbnail', label: translate(locale, 'xpanelFiles.imageToolsDialog.makeThumbnails') }
      : { value: 'scale', label: translate(locale, 'xpanelFiles.imageToolsDialog.resize') },
    { value: 'convert', label: translate(locale, 'xpanelFiles.imageToolsDialog.convertFormat') },
  ]
  const unit = operation === 'thumbnail' ? '%' : 'px'
  return (
    <Dialog
      open
      onOpenChange={(open) => { if (!open) onClose() }}
      busy={busy}
      title={translate(locale, 'xpanelFiles.common.imageTools')}
      description={<Bdi>{readableName(entry.path)}</Bdi>}
      footer={
        <>
          <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
          <Button type="submit" form="image-tools-form" variant="primary" loading={busy} disabled={!size}>{t('common.apply')}</Button>
        </>
      }
    >
      <Form id="image-tools-form" className="ds-form" onSubmit={event => void submit(event)}>
        {problem && <ErrorState message={problem} />}
        <Field label={translate(locale, 'xpanelFiles.imageToolsDialog.operation')}>
          {({ id }) => <Select id={id} value={operation} onValueChange={value => setOperation(value as ImageOperation)} options={operations} />}
        </Field>
        {operation === 'convert' ? (
          <Field label={translate(locale, 'xpanelFiles.imageToolsDialog.newFormat')} hint={translate(locale, 'xpanelFiles.imageToolsDialog.originalFilesStay')}>
            {({ id, describedBy }) => <Select id={id} aria-describedby={describedBy} value={format} onValueChange={setFormat} options={FORMATS.map(value => ({ value, label: value.toUpperCase() }))} />}
          </Field>
        ) : (
          <div className="grid grid-cols-2 gap-4">
            <Field label={`${translate(locale, 'xpanelFiles.imageToolsDialog.width')} (${unit})`}>
              {({ id }) => (
                <Input
                  id={id}
                  type="number"
                  technicalLtr
                  min={1}
                  max={folder ? 100 : 10_000}
                  disabled={!size}
                  value={size?.width ?? ''}
                  onChange={(event) => {
                    const width = event.target.value
                    setSize({ width, height: String(Math.max(1, Math.round(Number(width) * ratio))) })
                  }}
                />
              )}
            </Field>
            <Field label={`${translate(locale, 'xpanelFiles.imageToolsDialog.height')} (${unit})`}>
              {({ id }) => <Input id={id} type="number" technicalLtr min={1} max={folder ? 100 : 10_000} disabled={!size} value={size?.height ?? ''} onChange={event => setSize(current => current && { ...current, height: event.target.value })} />}
            </Field>
          </div>
        )}
        {operation === 'scale' && (
          <Field label={translate(locale, 'xpanelFiles.imageToolsDialog.keepOriginalOptional')}>
            {({ id }) => <Input id={id} technicalLtr placeholder={entry.path.replace(/(\.[^.]+)$/, '-original$1')} value={keepAs} onChange={event => setKeepAs(event.target.value)} />}
          </Field>
        )}
        {operation === 'thumbnail' && <p className="text-[13px] text-muted">{translate(locale, 'xpanelFiles.imageToolsDialog.thumbnailsGoFolderNamedThumbnails')}</p>}
      </Form>
    </Dialog>
  )
}
