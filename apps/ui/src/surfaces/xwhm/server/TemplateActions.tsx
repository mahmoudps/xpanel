import { useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiPost } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { bi, extractErrorInfo } from './shared.tsx'

const TEMPLATES = '/api/server/notification-templates'

interface Rendered {
  readonly locale: LocaleCode
  readonly subject: string
  readonly body: string
}

interface TemplateActionsProps {
  readonly event: string
  readonly revision: string
  /** Unsaved text is not what the preview, the test message or the reset works on. */
  readonly dirty: boolean
  readonly onReset: () => Promise<void>
}

/** Preview with sample values, a test message to the administrator, and the original text. */
export function TemplateActions({ event, revision, dirty, onReset }: TemplateActionsProps) {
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
      failed(err, bi(locale, 'The preview could not be made', 'تعذرت المعاينة'))
    } finally {
      setBusy(null)
    }
  }

  const test = async (tag: LocaleCode) => {
    setBusy(tag)
    try {
      await apiPost(`${TEMPLATES}/test`, { event, locale: tag })
      pushToast({ tone: 'ok', title: bi(locale, 'Test message handed to the mail server', 'سُلّمت رسالة الاختبار إلى خادم البريد') })
    } catch (err) {
      failed(err, bi(locale, 'The test message was not sent', 'لم تُرسل رسالة الاختبار'))
    } finally {
      setBusy(null)
    }
  }

  return (
    <>
      {dirty && <p className="text-[13px] text-muted">{bi(locale, 'Save first to preview or test your changes.', 'احفظ أولاً لمعاينة تغييراتك أو اختبارها.')}</p>}
      <Button variant="secondary" loading={busy === 'preview'} disabled={!event || dirty} onClick={() => void show()}>
        {bi(locale, 'Preview and test', 'معاينة واختبار')}
      </Button>
      <Button variant="secondary" disabled={!event} onClick={() => setResetting(true)}>
        {bi(locale, 'Restore original text', 'استعادة النص الأصلي')}
      </Button>

      <Dialog
        open={preview !== null}
        onOpenChange={(open) => { if (!open) setPreview(null) }}
        title={bi(locale, 'Template with sample values', 'القالب بقيم تجريبية')}
        description={bi(locale, 'A test message goes to the server’s administrator address.', 'تُرسل رسالة الاختبار إلى عنوان مدير الخادم.')}
        footer={<Button variant="secondary" onClick={() => setPreview(null)}>{t('common.close')}</Button>}
      >
        <div className="space-y-6">
          {preview?.map(message => (
            <section key={message.locale} className="space-y-2" aria-label={message.locale === 'ar' ? bi(locale, 'Arabic', 'العربية') : bi(locale, 'English', 'الإنجليزية')}>
              <div dir={message.locale === 'ar' ? 'rtl' : 'ltr'} lang={message.locale} className="space-y-2 rounded-md border border-line p-4">
                <p className="wrap-anywhere font-medium text-text">{message.subject}</p>
                <p className="wrap-anywhere whitespace-pre-wrap text-[14px] text-text-2">{message.body}</p>
              </div>
              <Button size="sm" variant="secondary" loading={busy === message.locale} disabled={busy !== null} onClick={() => void test(message.locale)}>
                {message.locale === 'ar' ? bi(locale, 'Send Arabic test', 'إرسال اختبار بالعربية') : bi(locale, 'Send English test', 'إرسال اختبار بالإنجليزية')}
              </Button>
            </section>
          ))}
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={resetting}
        onOpenChange={setResetting}
        title={bi(locale, 'Restore original text', 'استعادة النص الأصلي')}
        description={bi(locale, 'The English and Arabic text of this event go back to the original. Your text is lost and cannot be brought back.', 'يعود النص الإنجليزي والعربي لهذا الحدث إلى الأصل، ويُفقد نصك ولا يمكن استرجاعه.')}
        targetLabel={event}
        destructive
        confirmLabel={bi(locale, 'Restore', 'استعادة')}
        onConfirm={async () => {
          await apiPost(`${TEMPLATES}/reset`, { event, expectedRevision: revision })
          await onReset()
        }}
      />
    </>
  )
}
