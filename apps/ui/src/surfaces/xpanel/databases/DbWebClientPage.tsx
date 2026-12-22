import { ExternalLink, RefreshCw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDuration, formatNumber } from '../../../lib/formatters.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import { fetchDbWebClient, requestDbWebClientSignon } from './api.ts'
import type { DbWebClientId, WorkspacePageProps } from './types.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

interface CheckStep {
  readonly id: string
  readonly labelKey:
    | 'xpanelDatabases.webclient.step.pkgPma'
    | 'xpanelDatabases.webclient.step.pkgPg'
    | 'xpanelDatabases.webclient.step.public'
    | 'xpanelDatabases.webclient.step.cfg'
    | 'xpanelDatabases.webclient.step.bridge'
    | 'xpanelDatabases.webclient.step.pmaCfg'
    | 'xpanelDatabases.webclient.step.pgScope'
    | 'xpanelDatabases.webclient.step.ticket'
    | 'xpanelDatabases.webclient.step.mariaAdmin'
    | 'xpanelDatabases.webclient.step.pgRunning'
  readonly reasons: readonly string[]
}

const PMA_STEPS: readonly CheckStep[] = [
  { id: 'pkg', labelKey: 'xpanelDatabases.webclient.step.pkgPma', reasons: ['packages-unread', 'package-missing'] },
  { id: 'public', labelKey: 'xpanelDatabases.webclient.step.public', reasons: ['local-only'] },
  { id: 'cfg', labelKey: 'xpanelDatabases.webclient.step.cfg', reasons: ['config-missing', 'config-invalid'] },
  { id: 'bridge', labelKey: 'xpanelDatabases.webclient.step.bridge', reasons: ['bridge-missing', 'bridge-modified'] },
  { id: 'pma-cfg', labelKey: 'xpanelDatabases.webclient.step.pmaCfg', reasons: ['phpmyadmin-config-missing', 'phpmyadmin-config-modified'] },
  { id: 'ticket', labelKey: 'xpanelDatabases.webclient.step.ticket', reasons: ['ticket-directory-unsafe'] },
  { id: 'admin', labelKey: 'xpanelDatabases.webclient.step.mariaAdmin', reasons: ['database-admin-unavailable'] },
]

const PGADMIN_STEPS: readonly CheckStep[] = [
  { id: 'pkg', labelKey: 'xpanelDatabases.webclient.step.pkgPg', reasons: ['packages-unread', 'package-missing', 'no-distribution-package'] },
  { id: 'cfg', labelKey: 'xpanelDatabases.webclient.step.cfg', reasons: ['config-missing', 'config-invalid'] },
  { id: 'bridge', labelKey: 'xpanelDatabases.webclient.step.bridge', reasons: ['bridge-missing', 'bridge-modified'] },
  { id: 'scope', labelKey: 'xpanelDatabases.webclient.step.pgScope', reasons: ['client-config-missing', 'client-config-unscoped'] },
  { id: 'ticket', labelKey: 'xpanelDatabases.webclient.step.ticket', reasons: ['ticket-directory-unsafe'] },
  { id: 'pg', labelKey: 'xpanelDatabases.webclient.step.pgRunning', reasons: ['postgresql-unavailable'] },
]

function submitSignonPost(action: string, ticket: string): void {
  const form = document.createElement('form')
  const field = document.createElement('input')
  form.method = 'post'
  form.action = action
  form.target = '_blank'
  form.rel = 'noopener noreferrer'
  form.hidden = true
  field.type = 'hidden'
  field.name = 'ticket'
  field.value = ticket
  form.append(field)
  document.body.append(form)
  try {
    form.submit()
  } finally {
    form.remove()
  }
}

function DbWebClientView({ client, surface, section, page }: WorkspacePageProps & { readonly client: DbWebClientId }) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const manageRoute = client === 'phpmyadmin' ? '/databases/mariadb' : '/databases/postgresql'
  const openLabel = client === 'phpmyadmin' ? t('xpanelDatabases.webclient.openPma') : t('xpanelDatabases.webclient.openPgAdmin')

  const [launching, setLaunching] = useState(false)
  const [launchError, setLaunchError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const { data: status, loading, error: loadError, reload: loadStatus } = useLiveResource(
    () => fetchDbWebClient(client),
    { deps: [client] },
  )
  const error = useMemo(
    () =>
      launchError ?? (loadError
        ? {
            message: loadError instanceof ApiError ? loadError.message : t('states.errorDefaultBody'),
            unknownOutcome: loadError instanceof ApiError ? loadError.unknownOutcome : false,
          }
        : null),
    [launchError, loadError, t],
  )

  const signonState = status?.signon?.state ?? (status?.available ? 'ready' : 'unavailable')
  const signonReason = status?.signon?.reason ?? null
  const signonReady = signonState === 'ready'
  const needsPgDatabase = client === 'phppgadmin' && status?.databases === 0
  const canLaunch = signonReady && !needsPgDatabase && !launching && !loading

  const capabilityState: CapabilityState = useMemo(() => {
    if (!status) return error ? 'unavailable' : (page.disposition ?? 'verified')
    if (signonState === 'ready' && !needsPgDatabase) return 'verified'
    if (signonState === 'unavailable') return 'unavailable'
    return 'host-gated'
  }, [status, error, page.disposition, signonState, needsPgDatabase])

  const signonLabel = useMemo(() => {
    if (signonState === 'ready') return t('xpanelDatabases.webclient.ready')
    if (signonState === 'not-installed') return t('xpanelDatabases.webclient.notInstalled')
    if (signonState === 'no-package') return t('xpanelDatabases.webclient.noPackage')
    if (signonState === 'not-configured') return t('xpanelDatabases.webclient.notConfigured')
    return t('common.unavailable')
  }, [signonState, t])

  const steps = client === 'phpmyadmin' ? PMA_STEPS : PGADMIN_STEPS
  const failedIndex = useMemo(() => {
    if (!status) return -1
    if (signonReason === null) return signonState === 'ready' ? steps.length : -1
    return steps.findIndex(step => step.reasons.includes(signonReason))
  }, [status, signonReason, signonState, steps])

  const handleLaunch = async () => {
    if (!canLaunch) return
    setLaunching(true)
    setLaunchError(null)
    try {
      const ticketRes = await requestDbWebClientSignon(client)
      const action = ticketRes.action ?? ticketRes.data?.action
      const ticket = ticketRes.ticket ?? ticketRes.data?.ticket
      if (!action || !ticket) {
        const msg = t('states.errorDefaultBody')
        setLaunchError({ message: msg, unknownOutcome: false })
        pushToast({ title: pageTitle, description: msg, tone: 'bad' })
        return
      }
      submitSignonPost(action, ticket)
      pushToast({ title: pageTitle, description: t('xpanelDatabases.webclient.launched'), tone: 'ok' })
    } catch (err) {
      const msg = err instanceof ApiError ? err.message : t('states.errorDefaultBody')
      setLaunchError({
        message: msg,
        unknownOutcome: err instanceof ApiError ? err.unknownOutcome : false,
      })
      pushToast({ title: pageTitle, description: msg, tone: 'bad' })
    } finally {
      setLaunching(false)
    }
  }

  const accountName = status?.context?.username ?? principal?.username ?? '—'

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: openLabel,
          icon: <ExternalLink className="size-4" />,
          disabled: !canLaunch,
          onClick: () => { void handleLaunch() },
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            disabled: loading,
            onSelect: () => { void loadStatus() },
          },
        ]}
      />

      {error && (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={loadStatus}
        />
      )}

      {loading ? (
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
          <div className="lg:col-span-7"><Skeleton heightClass="h-64" /></div>
          <div className="lg:col-span-5"><Skeleton heightClass="h-64" /></div>
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
          <Card className="lg:col-span-7">
            <CardHeader
              title={t('xpanelDatabases.webclient.signonStatus')}
              subtitle={client === 'phpmyadmin' ? t('xpanelDatabases.webclient.pmaSummary') : t('xpanelDatabases.webclient.pgAdminSummary')}
              actions={
                <StatusBadge
                  tone={signonReady && !needsPgDatabase ? 'ok' : signonState === 'unavailable' ? 'neutral' : 'warn'}
                  label={signonLabel}
                />
              }
            />
            <CardBody>
              <dl className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <div>
                  <dt className="text-[13px] leading-[20px] text-muted">{t('xpanelDatabases.common.account')}</dt>
                  <dd className="mt-1 font-mono text-[14px] leading-[22px] text-text">
                    <Bdi>{accountName}</Bdi>
                  </dd>
                </div>

                <div>
                  <dt className="text-[13px] leading-[20px] text-muted">{t('xpanelDatabases.webclient.packageStatus')}</dt>
                  <dd className="mt-1">
                    {(status?.installed ?? (status?.available ? true : null)) === true ? (
                      <StatusBadge tone="ok" label={t('common.yes')} />
                    ) : status?.installed === false ? (
                      <StatusBadge tone="warn" label={t('common.no')} />
                    ) : (
                      <StatusBadge tone="neutral" label={t('common.unavailable')} />
                    )}
                  </dd>
                </div>

                <div>
                  <dt className="text-[13px] leading-[20px] text-muted">{t('xpanelDatabases.webclient.includedDbs')}</dt>
                  <dd className="mt-1 text-[14px] leading-[22px] font-semibold text-text tabular-nums">
                    {status?.databases === null || status?.databases === undefined
                      ? '—'
                      : formatNumber(status.databases, locale)}
                  </dd>
                </div>

                {client === 'phppgadmin' && (
                  <div>
                    <dt className="text-[13px] leading-[20px] text-muted">{t('xpanelDatabases.webclient.pgServer')}</dt>
                    <dd className="mt-1">
                      {status?.postgresql === true ? (
                        <StatusBadge tone="ok" label={t('xpanelDatabases.pg.serverRunning')} />
                      ) : status?.postgresql === false ? (
                        <StatusBadge tone="warn" label={t('xpanelDatabases.webclient.notInstalled')} />
                      ) : (
                        <StatusBadge tone="neutral" label={t('common.unavailable')} />
                      )}
                    </dd>
                  </div>
                )}

                <div>
                  <dt className="text-[13px] leading-[20px] text-muted">{t('xpanelDatabases.webclient.sessionDuration')}</dt>
                  <dd className="mt-1 text-[14px] leading-[22px] text-text tabular-nums">
                    {formatDuration(status?.sessionSeconds ?? 1800, locale)}
                  </dd>
                </div>

                <div>
                  <dt className="text-[13px] leading-[20px] text-muted">{t('xpanelDatabases.webclient.ticketValidity')}</dt>
                  <dd className="mt-1 text-[14px] leading-[22px] text-text tabular-nums">
                    {formatDuration(status?.ticketSeconds ?? 60, locale)}
                  </dd>
                </div>
              </dl>

              {needsPgDatabase && (
                <div className="mt-4">
                  <ErrorState message={t('xpanelDatabases.webclient.needPgDb')} />
                </div>
              )}
            </CardBody>
            <CardFooter className="justify-between">
              <Link to={manageRoute} className="ds-btn ds-btn--secondary">
                {t('xpanelDatabases.webclient.manageDbs')}
              </Link>
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  variant="secondary"
                  leadingIcon={<RefreshCw className="size-4" />}
                  disabled={loading}
                  onClick={() => { void loadStatus() }}
                >
                  {t('common.refresh')}
                </Button>
                <Button
                  variant="primary"
                  leadingIcon={<ExternalLink className="size-4" />}
                  loading={launching}
                  disabled={!canLaunch}
                  onClick={() => { void handleLaunch() }}
                >
                  {openLabel}
                </Button>
              </div>
            </CardFooter>
          </Card>

          <Card className="lg:col-span-5">
            <CardHeader
              title={t('xpanelDatabases.webclient.checksTitle')}
              subtitle={t('xpanelDatabases.webclient.checksNote')}
            />
            <CardBody>
              <ol className="list-none p-0 space-y-3">
                {steps.map((step, index) => {
                  const passed = failedIndex >= 0 && index < failedIndex
                  const failed = failedIndex >= 0 && index === failedIndex
                  const tone = passed ? 'ok' : failed ? 'bad' : 'neutral'
                  const label = passed
                    ? t('xpanelDatabases.webclient.passed')
                    : failed
                      ? t('xpanelDatabases.webclient.failed')
                      : t('xpanelDatabases.webclient.skipped')
                  return (
                    <li
                      key={step.id}
                      className="flex items-center justify-between gap-3 rounded-control border border-line bg-subtle px-3 py-2"
                    >
                      <span className="text-[13px] leading-[20px] text-text">{t(step.labelKey)}</span>
                      <StatusBadge tone={tone} label={label} />
                    </li>
                  )
                })}
              </ol>
            </CardBody>
          </Card>
        </div>
      )}
    </div>
  )
}

export function PhpMyAdminPage(props: WorkspacePageProps) {
  return <DbWebClientView {...props} client="phpmyadmin" />
}

export function PhpPgAdminPage(props: WorkspacePageProps) {
  return <DbWebClientView {...props} client="phppgadmin" />
}
