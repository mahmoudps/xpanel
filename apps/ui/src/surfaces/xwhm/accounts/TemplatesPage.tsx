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
  FormScope,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Tabs,
  TableSkeleton,
  useForm,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

const WEB_PAGES = ['default', 'suspended'] as const
type WebPageKind = (typeof WEB_PAGES)[number]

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
  const { data, loading, error: loadError, reload: load, apply } = useLiveResource(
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
  const tplForm = useForm()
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
  const [savingWeb, setSavingWeb] = useState<WebPageKind | null>(null)
  const changedWebPages = WEB_PAGES.filter(kind => webTemplates && webForm.values[`${kind}Html`] !== webTemplates.pages[kind].html)
  const webPageTitle = (kind: WebPageKind) =>
    translate(locale, kind === 'default' ? 'xwhmAccounts.templates.defaultWebsitePage' : 'xwhmAccounts.templates.suspendedAccountPage')

  const [skelPath, setSkelPath] = useState('public_html/index.html')
  const [skelContent, setSkelContent] = useState('')
  const [savingSkel, setSavingSkel] = useState(false)
  const skeletonForm = useForm()
  const [deleteSkelTarget, setDeleteSkelTarget] = useState<SkeletonFileEntry | null>(null)

  const plainText = (value: string) => (/[<>]/.test(value) ? t('forms.plainText') : null)

  const openCreateTemplate = () => {
    setEditingTplId(null)
    setTplRevision(acctTemplates?.revision ?? '')
    setTplName('')
    setTplZone('')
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
      const next = editingTplId
        ? await apiPut<AccountTemplatesView>(`/api/server/account-templates/${editingTplId}`, payload)
        : await apiPost<AccountTemplatesView>('/api/server/account-templates', payload)
      apply(current => ({ ...current, acctTemplates: next }))
      setTplDialogOpen(false)
      pushToast({
        title: translate(locale, 'xwhmAccounts.templates.accountTemplateSaved'),
        description: tplName.trim(),
        tone: 'ok',
      })
    } catch (err) {
      if (tplForm.refuse(err)) return
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.common.saveFailed'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSavingTpl(false)
    }
  }

  /** Takes over one page as the server answered it; an unsaved edit of the other page stays. */
  const showSavedWebPage = (kind: WebPageKind, next: WebTemplatesView) => {
    webForm.markSaved({ [`${kind}Html`]: next.pages[kind].html, revision: next.revision })
    apply(current => ({ ...current, webTemplates: next }))
  }

  const handleSaveWebPages = async (kinds: readonly WebPageKind[]) => {
    if (!webTemplates || savingWeb) return
    let expectedRevision = webForm.values.revision
    const saved: WebPageKind[] = []
    for (const kind of kinds) {
      setSavingWeb(kind)
      try {
        const next = await apiPut<WebTemplatesView>(`/api/accounts/web-templates/${kind}`, {
          html: webForm.values[`${kind}Html`],
          expectedRevision,
        })
        expectedRevision = next.revision
        showSavedWebPage(kind, next)
        saved.push(kind)
      } catch (err) {
        const info = extractErrorMessage(err, locale)
        pushToast({
          title: translate(locale, 'xwhmAccounts.common.saveFailed'),
          description: `${webPageTitle(kind)}: ${info.message}`,
          tone: info.unknownOutcome ? 'warn' : 'bad',
        })
        break
      }
    }
    setSavingWeb(null)
    if (saved.length > 0) {
      pushToast({
        title: translate(locale, 'xwhmAccounts.templates.webTemplatePublished'),
        description: saved.map(webPageTitle).join(t('common.listSeparator')),
        tone: 'ok',
      })
    }
  }

  const handleRevertWebPage = async (kind: WebPageKind) => {
    if (!webTemplates || savingWeb) return
    setSavingWeb(kind)
    try {
      showSavedWebPage(kind, await apiDelete<WebTemplatesView>(`/api/accounts/web-templates/${kind}`, {
        expectedRevision: webTemplates.revision,
      }))
      pushToast({
        title: translate(locale, 'xwhmAccounts.templates.restoredShippedPage'),
        tone: 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.templates.restoreFailed'),
        description: info.message,
        tone: 'bad',
      })
    } finally {
      setSavingWeb(null)
    }
  }

  const handleSaveSkeleton = async () => {
    if (!skeleton || savingSkel || !skeletonForm.check()) return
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
        title: translate(locale, 'xwhmAccounts.templates.skeletonFileSaved'),
        description: skelPath.trim(),
        tone: 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.common.saveFailed'),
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
      header: translate(locale, 'xwhmAccounts.templates.template'),
      sortValue: r => r.name,
      mobileRole: 'primary',
      cell: r => <span className="font-semibold text-text">{r.name}</span>,
    },
    {
      id: 'plans',
      header: translate(locale, 'xwhmAccounts.templates.assignedPlans'),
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
      header: translate(locale, 'xwhmAccounts.common.updated'),
      sortValue: r => r.updatedAt,
      mobileRole: 'metric',
      cell: r => (
        <span className="text-[12px] leading-[18px] text-muted" data-ds-ts="true">
          <Bdi>{formatDateTime(r.updatedAt, locale)}</Bdi>
        </span>
      ),
    },
  ], [locale, t, acctTemplates])

  const templateActions = useMemo<RowAction<AccountTemplateRecord>[]>(() => [
    {
      id: 'edit',
      action: r => (
        <Button variant="secondary" size="sm" leadingIcon={<Pencil className="size-3.5" />} onClick={() => openEditTemplate(r)}>
          {t('common.edit')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button variant="ghost" size="sm" leadingIcon={<Trash2 className="size-3.5 text-bad" />} onClick={() => setDeleteTplTarget(r)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ], [t, openEditTemplate])

  const skeletonColumns = useMemo<DataTableColumn<SkeletonFileEntry>[]>(() => [
    {
      id: 'path',
      header: translate(locale, 'xwhmAccounts.templates.filePath'),
      sortValue: r => r.path,
      mobileRole: 'primary',
      cell: r => <span className="font-mono text-[13px]"><Bdi>{r.path}</Bdi></span>,
    },
    {
      id: 'bytes',
      header: translate(locale, 'xwhmAccounts.templates.size'),
      sortValue: r => r.bytes,
      numeric: true,
      mobileRole: 'metric',
      cell: r => <span className="tabular-nums"><Bdi>{formatBytes(r.bytes, locale)}</Bdi></span>,
    },
  ], [locale])

  const skeletonActions = useMemo<RowAction<SkeletonFileEntry>[]>(() => [
    {
      id: 'delete',
      action: r => (
        <Button variant="ghost" size="sm" leadingIcon={<Trash2 className="size-3.5 text-bad" />} onClick={() => setDeleteSkelTarget(r)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ], [t])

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
                label: translate(locale, 'xwhmAccounts.templates.createTemplate'),
                icon: <Plus className="size-4" />,
                onClick: openCreateTemplate,
              }
            : activeTab === 'web-templates'
              ? {
                  label: translate(locale, 'xwhmAccounts.templates.saveChangedPages'),
                  disabled: savingWeb !== null || changedWebPages.length === 0,
                  onClick: () => { void handleSaveWebPages(changedWebPages) },
                }
              : {
                  label: translate(locale, 'xwhmAccounts.templates.saveFile'),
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
                  label: translate(locale, 'xwhmAccounts.templates.accountProvisioningTemplates'),
                  content: (
                    <DataTable
                      rows={acctTemplates?.templates ?? []}
                      columns={templateColumns}
                      rowActions={templateActions}
                      getRowId={r => r.id}
                      getRowLabel={r => r.name}
                      searchable
                      emptyTitle={translate(locale, 'xwhmAccounts.templates.noAccountTemplatesYet')}
                      emptyDescription={translate(locale, 'xwhmAccounts.templates.defineDnsZoneRecordsDefault')}
                      emptyAction={
                        <Button variant="primary" size="sm" onClick={openCreateTemplate}>
                          {translate(locale, 'xwhmAccounts.templates.createTemplate')}
                        </Button>
                      }
                    />
                  ),
                }]
              : []),
            {
              value: 'web-templates',
              label: translate(locale, 'xwhmAccounts.templates.webPageTemplates'),
              content: (
                <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                  {WEB_PAGES.map((kind) => {
                    const entry = webTemplates?.pages[kind]
                    const htmlVal = kind === 'default' ? defaultHtml : suspendedHtml
                    const setHtmlVal = kind === 'default' ? setDefaultHtml : setSuspendedHtml
                    return (
                      <Card key={kind}>
                        <CardHeader
                          title={webPageTitle(kind)}
                          subtitle={entry?.state === 'custom' ? translate(locale, 'xwhmAccounts.templates.customPageActive') : translate(locale, 'xwhmAccounts.templates.shippedDefaultActive')}
                        />
                        <CardBody className="space-y-4">
                          <Field
                            label={translate(locale, 'xwhmAccounts.templates.htmlSource')}
                            hint={translate(locale, 'xwhmAccounts.templates.placeholderSupportedContact')}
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
                              {translate(locale, 'xwhmAccounts.templates.restoreShipped')}
                            </Button>
                            <Button
                              variant="primary"
                              size="sm"
                              loading={savingWeb === kind}
                              onClick={() => void handleSaveWebPages([kind])}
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
              label: translate(locale, 'xwhmAccounts.templates.skeletonDirectory'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <CardHeader
                      title={translate(locale, 'xwhmAccounts.templates.addUpdateSkeletonFile')}
                      subtitle={translate(locale, 'xwhmAccounts.templates.copiedPublicHtmlPublicFtp')}
                    />
                    <CardBody className="ds-form">
                      <FormScope form={skeletonForm}>
                        <Field label={translate(locale, 'xwhmAccounts.templates.relativePath')} required>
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
                        <Field label={translate(locale, 'xwhmAccounts.templates.fileContent')}>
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
                      </FormScope>
                      <div className="flex justify-end">
                        <Button variant="primary" size="sm" loading={savingSkel} onClick={() => void handleSaveSkeleton()}>
                          {translate(locale, 'xwhmAccounts.templates.saveFile')}
                        </Button>
                      </div>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={skeleton?.files ?? []}
                    columns={skeletonColumns}
                    rowActions={skeletonActions}
                    getRowId={r => r.path}
                    getRowLabel={r => r.path}
                    searchable={false}
                    emptyTitle={translate(locale, 'xwhmAccounts.templates.noSkeletonFilesYet')}
                    emptyDescription={translate(locale, 'xwhmAccounts.templates.filesAddedAboveCopiedNewly')}
                  />
                </div>
              ),
            },
          ]}
        />
      )}

      <Dialog
        open={tplDialogOpen}
        form={tplForm}
        onOpenChange={(open) => { if (!open && !savingTpl) setTplDialogOpen(false) }}
        title={editingTplId ? translate(locale, 'xwhmAccounts.templates.editAccountTemplate') : translate(locale, 'xwhmAccounts.templates.createAccountTemplate')}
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
          <Field label={translate(locale, 'xwhmAccounts.templates.templateName')} name="name" required problem={plainText(tplName)}>
            {({ id }) => <Input id={id} value={tplName} onChange={e => setTplName(e.target.value)} maxLength={64} />}
          </Field>
          <Field
            label={translate(locale, 'xwhmAccounts.templates.dnsZoneRecords')}
            name="zone"
            hint={translate(locale, 'xwhmAccounts.templates.placeholdersDomainIpv4Ipv6Mailhost')}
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
            <Field label={translate(locale, 'xwhmAccounts.templates.defaultPageTitle')} problem={plainText(tplDefaultTitle)}>
              {({ id }) => <Input id={id} value={tplDefaultTitle} onChange={e => setTplDefaultTitle(e.target.value)} />}
            </Field>
            <Field label={translate(locale, 'xwhmAccounts.templates.suspendedPageTitle')} problem={plainText(tplSuspendedTitle)}>
              {({ id }) => <Input id={id} value={tplSuspendedTitle} onChange={e => setTplSuspendedTitle(e.target.value)} />}
            </Field>
          </div>
          <Field
            label={translate(locale, 'xwhmAccounts.templates.defaultPageText')}
            hint={translate(locale, 'xwhmAccounts.templates.emptyPageUsesServerPage')}
            problem={plainText(tplDefaultBody)}
          >
            {({ id }) => <textarea id={id} rows={2} value={tplDefaultBody} onChange={e => setTplDefaultBody(e.target.value)} className="ds-input" />}
          </Field>
          <Field
            label={translate(locale, 'xwhmAccounts.templates.suspendedPageText')}
            hint={translate(locale, 'xwhmAccounts.templates.emptyPageUsesServerPage')}
            problem={plainText(tplSuspendedBody)}
          >
            {({ id }) => <textarea id={id} rows={2} value={tplSuspendedBody} onChange={e => setTplSuspendedBody(e.target.value)} className="ds-input" />}
          </Field>
          {(acctTemplates?.plans.length ?? 0) > 0 && (
            <fieldset className="border border-line rounded-control p-3 space-y-2">
              <legend className="px-1 text-[13px] font-semibold text-text">
                {translate(locale, 'xwhmAccounts.templates.assignedPlans')} ({formatNumber(tplPlanIds.length, locale)})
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
        reversible={false}
        open={deleteTplTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTplTarget(null) }}
        title={translate(locale, 'xwhmAccounts.templates.deleteTemplate')}
        description={translate(locale, 'xwhmAccounts.templates.templateDeletedCannotUndoneExisting')}
        targetLabel={deleteTplTarget?.name ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTplTarget || !acctTemplates) return
          await apiDelete<AccountTemplatesView>(`/api/server/account-templates/${deleteTplTarget.id}`, {
            expectedRevision: acctTemplates.revision,
          })
          await load()
          pushToast({ title: translate(locale, 'xwhmAccounts.templates.templateDeleted'), tone: 'ok' })
        }}
      />

      <ConfirmDialog
        reversible={false}
        open={deleteSkelTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteSkelTarget(null) }}
        title={translate(locale, 'xwhmAccounts.templates.removeSkeletonFile')}
        description={translate(locale, 'xwhmAccounts.templates.newAccountsNoLongerGet')}
        targetLabel={deleteSkelTarget?.path ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteSkelTarget || !skeleton) return
          await apiDelete<SkeletonView>('/api/accounts/skeleton/file', {
            path: deleteSkelTarget.path,
            expectedRevision: skeleton.revision,
          })
          await load()
          pushToast({ title: translate(locale, 'xwhmAccounts.templates.fileRemoved'), tone: 'ok' })
        }}
      />
    </div>
  )
}
