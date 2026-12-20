import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { bi, extractErrorInfo } from './shared.tsx'

const SYSTEM_USERS = ['root', 'nobody', 'xpanel'] as const
type SystemUser = (typeof SYSTEM_USERS)[number]

interface SystemMail {
  readonly revision: string
  /** Null until saved here: the host's own aliases stay. */
  readonly forwards: Readonly<Record<SystemUser, string | null>> | null
}

const EMPTY = { root: '', nobody: '', xpanel: '', revision: '' }

/** Where mail to the system's own users goes. */
export function SystemMailCard() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(signal => apiGet<SystemMail>('/api/server/system-mail', { signal }))
  const [busy, setBusy] = useState(false)
  const saved = useMemo(
    () => data && {
      root: data.forwards?.root ?? '',
      nobody: data.forwards?.nobody ?? '',
      xpanel: data.forwards?.xpanel ?? '',
      revision: data.revision,
    },
    [data],
  )
  const form = useLiveForm(saved, EMPTY)

  const save = async () => {
    setBusy(true)
    try {
      await apiPut('/api/server/system-mail', {
        forwards: Object.fromEntries(SYSTEM_USERS.map(user => [user, form.values[user].trim() || null])),
        expectedRevision: form.values.revision,
      })
      form.markSaved()
      await reload()
      pushToast({ tone: 'ok', title: bi(locale, 'System mail forwarding saved', 'تم حفظ توجيه بريد النظام') })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({ tone: parsed.unknownOutcome ? 'warn' : 'bad', title: bi(locale, 'System mail forwarding was not saved', 'لم يُحفظ توجيه بريد النظام'), description: parsed.message })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card>
      <CardHeader
        title={bi(locale, 'System mail forwarding', 'توجيه بريد النظام')}
        subtitle={bi(locale, 'Send mail for the server’s own users to an address or a hosting account.', 'إرسال بريد مستخدمي الخادم إلى عنوان بريد أو حساب استضافة.')}
      />
      <CardBody className="ds-form">
        {error ? <ErrorState message={extractErrorInfo(error, locale).message} onRetry={reload} /> : (
          <>
            <LiveFormNotice form={form} />
            {data && data.forwards === null && (
              <p className="text-[13px] text-muted">{bi(locale, 'Nothing is saved here yet; the server keeps its own aliases.', 'لا يوجد شيء محفوظ هنا بعد، ويحتفظ الخادم بأسمائه البديلة.')}</p>
            )}
            <div className="grid grid-cols-1 gap-4 md:grid-cols-3">
              {SYSTEM_USERS.map(user => (
                <Field
                  key={user}
                  label={<Bdi className="font-mono">{user}</Bdi>}
                  hint={bi(locale, 'Empty keeps no forward.', 'الفارغ يعني بلا توجيه.')}
                >
                  {({ id, describedBy }) => (
                    <Input id={id} aria-describedby={describedBy} technicalLtr disabled={!data} value={form.values[user]} onChange={event => form.set(user, event.target.value)} />
                  )}
                </Field>
              ))}
            </div>
          </>
        )}
      </CardBody>
      <CardFooter>
        <Button variant="primary" loading={busy} disabled={!data} onClick={() => void save()}>{t('common.save')}</Button>
      </CardFooter>
    </Card>
  )
}
