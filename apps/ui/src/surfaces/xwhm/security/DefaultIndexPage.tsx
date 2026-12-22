import { useMemo, useRef, useState } from 'react'
import { Eye, FileCode2, RefreshCw, RotateCcw } from 'lucide-react'
import {
  Bdi,
  Button,
  CodeBlock,
  DataTable,
  Drawer,
  Field,
  Input,
  StatusBadge,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

interface DefaultIndexDomainRow {
  readonly name: string
  readonly kind: string
  readonly siteType: string
}

interface DefaultIndexListResp {
  readonly source: string
  readonly domains: readonly DefaultIndexDomainRow[]
}

interface DomainIndexDetail {
  readonly configuration: {
    readonly state: string
    readonly domain: { readonly name: string; readonly siteType: string; readonly kind: string }
    readonly engine: string
    readonly indexFiles: readonly string[]
    readonly explicit: boolean
    readonly revision: string
  }
  readonly actions: {
    readonly preview: boolean
    readonly save: boolean
    readonly reset: boolean
  }
  readonly preview?: {
    readonly indexFiles: readonly string[]
    readonly engine: string
    readonly lines: readonly string[]
  }
}

export function DefaultIndexPage(props: WorkspacePageProps) {
  const { locale, t } = useSecurityText()
  const { pushToast } = useToast()

  const { data, loading, error, reload: loadList } = useLiveResource((signal) =>
    apiGet<DefaultIndexListResp>('/api/server/default-index', { signal }),
  )
  const domains = data?.domains ?? []

  const [activeDomain, setActiveDomain] = useState<string | null>(null)
  const shownDomain = useRef<string | null>(null)
  const [detailLoading, setDetailLoading] = useState(false)
  const [detail, setDetail] = useState<DomainIndexDetail | null>(null)
  const [indexFilesText, setIndexFilesText] = useState('')
  const [previewLines, setPreviewLines] = useState<readonly string[] | null>(null)
  const [busy, setBusy] = useState<'save' | 'reset' | null>(null)

  const openDomain = async (domainName: string) => {
    shownDomain.current = domainName
    setActiveDomain(domainName)
    setDetail(null)
    setPreviewLines(null)
    setDetailLoading(true)
    try {
      const res = await apiGet<DomainIndexDetail>(`/api/server/default-index/${encodeURIComponent(domainName)}`)
      setDetail(res)
      setIndexFilesText(res.configuration.indexFiles.join(', '))
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.defaultIndex.couldNotReadDomainIndex'),
        description: describeApiError(err, locale).message,
      })
      setActiveDomain(null)
    } finally {
      setDetailLoading(false)
    }
  }

  const handlePreview = async () => {
    if (!activeDomain || !detail) return
    try {
      const res = await apiPost<DomainIndexDetail>(
        `/api/server/default-index/${encodeURIComponent(activeDomain)}/preview`,
        {
          expectedRevision: detail.configuration.revision,
          indexFiles: indexFilesText,
        },
      )
      setPreviewLines(res.preview?.lines ?? [])
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.previewFailed'),
        description: describeApiError(err, locale).message,
      })
    }
  }

  const saveIndexFiles = async (domain: string, expectedRevision: string, indexFiles: string) => {
    const res = await apiPut<DomainIndexDetail>(`/api/server/default-index/${encodeURIComponent(domain)}`, {
      expectedRevision,
      indexFiles,
      confirmation: domain,
    })
    // Undo can finish after another domain was opened; that domain's form stays as it is.
    if (shownDomain.current === domain) {
      setDetail(res)
      setIndexFilesText(res.configuration.indexFiles.join(', '))
      setPreviewLines(null)
    }
    pushToast({
      tone: 'ok',
      title: t('xwhmSecurity.defaultIndex.defaultIndexFilesSaved'),
      description: domain,
    })
  }

  const reportFailure = (err: unknown) => {
    const info = describeApiError(err, locale)
    pushToast({
      tone: info.unknownOutcome ? 'warn' : 'bad',
      title: t('xwhmSecurity.defaultIndex.couldNotUpdateIndexFiles'),
      description: info.message,
    })
  }

  const handleSave = async () => {
    if (!activeDomain || !detail) return
    setBusy('save')
    try {
      await saveIndexFiles(activeDomain, detail.configuration.revision, indexFilesText)
    } catch (err) {
      reportFailure(err)
    } finally {
      setBusy(null)
    }
  }

  const handleReset = async () => {
    if (!activeDomain || !detail) return
    const domain = activeDomain
    const previous = detail.configuration.indexFiles.join(', ')
    setBusy('reset')
    try {
      const res = await apiPost<DomainIndexDetail>(`/api/server/default-index/${encodeURIComponent(domain)}/reset`, {
        expectedRevision: detail.configuration.revision,
        confirmation: domain,
      })
      setDetail(res)
      setIndexFilesText(res.configuration.indexFiles.join(', '))
      setPreviewLines(null)
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.defaultIndex.resetDefaultIndexOrder'),
        description: domain,
        onUndo: () => saveIndexFiles(domain, res.configuration.revision, previous),
      })
    } catch (err) {
      reportFailure(err)
    } finally {
      setBusy(null)
    }
  }

  const columns = useMemo<DataTableColumn<DefaultIndexDomainRow>[]>(
    () => [
      {
        id: 'name',
        header: t('xwhmSecurity.common.domain'),
        sortValue: (row) => row.name,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.name}</Bdi>
          </span>
        ),
      },
      {
        id: 'kind',
        header: t('xwhmSecurity.common.kind'),
        sortValue: (row) => row.kind,
        mobileRole: 'secondary',
        cell: (row) => <StatusBadge tone="info" label={stateLabel(locale, row.kind)} />,
      },
      {
        id: 'siteType',
        header: t('xwhmSecurity.defaultIndex.siteRuntime'),
        sortValue: (row) => row.siteType,
        mobileRole: 'metric',
        cell: (row) => <StatusBadge tone="neutral" label={stateLabel(locale, row.siteType)} />,
      },
      {
        id: 'actions',
        header: t('xwhmSecurity.common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end">
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<FileCode2 className="size-3.5" aria-hidden="true" />}
              onClick={() => void openDomain(row.name)}
            >
              {t('xwhmSecurity.defaultIndex.configure')}
            </Button>
          </div>
        ),
      },
    ],
    [locale, t],
  )

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadList()}
      primaryAction={{
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onClick: () => void loadList(),
      }}
    >
      <DataTable
        rows={domains}
        columns={columns}
        getRowId={(row) => row.name}
        getRowLabel={(row) => row.name}
        searchPlaceholder={t('xwhmSecurity.common.searchDomains')}
        searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
        emptyTitle={t('xwhmSecurity.defaultIndex.noDomainsAvailable')}
        emptyDescription={t('xwhmSecurity.defaultIndex.createAccountStaticPhpDomain')}
      />

      <Drawer
        open={Boolean(activeDomain)}
        onOpenChange={(open) => {
          if (!open) setActiveDomain(null)
        }}
        title={t('xwhmSecurity.defaultIndex.defaultIndexFiles')}
        description={activeDomain ?? undefined}
        footer={
          detail && (
            <>
              <Button
                variant="ghost"
                leadingIcon={<RotateCcw className="size-4" aria-hidden="true" />}
                loading={busy === 'reset'}
                disabled={!detail.actions.reset || busy !== null}
                onClick={() => void handleReset()}
              >
                {t('xwhmSecurity.defaultIndex.resetDefaults')}
              </Button>
              <Button
                variant="secondary"
                leadingIcon={<Eye className="size-4" aria-hidden="true" />}
                disabled={!detail.actions.preview}
                onClick={() => void handlePreview()}
              >
                {t('xwhmSecurity.defaultIndex.previewDirectives')}
              </Button>
              <Button
                variant="primary"
                loading={busy === 'save'}
                disabled={!detail.actions.save || busy !== null}
                onClick={() => void handleSave()}
              >
                {t('xwhmSecurity.defaultIndex.saveIndexOrder')}
              </Button>
            </>
          )
        }
      >
        {detailLoading ? (
          <p className="text-[14px] text-muted">{t('xwhmSecurity.defaultIndex.loadingDomainConfiguration')}</p>
        ) : detail ? (
          <div className="ds-form">
            <div className="flex flex-wrap items-center gap-2">
              <StatusBadge tone="info" label={detail.configuration.engine} />
              <StatusBadge
                tone={detail.configuration.explicit ? 'ok' : 'neutral'}
                label={
                  detail.configuration.explicit
                    ? t('xwhmSecurity.defaultIndex.customOverride')
                    : t('xwhmSecurity.defaultIndex.defaultOrder')
                }
              />
              {!detail.actions.save && (
                <StatusBadge tone="warn" label={t('xwhmSecurity.defaultIndex.hostgatedWrite')} />
              )}
            </div>

            <Field
              label={t('xwhmSecurity.defaultIndex.orderedIndexFilenamesCommaseparated')}
              hint={t('xwhmSecurity.defaultIndex.exampleIndexPhpIndexHtml')}
            >
              {({ id }) => (
                <Input
                  id={id}
                  value={indexFilesText}
                  onChange={(e) => setIndexFilesText(e.target.value)}
                  technicalLtr
                />
              )}
            </Field>

            {previewLines && previewLines.length > 0 && (
              <CodeBlock
                title={t('xwhmSecurity.defaultIndex.previewDirectives')}
                language={detail.configuration.engine === 'apache' ? 'Apache' : 'OpenLiteSpeed'}
                code={previewLines.join('\n')}
              />
            )}
          </div>
        ) : null}
      </Drawer>
    </SecurityPageShell>
  )
}
