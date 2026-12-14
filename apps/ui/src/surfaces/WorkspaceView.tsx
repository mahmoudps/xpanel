import { useMemo, useState } from 'react'
import { Card } from '../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../components/DataTable.tsx'
import { Field } from '../components/Field.tsx'
import { Input } from '../components/Input.tsx'
import { LiveReadState } from '../components/LiveReadState.tsx'
import { PageHeader } from '../components/PageHeader.tsx'
import { StatStrip, type StatItem } from '../components/StatStrip.tsx'
import { StatusBadge } from '../components/StatusBadge.tsx'
import { useToast } from '../components/Toast.tsx'
import { Wizard } from '../components/Wizard.tsx'
import { useAuth } from '../lib/auth-context.tsx'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import type { RoutePageDef, RouteSectionDef, Surface } from '../lib/types.ts'
import { getDefaultHomeRoute } from './manifests.ts'

export interface WorkspaceViewProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

interface WorkspaceRecord {
  readonly id: string
  readonly name: string
  readonly scope: string
  readonly status: 'ok' | 'warn' | 'neutral'
}

export default function WorkspaceView({ surface, section, page }: WorkspaceViewProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()
  const [wizardDomain, setWizardDomain] = useState('')

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const homeRoute = getDefaultHomeRoute(surface)
  const capabilityState = page.disposition ?? 'verified'

  const breadcrumbs = useMemo(() => {
    if (page.route === homeRoute) {
      return [{ label: pageTitle }]
    }
    return [
      { label: sectionTitle },
      { label: pageTitle },
    ]
  }, [page.route, homeRoute, sectionTitle, pageTitle])

  const tableRows = useMemo<WorkspaceRecord[]>(() => [
    {
      id: `${page.id}-primary`,
      name: pageTitle,
      scope: sectionTitle,
      status: capabilityState === 'verified' ? 'ok' : capabilityState === 'host-gated' ? 'warn' : 'neutral',
    },
  ], [page.id, pageTitle, sectionTitle, capabilityState])

  const columns = useMemo<DataTableColumn<WorkspaceRecord>[]>(() => [
    {
      id: 'name',
      header: t('workspace.sampleItemColumn'),
      cell: row => <span className="font-medium text-text">{row.name}</span>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'scope',
      header: t('workspace.sampleScopeColumn'),
      cell: row => <span className="text-text-2">{row.scope}</span>,
      sortValue: row => row.scope,
      mobileRole: 'secondary',
    },
    {
      id: 'status',
      header: t('workspace.sampleStatusColumn'),
      cell: () => <LiveReadState state={capabilityState} />,
      mobileRole: 'metric',
    },
  ], [t, capabilityState])

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'template',
      label: t('workspace.templateLabel'),
      value: page.template,
      badge: {
        tone: capabilityState === 'verified' ? 'ok' : capabilityState === 'host-gated' ? 'warn' : 'neutral',
        label: capabilityState === 'verified'
          ? t('states.verified')
          : capabilityState === 'host-gated'
            ? t('states.hostGated')
            : t('states.unavailable'),
      },
    },
    {
      id: 'principal',
      label: t('auth.usernameLabel'),
      value: principal?.username ?? '—',
    },
    {
      id: 'surface',
      label: t('workspace.sampleScopeColumn'),
      value: surface.toUpperCase(),
    },
    {
      id: 'rows',
      label: t('common.status'),
      value: formatNumber(tableRows.length, locale),
      sparkline: [12, 18, 16, 24, 22, 28],
    },
  ], [t, page.template, capabilityState, principal, surface, tableRows.length, locale])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={
          page.primaryAction
            ? {
                label: page.primaryAction,
                disabled: capabilityState === 'unavailable',
                onClick: () => {
                  pushToast({
                    title: pageTitle,
                    description: page.primaryAction ?? undefined,
                    tone: 'info',
                  })
                },
              }
            : undefined
        }
      />

      {page.template === 'list' || page.template === 'log' || page.template === 'matrix' ? (
        <DataTable
          rows={tableRows}
          columns={columns}
          getRowId={row => row.id}
          getRowLabel={row => row.name}
          selectable
          searchable
        />
      ) : page.template === 'wizard' ? (
        <Wizard
          steps={[
            {
              id: 'configure',
              title: pageTitle,
              description: t('workspace.batchReady'),
              content: (
                <div className="ds-form">
                  <Field label={t('workspace.sampleItemColumn')}>
                    {({ id }) => (
                      <Input
                        id={id}
                        value={wizardDomain}
                        onChange={(e) => setWizardDomain(e.target.value)}
                        placeholder={pageTitle}
                      />
                    )}
                  </Field>
                </div>
              ),
            },
            {
              id: 'review',
              title: t('wizard.summaryTitle'),
              content: (
                <p className="m-0 text-[14px] leading-[22px] text-text-2">
                  {t('workspace.batchReady')}
                </p>
              ),
            },
          ]}
          summaryItems={[
            { label: t('workspace.sampleScopeColumn'), value: sectionTitle },
            { label: t('workspace.capabilityStateLabel'), value: <StatusBadge tone={capabilityState === 'verified' ? 'ok' : 'warn'} label={capabilityState} /> },
          ]}
          onSubmit={() => {
            pushToast({ title: pageTitle, tone: 'ok' })
          }}
        />
      ) : (
        <div className="space-y-6">
          <StatStrip items={stats} />
          <Card>
            <p className="m-0 text-[14px] leading-[22px] text-text-2">
              {t('workspace.batchReady')}
            </p>
          </Card>
        </div>
      )}
    </div>
  )
}
