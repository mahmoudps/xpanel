import { useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiPost } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { extractErrorInfo } from './shared.tsx'
import './messages.ts'

const TEMPLATES = '/api/server/notification-templates'

interface Rendered {
  readonly locale: LocaleCode
  readonly subject: string
  readonly body: string
}

interface TemplateActionsProps {
  readonly event: string
  /** The event in the reader's words. */
  readonly label: string
  readonly revision: string
  /** Unsaved text is not what the preview, the test message or the reset works on. */
  readonly dirty: boolean
  readonly onReset: () => Promise<void>
}

/** Preview with sample values, a test message to the administrator, and the original text. */
export function TemplateActions({ event, label, revision, dirty, onReset }: TemplateActionsProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [preview, setPreview] = useState<readonly Rendered[] | null>(null)
  const [busy, setBusy] = useState<'preview' | LocaleCode | null>(null)
  const [resetting, setResetting] = useState(false)

  const failed = (err: unknown, title: string) => {
    const parsed = extractErrorInfo(err, locale)
    pushToast({ tone: parsed.unknownOutcome ? 'warn' : 'bad', title, description: parsed.message })
  }

  const show = async () => {
    setBusy('preview')
    try {
      setPreview(await Promise.all((['en', 'ar'] as const).map(tag => apiPost<Rendered>(`${TEMPLATES}/preview`, { event, locale: tag }))))
    } catch (err) {
      failed(err, translate(locale, 'xwhmServer.templateActions.previewCouldNotMade'))
    } finally {
      setBusy(null)
    }
  }

  const test = async (tag: LocaleCode) => {
    setBusy(tag)
    try {
      await apiPost(`${TEMPLATES}/test`, { event, locale: tag })
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.templateActions.testMessageHandedMailServer') })
    } catch (err) {
      failed(err, translate(locale, 'xwhmServer.templateActions.testMessageNotSent'))
    } finally {
      setBusy(null)
    }
  }

  return (
    <>
      {dirty && <p className="text-[13px] text-muted">{translate(locale, 'xwhmServer.templateActions.saveFirstPreviewTestChanges')}</p>}
      <Button variant="secondary" loading={busy === 'preview'} disabled={!event || dirty} onClick={() => void show()}>
        {translate(locale, 'xwhmServer.templateActions.previewTest')}
      </Button>
      <Button variant="secondary" disabled={!event} onClick={() => setResetting(true)}>
        {translate(locale, 'xwhmServer.templateActions.restoreOriginalText')}
      </Button>

      <Dialog
        open={preview !== null}
        onOpenChange={(open) => { if (!open) setPreview(null) }}
        title={translate(locale, 'xwhmServer.templateActions.templateSampleValues')}
        description={translate(locale, 'xwhmServer.templateActions.testMessageGoesServersAdministrator')}
        footer={<Button variant="secondary" onClick={() => setPreview(null)}>{t('common.close')}</Button>}
      >
        <div className="space-y-6">
          {preview?.map(message => (
            <section key={message.locale} className="space-y-2" aria-label={message.locale === 'ar' ? translate(locale, 'xwhmServer.templateActions.arabic') : translate(locale, 'xwhmServer.templateActions.english')}>
              <div dir={message.locale === 'ar' ? 'rtl' : 'ltr'} lang={message.locale} className="space-y-2 rounded-md border border-line p-4">
                <p className="wrap-anywhere font-medium text-text">{message.subject}</p>
                <p className="wrap-anywhere whitespace-pre-wrap text-[14px] text-text-2">{message.body}</p>
              </div>
              <Button size="sm" variant="secondary" loading={busy === message.locale} disabled={busy !== null} onClick={() => void test(message.locale)}>
                {message.locale === 'ar' ? translate(locale, 'xwhmServer.templateActions.sendArabicTest') : translate(locale, 'xwhmServer.templateActions.sendEnglishTest')}
              </Button>
            </section>
          ))}
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={resetting}
        onOpenChange={setResetting}
        title={translate(locale, 'xwhmServer.templateActions.restoreOriginalText')}
        description={translate(locale, 'xwhmServer.templateActions.englishArabicTextEventGo')}
        targetLabel={label}
        destructive
        confirmLabel={translate(locale, 'xwhmServer.common.restore')}
        onConfirm={async () => {
          await apiPost(`${TEMPLATES}/reset`, { event, expectedRevision: revision })
          await onReset()
        }}
      />
    </>
  )
}
