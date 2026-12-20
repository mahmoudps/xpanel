import { Download, Globe, Plus, RefreshCw, Save, Trash2, Upload } from 'lucide-react'
import { useMemo, useRef, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Switch,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

interface LocaleRow {
  readonly tag: string
  readonly name: string
  readonly nativeName: string
  readonly dir: 'ltr' | 'rtl'
  readonly source: 'built-in' | 'copy'
  readonly offered: boolean
  readonly messages: number
  readonly override: boolean
  readonly overrideState?: string
  readonly runtime?: boolean
}

interface LanguagesResponse {
  readonly locales: readonly LocaleRow[]
  readonly defaultLocale: string
  readonly policyState: string
  readonly updatedAt: string | null
  readonly revision: string
  readonly copies: readonly {
    readonly tag: string
    readonly name: string
    readonly source: string
    readonly messages: number
    readonly active: boolean
  }[]
}

export default function LanguagesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadLanguages } = useLiveResource((signal) =>
    apiGet<LanguagesResponse>('/api/server/panel/languages', { signal }),
  )
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const savedPolicy = useMemo(
    () =>
      data
        ? {
            offered: data.locales.filter((l) => l.offered).map((l) => l.tag),
            defaultLocale: data.defaultLocale,
            revision: data.revision,
          }
        : null,
    [data],
  )
  const policyForm = useLiveForm(savedPolicy, { offered: [] as string[], defaultLocale: 'en', revision: '' })
  const { offered, defaultLocale } = policyForm.values
  const setOffered = (update: (prev: string[]) => string[]) =>
    policyForm.setValues((current) => ({ ...current, offered: update(current.offered) }))
  const setDefaultLocale = (value: string) => policyForm.set('defaultLocale', value)
  const [savingPolicy, setSavingPolicy] = useState(false)

  const [copyDrawerOpen, setCopyDrawerOpen] = useState(false)
  const [newCopyTag, setNewCopyTag] = useState('')
  const [copySourceTag, setCopySourceTag] = useState('en')
  const [creatingCopy, setCreatingCopy] = useState(false)

  const [uploadTag, setUploadTag] = useState<string | null>(null)
  const [deleteCopyTag, setDeleteCopyTag] = useState<string | null>(null)
  const catalogInputRef = useRef<HTMLInputElement | null>(null)

  const handleSavePolicy = async () => {
    if (!data) return
    if (offered.length === 0) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'At least one locale must remain enabled', 'يجب إبقاء لغة واحدة مفعلة على الأقل'),
      })
      return
    }
    setSavingPolicy(true)
    try {
      await apiPut<LanguagesResponse>('/api/server/panel/languages', {
        offered,
        defaultLocale,
        expectedRevision: policyForm.values.revision,
      })
      policyForm.markSaved()
      await loadLanguages()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Language policy saved', 'تم حفظ سياسة اللغات'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save language policy', 'تعذر حفظ سياسة اللغات'),
        description: parsed.message,
      })
    } finally {
      setSavingPolicy(false)
    }
  }

  const handleUploadCatalog = async (tag: string, file: File | null) => {
    if (!file || !data) return
    try {
      const text = await file.text()
      await apiPut<LanguagesResponse>(
        `/api/server/panel/languages/${encodeURIComponent(tag)}/catalog?expectedRevision=${encodeURIComponent(data.revision)}`,
        text,
        { headers: { 'Content-Type': 'text/x-gettext-translation' } },
      )
      await loadLanguages()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Locale catalog validated & saved', 'تم التحقق من ملف الترجمة وحفظه'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Catalog upload failed', 'فشل رفع ملف الترجمة'),
        description: parsed.message,
      })
    } finally {
      setUploadTag(null)
    }
  }

  const handleClearOverride = async (tag: string) => {
    if (!data) return
    try {
      await apiDelete<LanguagesResponse>(
        `/api/server/panel/languages/${encodeURIComponent(tag)}/catalog`,
        { expectedRevision: data.revision },
      )
      await loadLanguages()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Locale catalog override removed', 'تمت إزالة تخصيص ملف الترجمة'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to remove override', 'تعذرت إزالة التخصيص'),
        description: parsed.message,
      })
    }
  }

  const handleCreateCopy = async () => {
    if (!data || !newCopyTag.trim()) return
    setCreatingCopy(true)
    try {
      await apiPost<LanguagesResponse>('/api/server/panel/languages/copies', {
        tag: newCopyTag.trim(),
        source: copySourceTag,
        expectedRevision: data.revision,
      })
      await loadLanguages()
      setCopyDrawerOpen(false)
      setNewCopyTag('')
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Custom locale copy created', 'تم إنشاء نسخة لغة مخصصة'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to create locale copy', 'تعذر إنشاء نسخة اللغة'),
        description: parsed.message,
      })
    } finally {
      setCreatingCopy(false)
    }
  }

  const handleDeleteCopy = async () => {
    if (!data || !deleteCopyTag) return
    await apiDelete<LanguagesResponse>(
      `/api/server/panel/languages/copies/${encodeURIComponent(deleteCopyTag)}`,
      { expectedRevision: data.revision },
    )
    await loadLanguages()
    pushToast({
      tone: 'ok',
      title: bi(locale, 'Custom locale copy deleted', 'تم حذف نسخة اللغة المخصصة'),
    })
  }

  const columns = useMemo<DataTableColumn<LocaleRow>[]>(
    () => [
      {
        id: 'locale',
        header: bi(locale, 'Locale', 'اللغة'),
        mobileRole: 'primary',
        sortValue: (row) => row.tag,
        cell: (row) => (
          <div>
            <div className="font-medium text-text-1">
              {row.nativeName} <span className="font-mono text-[12px] text-text-2">(<Bdi>{row.tag}</Bdi>)</span>
            </div>
            <div className="text-[12px] text-text-2">{row.name} · {row.dir.toUpperCase()}</div>
          </div>
        ),
      },
      {
        id: 'messages',
        header: bi(locale, 'Messages', 'الرسائل'),
        mobileRole: 'metric',
        numeric: true,
        align: 'end',
        sortValue: (row) => row.messages,
        cell: (row) => <Bdi>{formatCount(row.messages, locale)}</Bdi>,
      },
      {
        id: 'status',
        header: bi(locale, 'State', 'الحالة'),
        mobileRole: 'secondary',
        cell: (row) => (
          <div className="flex flex-wrap items-center gap-1.5">
            {defaultLocale === row.tag ? (
              <StatusBadge tone="info" label={bi(locale, 'Default', 'افتراضية')} />
            ) : null}
            {row.override ? (
              <StatusBadge tone="warn" label={bi(locale, 'Custom catalog', 'ملف مخصص')} />
            ) : (
              <StatusBadge tone="neutral" label={row.source === 'copy' ? bi(locale, 'Copy', 'نسخة') : bi(locale, 'Built-in', 'مدمجة')} />
            )}
          </div>
        ),
      },
      {
        id: 'offered',
        header: bi(locale, 'Offered', 'مفعلة'),
        cell: (row) => (
          <Switch
            checked={offered.includes(row.tag)}
            onCheckedChange={(checked) => {
              setOffered((prev) => (checked ? [...new Set([...prev, row.tag])] : prev.filter((tItem) => tItem !== row.tag)))
            }}
            label={row.tag}
          />
        ),
      },
      {
        id: 'actions',
        header: t('common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex items-center justify-end gap-1">
            <a
              href={`/api/server/panel/languages/${encodeURIComponent(row.tag)}/catalog`}
              download={`${row.tag}.po`}
              className="ds-btn ds-btn-ghost ds-btn-sm"
              aria-label={bi(locale, 'Download PO catalog', 'تنزيل ملف PO')}
            >
              <Download className="size-4" />
            </a>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                setUploadTag(row.tag)
                catalogInputRef.current?.click()
              }}
            >
              <Upload className="size-4 me-1" />
              {bi(locale, 'Upload .po', 'رفع .po')}
            </Button>
            {row.override ? (
              <Button size="sm" variant="ghost" onClick={() => void handleClearOverride(row.tag)}>
                {bi(locale, 'Revert', 'إلغاء التخصيص')}
              </Button>
            ) : null}
            {row.source === 'copy' ? (
              <Button
                size="sm"
                variant="ghost"
                aria-label={t('common.delete')}
                onClick={() => setDeleteCopyTag(row.tag)}
              >
                <Trash2 className="size-4" />
              </Button>
            ) : null}
          </div>
        ),
      },
    ],
    [defaultLocale, locale, offered, t],
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Save language policy', 'حفظ سياسة اللغات'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSavePolicy(),
          disabled: loading || savingPolicy || !data,
        }}
        secondaryActions={[
          {
            id: 'add-copy',
            label: bi(locale, 'Create locale copy', 'إنشاء نسخة لغة'),
            icon: <Plus className="size-4" />,
            onSelect: () => setCopyDrawerOpen(true),
            disabled: loading || !data,
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadLanguages(),
          },
        ]}
      />

      <input
        ref={catalogInputRef}
        type="file"
        accept=".po,.pot,text/plain"
        className="hidden"
        onChange={(e) => {
          const f = e.target.files?.[0] ?? null
          e.target.value = ''
          if (uploadTag) {
            void handleUploadCatalog(uploadTag, f)
          }
        }}
      />

      {loading ? (
        <Skeleton heightClass="h-60" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadLanguages()}
        />
      ) : (
        <div className="space-y-6">
          <DataTable
            rows={[...(data?.locales ?? [])]}
            columns={columns}
            getRowId={(r) => r.tag}
            getRowLabel={(r) => `${r.nativeName} (${r.tag})`}
            searchable
            emptyTitle={bi(locale, 'No locales loaded', 'لم يتم تحميل لغات')}
            emptyDescription={bi(locale, 'Locale catalogs will appear here.', 'ستظهر قواميس اللغات هنا.')}
          />

          <Card>
            <CardHeader
              title={bi(locale, 'Default panel locale', 'اللغة الافتراضية للوحة')}
              actions={<Globe className="size-4 text-text-2" />}
            />
            <CardBody className="ds-form">
              <LiveFormNotice form={policyForm} />
              <Field label={bi(locale, 'Default language for new sessions', 'اللغة الافتراضية للجلسات الجديدة')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={defaultLocale}
                    onValueChange={setDefaultLocale}
                    options={(data?.locales ?? [])
                      .filter((l) => offered.includes(l.tag))
                      .map((l) => ({ value: l.tag, label: `${l.nativeName} (${l.tag})` }))}
                  />
                )}
              </Field>
            </CardBody>
            <CardFooter>
              <Button
                variant="primary"
                leadingIcon={<Save className="size-4" />}
                loading={savingPolicy}
                onClick={() => void handleSavePolicy()}
              >
                {bi(locale, 'Save language policy', 'حفظ سياسة اللغات')}
              </Button>
            </CardFooter>
          </Card>
        </div>
      )}

      <Drawer
        open={copyDrawerOpen}
        onOpenChange={setCopyDrawerOpen}
        title={bi(locale, 'Create custom locale copy', 'إنشاء نسخة لغة مخصصة')}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setCopyDrawerOpen(false)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={creatingCopy} onClick={() => void handleCreateCopy()}>
              {bi(locale, 'Create locale copy', 'إنشاء النسخة')}
            </Button>
          </div>
        }
      >
        <div className="ds-form">
          <Field
            label={bi(locale, 'New BCP-47 locale tag', 'وسم اللغة الجديد')}
            required
            hint={bi(locale, 'Example: en-GB or ar-SA', 'مثال: en-GB أو ar-SA')}
          >
            {({ id }) => (
              <Input
                id={id}
                technicalLtr
                value={newCopyTag}
                onChange={(e) => setNewCopyTag(e.target.value)}
                placeholder="en-GB"
              />
            )}
          </Field>
          <Field label={bi(locale, 'Base catalog source', 'القاموس الأساسي المصدر')}>
            {({ id }) => (
              <Select
                id={id}
                value={copySourceTag}
                onValueChange={setCopySourceTag}
                options={(data?.locales ?? []).map((l) => ({ value: l.tag, label: `${l.nativeName} (${l.tag})` }))}
              />
            )}
          </Field>
        </div>
      </Drawer>

      <ConfirmDialog
        open={deleteCopyTag !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteCopyTag(null)
        }}
        title={bi(locale, 'Delete locale copy', 'حذف نسخة اللغة')}
        description={bi(
          locale,
          'This language and all its translations are deleted. This cannot be undone.',
          'تُحذف هذه اللغة وجميع ترجماتها، ولا يمكن التراجع.',
        )}
        targetLabel={deleteCopyTag ?? undefined}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleDeleteCopy}
      />
    </div>
  )
}
