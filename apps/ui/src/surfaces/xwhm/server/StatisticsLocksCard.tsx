import { useMemo, useState } from 'react'
import { Button, Card, CardBody, CardHeader, ErrorState, Field, LiveFormNotice, Select, Skeleton, useToast } from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { ENGINE_NAMES, STATISTICS_ENGINES, type StatisticsEngine } from '../monitoring/types.ts'
import { extractErrorInfo } from './shared.tsx'
import './messages.ts'

interface StatisticsLocksView {
  readonly locks: Partial<Record<StatisticsEngine, boolean>>
  readonly revision: string
  readonly available: readonly StatisticsEngine[]
}

/** A reseller holds statistics engines on or off for every account it owns. */
export function StatisticsLocksCard() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const route = '/api/resellers/web-stats'
  const { data, error: loadError, reload } = useLiveResource(signal => apiGet<StatisticsLocksView>(route, { signal }))
  const saved = useMemo(() => (data ? { revision: data.revision, locks: data.locks } : null), [data])
  const form = useLiveForm(saved, { revision: '', locks: {} as StatisticsLocksView['locks'] })
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const choose = (engine: StatisticsEngine, choice: string) => {
    const { [engine]: _, ...rest } = form.values.locks
    form.set('locks', choice === 'free' ? rest : { ...rest, [engine]: choice === 'on' })
  }
  const save = async () => {
    setBusy(true)
    setProblem(null)
    try {
      await apiPut(route, form.values)
      form.markSaved()
      await reload()
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.statisticsLocksCard.statisticsChoiceSaved') })
    } catch (err) {
      setProblem(extractErrorInfo(err, locale))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card>
      <CardHeader
        title={translate(locale, 'xwhmServer.statisticsLocksCard.webStatisticsMyAccounts')}
        subtitle={translate(locale, 'xwhmServer.statisticsLocksCard.fixedEngineCannotChangedAccount')}
      />
      <CardBody>
        {!data ? (
          loadError ? <ErrorState message={extractErrorInfo(loadError, locale).message} onRetry={() => void reload()} /> : <Skeleton heightClass="h-24" />
        ) : (
          <form className="ds-form" noValidate onSubmit={(event) => { event.preventDefault(); void save() }}>
            <LiveFormNotice form={form} />
            {problem && <ErrorState failedAction={t('common.save')} message={problem.message} unknownOutcome={problem.unknownOutcome} />}
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
              {STATISTICS_ENGINES.filter(engine => data.available.includes(engine)).map((engine) => {
                const lock = form.values.locks[engine]
                return (
                  <Field key={engine} label={ENGINE_NAMES[engine]}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={lock === undefined ? 'free' : lock ? 'on' : 'off'}
                        onValueChange={choice => choose(engine, choice)}
                        options={[
                          { value: 'free', label: translate(locale, 'xwhmServer.statisticsLocksCard.accountOwnerChooses') },
                          { value: 'on', label: translate(locale, 'xwhmServer.statisticsLocksCard.always') },
                          { value: 'off', label: translate(locale, 'xwhmServer.statisticsLocksCard.alwaysOff') },
                        ]}
                      />
                    )}
                  </Field>
                )
              })}
            </div>
            <div className="flex justify-end">
              <Button type="submit" variant="primary" loading={busy}>{t('common.save')}</Button>
            </div>
          </form>
        )}
      </CardBody>
    </Card>
  )
}
