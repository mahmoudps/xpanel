import { Pencil, Plus, RotateCcw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Tabs,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  type WorkspacePageProps,
} from './shared.tsx'

interface AccountTemplateRecord {
  readonly id: string
  readonly name: string
  readonly zone: string
  readonly defaultPage: { readonly title: string; readonly body: string }
  readonly suspendedPage: { readonly title: string; readonly body: string }
  readonly planIds: readonly string[]
  readonly updatedAt: string
  readonly updatedBy: string
}

interface AccountTemplatesView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly templates: readonly AccountTemplateRecord[]
  readonly plans: readonly { readonly id: string; readonly name: string }[]
  readonly placeholders: readonly string[]
}

interface WebTemplateEntry {
  readonly state: 'custom' | 'shipped'
  readonly html: string
  readonly updatedAt: string | null
  readonly shipped: string
}

interface WebTemplatesView {
  readonly scope: string
  readonly revision: string
  readonly variables: readonly string[]
  readonly pages: {
    readonly default: WebTemplateEntry
    readonly suspended: WebTemplateEntry
  }
}

interface SkeletonFileEntry {
  readonly path: string
  readonly bytes: number
}

interface SkeletonView {
  readonly scope: string
  readonly revision: string
  readonly files: readonly SkeletonFileEntry[]
}

export default function TemplatesPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const isRoot = principal?.kind === 'root'

  const [activeTab, setActiveTab] = useState<string>(isRoot ? 'account-templates' : 'web-templates')
  const { data, loading, error: loadError, reload: load } = useLiveResource(
    async (signal) => {
      const [acctRes, webRes, skelRes] = await Promise.all([
        isRoot ? apiGet<AccountTemplatesView>('/api/server/account-templates', { signal }) : Promise.resolve(null),
        apiGet<WebTemplatesView>('/api/accounts/web-templates', { signal }),
        apiGet<SkeletonView>('/api/accounts/skeleton', { signal }),
      ])
      return { acctTemplates: acctRes, webTemplates: webRes, skeleton: skelRes }
    },
    { deps: [isRoot] },
  )
  const acctTemplates = data?.acctTemplates ?? null
  const webTemplates = data?.webTemplates ?? null
  const skeleton = data?.skeleton ?? null
  const error = useMemo(() => (loadError ? extractErrorMessage(loadError, locale) : null), [loadError, locale])

  const [tplDialogOpen, setTplDialogOpen] = useState(false)
  const [editingTplId, setEditingTplId] = useState<string | null>(null)
  // The revision the open template dialog's values were based on, so a concurrent change is refused, not overwritten.
  const [tplRevision, setTplRevision] = useState('')
  const [tplName, setTplName] = useState('')
  const [tplZone, setTplZone] = useState('')
  const [tplDefaultTitle, setTplDefaultTitle] = useState('')
  const [tplDefaultBody, setTplDefaultBody] = useState('')
  const [tplSuspendedTitle, setTplSuspendedTitle] = useState('')
  const [tplSuspendedBody, setTplSuspendedBody] = useState('')
  const [tplPlanIds, setTplPlanIds] = useState<readonly string[]>([])
  const [savingTpl, setSavingTpl] = useState(false)
  const [deleteTplTarget, setDeleteTplTarget] = useState<AccountTemplateRecord | null>(null)

  const savedWeb = useMemo(
    () =>
      webTemplates
        ? {
            defaultHtml: webTemplates.pages.default.html,
            suspendedHtml: webTemplates.pages.suspended.html,
            revision: webTemplates.revision,
          }
        : null,
    [webTemplates],
  )
  const webForm = useLiveForm(savedWeb, { defaultHtml: '', suspendedHtml: '', revision: '' })
  const { defaultHtml, suspendedHtml } = webForm.values
  const setDefaultHtml = (value: string) => webForm.set('defaultHtml', value)
  const setSuspendedHtml = (value: string) => webForm.set('suspendedHtml', value)
  const [savingWeb, setSavingWeb] = useState<'default' | 'suspended' | null>(null)

  const [skelPath, setSkelPath] = useState('public_html/index.html')
  const [skelContent, setSkelContent] = useState('')
  const [savingSkel, setSavingSkel] = useState(false)
  const [deleteSkelTarget, setDeleteSkelTarget] = useState<SkeletonFileEntry | null>(null)

  const openCreateTemplate = () => {
    setEditingTplId(null)
    setTplRevision(acctTemplates?.revision ?? '')
    setTplName('')
    setTplZone('www 3600 A %ipv4%\n@ 3600 TXT "v=spf1 a mx ~all"')
    setTplDefaultTitle('Site ready')
    setTplDefaultBody('This domain is hosted on xPanel.')
    setTplSuspendedTitle('Account suspended')
    setTplSuspendedBody('Please contact support.')
    setTplPlanIds([])
    setTplDialogOpen(true)
  }

  const openEditTemplate = useCallback((tpl: AccountTemplateRecord) => {
    setEditingTplId(tpl.id)
    setTplRevision(acctTemplates?.revision ?? '')
    setTplName(tpl.name)
    setTplZone(tpl.zone)
    setTplDefaultTitle(tpl.defaultPage.title)
    setTplDefaultBody(tpl.defaultPage.body)
    setTplSuspendedTitle(tpl.suspendedPage.title)
    setTplSuspendedBody(tpl.suspendedPage.body)
    setTplPlanIds(tpl.planIds)
    setTplDialogOpen(true)
  }, [acctTemplates])

  const handleSaveTemplate = async () => {
    if (!acctTemplates || savingTpl) return
    setSavingTpl(true)
    try {
      const payload = {
        name: tplName.trim(),
        zone: tplZone,
        defaultPage: { title: tplDefaultTitle.trim(), body: tplDefaultBody.trim() },
        suspendedPage: { title: tplSuspendedTitle.trim(), body: tplSuspendedBody.trim() },
        planIds: tplPlanIds,
        expectedRevision: tplRevision,
      }
      if (editingTplId) await apiPut<AccountTemplatesView>(`/api/server/account-templates/${editingTplId}`, payload)
      else await apiPost<AccountTemplatesView>('/api/server/account-templates', payload)
      setTplDialogOpen(false)
      await load()
      pushToast({
        title: bi(locale, 'Account template saved', 'تم حفظ قالب الحساب'),
        description: tplName.trim(),
        tone: 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Save failed', 'تعذر الحفظ'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSavingTpl(false)
    }
  }

  const handleSaveWebPage = async (kind: 'default' | 'suspended') => {
    if (!webTemplates || savingWeb) return
    setSavingWeb(kind)
    try {
      const html = kind === 'default' ? defaultHtml : suspendedHtml
      await apiPut<WebTemplatesView>(`/api/accounts/web-templates/${kind}`, {
        html,
        expectedRevision: webForm.values.revision,
      })
      webForm.markSaved()
      await load()
      pushToast({
        title: bi(locale, 'Web template published', 'تم نشر قالب الويب'),
        tone: 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Save failed', 'تعذر الحفظ'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSavingWeb(null)
    }
  }

  const handleRevertWebPage = async (kind: 'default' | 'suspended') => {
    if (!webTemplates || savingWeb) return
    setSavingWeb(kind)
    try {
      await apiDelete<WebTemplatesView>(`/api/accounts/web-templates/${kind}`, {
        expectedRevision: webTemplates.revision,
      })
      // The restored page replaces the shown values, as before.
      webForm.markSaved()
      await load()
      pushToast({
        title: bi(locale, 'Restored shipped page', 'تمت استعادة الصفحة الافتراضية'),
        tone: 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Restore failed', 'تعذرت الاستعادة'),
        description: info.message,
        tone: 'bad',
      })
    } finally {
      setSavingWeb(null)
    }
  }

  const handleSaveSkeleton = async () => {
    if (!skeleton || savingSkel) return
    setSavingSkel(true)
    try {
      const bytes = new TextEncoder().encode(skelContent)
      let bin = ''
      for (const b of bytes) bin += String.fromCharCode(b)
      const contentBase64 = btoa(bin)
      await apiPut<SkeletonView>('/api/accounts/skeleton/file', {
        path: skelPath.trim(),
        contentBase64,
        expectedRevision: skeleton.revision,
      })
      await load()
      setSkelContent('')
      pushToast({
        title: bi(locale, 'Skeleton file saved', 'تم حفظ ملف القالب الأولي'),
        description: skelPath.trim(),
        tone: 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Save failed', 'تعذر الحفظ'),
        description: info.message,
        tone: 'bad',
      })
    } finally {
      setSavingSkel(false)
    }
  }

  const templateColumns = useMemo<DataTableColumn<AccountTemplateRecord>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Template', 'القالب'),
      sortValue: r => r.name,
      mobileRole: 'primary',
      cell: r => <span className="font-semibold text-text">{r.name}</span>,
    },
    {
      id: 'plans',
      header: bi(locale, 'Assigned plans', 'الخطط المرتبطة'),
      mobileRole: 'secondary',
      cell: r => {
        const names = r.planIds
          .map(pid => acctTemplates?.plans.find(p => p.id === pid)?.name)
          .filter(Boolean)
        return names.length > 0 ? names.join(', ') : t('common.none')
      },
    },
    {
      id: 'updated',
      header: bi(locale, 'Updated', 'آخر تحديث'),
      sortValue: r => r.updatedAt,
      mobileRole: 'metric',
      cell: r => (
        <span className="text-[12px] leading-[18px] text-muted" data-ds-ts="true">
          <Bdi>{formatDateTime(r.updatedAt, locale)}</Bdi>
        </span>
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="flex items-center justify-end gap-2">
          <Button variant="secondary" size="sm" leadingIcon={<Pencil className="size-3.5" />} onClick={() => openEditTemplate(r)}>
            {t('common.edit')}
          </Button>
          <Button variant="ghost" size="sm" leadingIcon={<Trash2 className="size-3.5 text-bad" />} onClick={() => setDeleteTplTarget(r)}>
            {t('common.delete')}
          </Button>
        </div>
      ),
    },
  ], [locale, t, acctTemplates, openEditTemplate])

  const skeletonColumns = useMemo<DataTableColumn<SkeletonFileEntry>[]>(() => [
    {
      id: 'path',
      header: bi(locale, 'File path', 'مسار الملف'),
      sortValue: r => r.path,
      mobileRole: 'primary',
      cell: r => <span className="font-mono text-[13px]"><Bdi>{r.path}</Bdi></span>,
    },
    {
      id: 'bytes',
      header: bi(locale, 'Size', 'الحجم'),
      sortValue: r => r.bytes,
      numeric: true,
      mobileRole: 'metric',
      cell: r => <span className="tabular-nums"><Bdi>{formatBytes(r.bytes, locale)}</Bdi></span>,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Button variant="ghost" size="sm" leadingIcon={<Trash2 className="size-3.5 text-bad" />} onClick={() => setDeleteSkelTarget(r)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ], [locale, t])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={acctTemplates?.state === 'invalid' ? 'host-gated' : (page.disposition ?? 'verified')} />}
        primaryAction={
          activeTab === 'account-templates' && isRoot
            ? {
                label: bi(locale, 'Create template', 'إنشاء قالب'),
                icon: <Plus className="size-4" />,
                onClick: openCreateTemplate,
              }
            : activeTab === 'web-templates'
              ? {
                  label: bi(locale, 'Save template', 'حفظ القالب'),
                  onClick: () => { void handleSaveWebPage('default') },
                }
              : {
                  label: bi(locale, 'Save file', 'حفظ الملف'),
                  onClick: () => { void handleSaveSkeleton() },
                }
        }
      />

      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void load()} />}

      {activeTab === 'web-templates' && <LiveFormNotice form={webForm} />}

      {loading ? (
        <TableSkeleton rows={5} columns={4} />
      ) : (
        <Tabs
          value={activeTab}
          onValueChange={setActiveTab}
          items={[
            ...(isRoot
              ? [{
                  value: 'account-templates',
                  label: bi(locale, 'Account provisioning templates', 'قوالب إنشاء الحسابات'),
                  content: (
                    <DataTable
                      rows={acctTemplates?.templates ?? []}
                      columns={templateColumns}
                      getRowId={r => r.id}
                      getRowLabel={r => r.name}
                      searchable
                      emptyTitle={bi(locale, 'No account templates yet', 'لا توجد قوالب حسابات بعد')}
                      emptyDescription={bi(locale, 'Define DNS zone records and default pages applied to new accounts by plan.', 'حدّد سجلات DNS والصفحات الافتراضية المطبقة على الحسابات الجديدة حسب الخطة.')}
                      emptyAction={
                        <Button variant="primary" size="sm" onClick={openCreateTemplate}>
                          {bi(locale, 'Create template', 'إنشاء قالب')}
                        </Button>
                      }
                    />
                  ),
                }]
              : []),
            {
              value: 'web-templates',
              label: bi(locale, 'Web page templates', 'قوالب صفحات الويب'),
              content: (
                <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                  {(['default', 'suspended'] as const).map((kind) => {
                    const entry = webTemplates?.pages[kind]
                    const htmlVal = kind === 'default' ? defaultHtml : suspendedHtml
                    const setHtmlVal = kind === 'default' ? setDefaultHtml : setSuspendedHtml
                    return (
                      <Card key={kind}>
                        <CardHeader
                          title={kind === 'default' ? bi(locale, 'Default website page', 'صفحة الموقع الافتراضية') : bi(locale, 'Suspended account page', 'صفحة الحساب المعلّق')}
                          subtitle={entry?.state === 'custom' ? bi(locale, 'Custom page active', 'الصفحة المخصصة مفعّلة') : bi(locale, 'Shipped default active', 'الصفحة الافتراضية الافتراضية مفعّلة')}
                        />
                        <CardBody className="space-y-4">
                          <Field
                            label={bi(locale, 'HTML source', 'كود HTML')}
                            hint={bi(locale, 'Placeholder supported: %contact%', 'المتغير المدعوم: ‎%contact%')}
                          >
                            {({ id, describedBy }) => (
                              <textarea
                                id={id}
                                aria-describedby={describedBy}
                                dir="ltr"
                                rows={10}
                                spellCheck={false}
                                value={htmlVal}
                                onChange={e => setHtmlVal(e.target.value)}
                                className="ds-input font-mono text-[13px]"
                              />
                            )}
                          </Field>
                          <div className="flex flex-wrap items-center justify-end gap-2">
                            <Button
                              variant="secondary"
                              size="sm"
                              leadingIcon={<RotateCcw className="size-3.5" />}
                              disabled={savingWeb !== null || entry?.state !== 'custom'}
                              onClick={() => void handleRevertWebPage(kind)}
                            >
                              {bi(locale, 'Restore shipped', 'استعادة الافتراضي')}
                            </Button>
                            <Button
                              variant="primary"
                              size="sm"
                              loading={savingWeb === kind}
                              onClick={() => void handleSaveWebPage(kind)}
                            >
                              {t('common.save')}
                            </Button>
                          </div>
                        </CardBody>
                      </Card>
                    )
                  })}
                </div>
              ),
            },
            {
              value: 'skeleton',
              label: bi(locale, 'Skeleton directory', 'مجلد القالب الأولي (Skeleton)'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <CardHeader
                      title={bi(locale, 'Add or update skeleton file', 'إضافة أو تحديث ملف القالب الأولي')}
                      subtitle={bi(locale, 'Copied into public_html or public_ftp when a new account is created.', 'يُنسخ إلى ‎public_html أو ‎public_ftp عند إنشاء حساب جديد.')}
                    />
                    <CardBody className="ds-form">
                      <Field label={bi(locale, 'Relative path', 'المسار النسبي')} required>
                        {({ id }) => (
                          <Input
                            id={id}
                            technicalLtr
                            value={skelPath}
                            onChange={e => setSkelPath(e.target.value)}
                            placeholder="public_html/index.html"
                          />
                        )}
                      </Field>
                      <Field label={bi(locale, 'File content', 'محتوى الملف')} required>
                        {({ id }) => (
                          <textarea
                            id={id}
                            dir="ltr"
                            rows={5}
                            spellCheck={false}
                            value={skelContent}
                            onChange={e => setSkelContent(e.target.value)}
                            className="ds-input font-mono text-[13px]"
                          />
                        )}
                      </Field>
                      <div className="flex justify-end">
                        <Button variant="primary" size="sm" loading={savingSkel} onClick={() => void handleSaveSkeleton()}>
                          {bi(locale, 'Save file', 'حفظ الملف')}
                        </Button>
                      </div>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={skeleton?.files ?? []}
                    columns={skeletonColumns}
                    getRowId={r => r.path}
                    getRowLabel={r => r.path}
                    searchable={false}
                    emptyTitle={bi(locale, 'No skeleton files yet', 'لا توجد ملفات في القالب الأولي بعد')}
                    emptyDescription={bi(locale, 'Files added above will be copied into newly provisioned accounts.', 'ستُنسخ الملفات المضافة أعلاه إلى الحسابات الجديدة.')}
                  />
                </div>
              ),
            },
          ]}
        />
      )}

      <Dialog
        open={tplDialogOpen}
        onOpenChange={(open) => { if (!open && !savingTpl) setTplDialogOpen(false) }}
        title={editingTplId ? bi(locale, 'Edit account template', 'تعديل قالب الحساب') : bi(locale, 'Create account template', 'إنشاء قالب حساب')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setTplDialogOpen(false)} disabled={savingTpl}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={savingTpl} onClick={() => void handleSaveTemplate()}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Template name', 'اسم القالب')} required>
            {({ id }) => <Input id={id} value={tplName} onChange={e => setTplName(e.target.value)} maxLength={64} />}
          </Field>
          <Field
            label={bi(locale, 'DNS zone records', 'سجلات منطقة DNS')}
            hint={bi(locale, 'Placeholders: %domain%, %ipv4%, %ipv6%, %mailhost%', 'المتغيرات: ‎%domain%, %ipv4%, %ipv6%, %mailhost%')}
          >
            {({ id, describedBy }) => (
              <textarea
                id={id}
                aria-describedby={describedBy}
                dir="ltr"
                rows={4}
                spellCheck={false}
                value={tplZone}
                onChange={e => setTplZone(e.target.value)}
                className="ds-input font-mono text-[13px]"
              />
            )}
          </Field>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={bi(locale, 'Default page title', 'عنوان الصفحة الافتراضية')} required>
              {({ id }) => <Input id={id} value={tplDefaultTitle} onChange={e => setTplDefaultTitle(e.target.value)} />}
            </Field>
            <Field label={bi(locale, 'Suspended page title', 'عنوان صفحة التعليق')} required>
              {({ id }) => <Input id={id} value={tplSuspendedTitle} onChange={e => setTplSuspendedTitle(e.target.value)} />}
            </Field>
          </div>
          <Field label={bi(locale, 'Default page text', 'نص الصفحة الافتراضية')} required>
            {({ id }) => <textarea id={id} rows={2} value={tplDefaultBody} onChange={e => setTplDefaultBody(e.target.value)} className="ds-input" />}
          </Field>
          <Field label={bi(locale, 'Suspended page text', 'نص صفحة التعليق')} required>
            {({ id }) => <textarea id={id} rows={2} value={tplSuspendedBody} onChange={e => setTplSuspendedBody(e.target.value)} className="ds-input" />}
          </Field>
          {(acctTemplates?.plans.length ?? 0) > 0 && (
            <fieldset className="border border-line rounded-control p-3 space-y-2">
              <legend className="px-1 text-[13px] font-semibold text-text">
                {bi(locale, 'Assigned plans', 'الخطط المرتبطة')} ({formatNumber(tplPlanIds.length, locale)})
              </legend>
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                {acctTemplates?.plans.map((p) => {
                  const checked = tplPlanIds.includes(p.id)
                  return (
                    <label key={p.id} className="inline-flex items-center gap-2 min-h-[44px] sm:min-h-[32px] cursor-pointer text-[14px]">
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={(e) => {
                          setTplPlanIds(prev => e.target.checked ? [...prev, p.id] : prev.filter(id => id !== p.id))
                        }}
                        className="size-4 accent-accent cursor-pointer"
                      />
                      <span>{p.name}</span>
                    </label>
                  )
                })}
              </div>
            </fieldset>
          )}
        </div>
      </Dialog>

      <ConfirmDialog
        open={deleteTplTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTplTarget(null) }}
        title={bi(locale, 'Delete template', 'حذف القالب')}
        description={bi(locale, 'The template is deleted and this cannot be undone. Existing accounts keep their DNS records.', 'يُحذف القالب ولا يمكن التراجع. تحتفظ الحسابات الحالية بسجلات DNS الخاصة بها.')}
        targetLabel={deleteTplTarget?.name}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTplTarget || !acctTemplates) return
          await apiDelete<AccountTemplatesView>(`/api/server/account-templates/${deleteTplTarget.id}`, {
            expectedRevision: acctTemplates.revision,
          })
          await load()
          pushToast({ title: bi(locale, 'Template deleted', 'تم حذف القالب'), tone: 'ok' })
        }}
      />

      <ConfirmDialog
        open={deleteSkelTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteSkelTarget(null) }}
        title={bi(locale, 'Remove skeleton file', 'إزالة ملف القالب الأولي')}
        description={bi(locale, 'New accounts no longer get this file. Existing accounts keep their copy. This cannot be undone.', 'لن تحصل الحسابات الجديدة على هذا الملف، وتحتفظ الحسابات الحالية بنسختها. لا يمكن التراجع.')}
        targetLabel={deleteSkelTarget?.path}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteSkelTarget || !skeleton) return
          await apiDelete<SkeletonView>('/api/accounts/skeleton/file', {
            path: deleteSkelTarget.path,
            expectedRevision: skeleton.revision,
          })
          await load()
          pushToast({ title: bi(locale, 'File removed', 'تمت إزالة الملف'), tone: 'ok' })
        }}
      />
    </div>
  )
}
