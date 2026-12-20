import { useState } from 'react'
import { Bdi, Button, Dialog, ErrorState, Field, Input, Select, Skeleton, useToast } from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { bi, extractErrorMessage, type AccountRecord } from './shared.tsx'

export interface HomeMoveView {
  readonly home: string
  readonly movingTo: string | null
  readonly running: boolean
  readonly roots: readonly { readonly path: string; readonly availableKb: number | null; readonly current: boolean }[]
}

export interface HomeMoveDialogProps {
  readonly account: Pick<AccountRecord, 'id' | 'username'>
  readonly onClose: () => void
  readonly onChanged: () => Promise<void> | void
}

/** Moves an account's home directory to another home root of the server. */
export function HomeMoveDialog({ account, onClose, onChanged }: HomeMoveDialogProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const route = `/api/accounts/${account.id}/rearrange`
  const { data, error: loadError, reload } = useLiveResource(signal => apiGet<HomeMoveView>(route, { signal }), { topics: ['state', 'job'], deps: [route] })
  const [root, setRoot] = useState('')
  const [typed, setTyped] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const others = data?.roots.filter(item => !item.current) ?? []
  const interrupted = Boolean(data?.movingTo) && !data?.running

  const run = async (change: () => Promise<string>) => {
    setBusy(true)
    setError(null)
    try {
      pushToast({ tone: 'ok', title: await change() })
      setTyped('')
      await Promise.all([reload(), onChanged()])
    } catch (err) {
      setError(extractErrorMessage(err, locale))
    } finally {
      setBusy(false)
    }
  }
  const move = () => run(async () => {
    await apiPost(route, { root })
    return bi(locale, 'The move started', 'بدأ النقل')
  })
  const settle = () => run(async () => {
    const { outcome } = await apiDelete<{ outcome: 'finished' | 'cancelled' }>(route)
    return outcome === 'finished'
      ? bi(locale, 'The move is finished', 'اكتمل النقل')
      : bi(locale, 'The account is back in its old home', 'عاد الحساب إلى مجلده السابق')
  })

  const problem = error ?? (loadError && !data ? extractErrorMessage(loadError, locale) : null)
  return (
    <Dialog
      open
      onOpenChange={(open) => { if (!open) onClose() }}
      busy={busy}
      title={bi(locale, 'Move home directory', 'نقل مجلد الحساب')}
      description={bi(
        locale,
        'The account is suspended and its mail waits until every file has moved. It then returns to its current state.',
        'يُعلَّق الحساب وينتظر بريده حتى تُنقل جميع الملفات، ثم يعود إلى حالته الحالية.',
      )}
      footer={
        <>
          <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.close')}</Button>
          {interrupted ? (
            <Button variant="primary" loading={busy} onClick={() => void settle()}>{bi(locale, 'Settle the move', 'إنهاء النقل')}</Button>
          ) : !data?.movingTo && others.length > 0 && (
            <Button variant="primary" loading={busy} disabled={!root || typed !== account.username} onClick={() => void move()}>
              {bi(locale, 'Move', 'نقل')}
            </Button>
          )}
        </>
      }
    >
      <div className="ds-form">
        {problem && <ErrorState message={problem.message} unknownOutcome={problem.unknownOutcome} />}
        {!data && !problem && <Skeleton heightClass="h-24" />}
        {data && (
          <p className="text-[14px] leading-(--ds-lh-14) text-text">
            {bi(locale, 'Current home', 'المجلد الحالي')}: <Bdi className="font-mono">{data.home}</Bdi>
          </p>
        )}
        {data?.movingTo ? (
          <p role="status" className="text-[14px] leading-(--ds-lh-14) text-text">
            {interrupted
              ? bi(locale, 'A move was interrupted. Settle it to finish it or to bring the account back, depending on what reached', 'توقف نقل سابق. أنهِه ليكتمل أو ليعود الحساب إلى مكانه، بحسب ما وصل إلى')
              : bi(locale, 'Moving to', 'يجري النقل إلى')}{' '}
            <Bdi className="font-mono">{data.movingTo}</Bdi>
          </p>
        ) : data && (others.length === 0 ? (
          <p className="text-[14px] leading-(--ds-lh-14) text-muted">
            {bi(locale, 'This server has no other home root. Mount one as', 'لا يوجد على هذا الخادم مسار آخر للمجلدات. اربط قرصًا على')} <Bdi className="font-mono">/home2</Bdi>.
          </p>
        ) : (
          <>
            <Field label={bi(locale, 'Move to', 'النقل إلى')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={root}
                  onValueChange={setRoot}
                  options={[
                    { value: '', label: bi(locale, 'Choose a home root', 'اختر مسارًا') },
                    ...others.map(item => ({
                      value: item.path,
                      label: toAsciiDigits(item.availableKb === null
                        ? item.path
                        : `${item.path} (${formatBytes(item.availableKb * 1024, locale)} ${bi(locale, 'free', 'متاحة')})`),
                    })),
                  ]}
                />
              )}
            </Field>
            <Field
              label={<>{bi(locale, 'Type the username to confirm', 'اكتب اسم المستخدم للتأكيد')}: <Bdi className="font-mono">{account.username}</Bdi></>}
              required
            >
              {({ id }) => (
                <Input id={id} value={typed} technicalLtr autoComplete="off" required onChange={event => setTyped(event.target.value)} />
              )}
            </Field>
          </>
        ))}
      </div>
    </Dialog>
  )
}
