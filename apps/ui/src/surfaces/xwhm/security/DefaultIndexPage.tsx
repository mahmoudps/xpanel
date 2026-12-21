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
  const { locale, text } = useSecurityText()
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
        title: text('Could not read domain index settings', 'تعذر قراءة إعدادات الفهرس للنطاق'),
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
        title: text('Preview failed', 'فشلت المعاينة'),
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
      title: text('Default index files saved', 'تم حفظ ملفات الفهرس الافتراضية'),
      description: domain,
    })
  }

  const reportFailure = (err: unknown) => {
    const info = describeApiError(err, locale)
    pushToast({
      tone: info.unknownOutcome ? 'warn' : 'bad',
      title: text('Could not update the index files', 'تعذر تحديث ملفات الفهرس'),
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
        title: text('Reset to default index order', 'تمت إعادة الترتيب الافتراضي للفهرس'),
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
        header: text('Domain', 'النطاق'),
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
        header: text('Kind', 'النوع'),
        sortValue: (row) => row.kind,
        mobileRole: 'secondary',
        cell: (row) => <StatusBadge tone="info" label={stateLabel(locale, row.kind)} />,
      },
      {
        id: 'siteType',
        header: text('Site runtime', 'بيئة الموقع'),
        sortValue: (row) => row.siteType,
        mobileRole: 'metric',
        cell: (row) => <StatusBadge tone="neutral" label={stateLabel(locale, row.siteType)} />,
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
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
              {text('Configure', 'ضبط')}
            </Button>
          </div>
        ),
      },
    ],
    [locale, text],
  )

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadList()}
      primaryAction={{
        label: text('Refresh', 'تحديث'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onClick: () => void loadList(),
      }}
    >
      <DataTable
        rows={domains}
        columns={columns}
        getRowId={(row) => row.name}
        getRowLabel={(row) => row.name}
        searchPlaceholder={text('Search domains...', 'ابحث في النطاقات...')}
        searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
        emptyTitle={text('No domains available', 'لا توجد نطاقات متاحة')}
        emptyDescription={text(
          'Create an account with a static or PHP domain to customize DirectoryIndex priorities.',
          'أنشئ حسابًا بنطاق ثابت أو PHP لتخصيص أولويات ملفات الفهرس.',
        )}
      />

      <Drawer
        open={Boolean(activeDomain)}
        onOpenChange={(open) => {
          if (!open) setActiveDomain(null)
        }}
        title={text('Default index files', 'ملفات الفهرس الافتراضية')}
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
                {text('Reset defaults', 'إعادة الافتراضي')}
              </Button>
              <Button
                variant="secondary"
                leadingIcon={<Eye className="size-4" aria-hidden="true" />}
                disabled={!detail.actions.preview}
                onClick={() => void handlePreview()}
              >
                {text('Preview directives', 'معاينة التوجيهات')}
              </Button>
              <Button
                variant="primary"
                loading={busy === 'save'}
                disabled={!detail.actions.save || busy !== null}
                onClick={() => void handleSave()}
              >
                {text('Save index order', 'حفظ ترتيب الفهرس')}
              </Button>
            </>
          )
        }
      >
        {detailLoading ? (
          <p className="text-[14px] text-muted">{text('Loading domain configuration...', 'جارٍ تحميل إعدادات النطاق...')}</p>
        ) : detail ? (
          <div className="ds-form">
            <div className="flex flex-wrap items-center gap-2">
              <StatusBadge tone="info" label={detail.configuration.engine} />
              <StatusBadge
                tone={detail.configuration.explicit ? 'ok' : 'neutral'}
                label={
                  detail.configuration.explicit
                    ? text('Custom override', 'تخصيص مخصص')
                    : text('Default order', 'الترتيب الافتراضي')
                }
              />
              {!detail.actions.save && (
                <StatusBadge tone="warn" label={text('Host-gated write', 'الكتابة مقيدة بالمضيف')} />
              )}
            </div>

            <Field
              label={text('Ordered index filenames (comma-separated)', 'أسماء ملفات الفهرس مرتبة (مفصولة بفاصلة)')}
              hint={text('Example: index.php, index.html, index.htm', 'مثال: index.php, index.html, index.htm')}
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
                title={text('Preview directives', 'معاينة التوجيهات')}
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
