import { Eye, RefreshCw, RotateCcw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  ConfirmDialog,
  EmptyState,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Wizard,
  useToast,
} from '../../../components/index.ts'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { TextareaField, parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DomainWorkspaceResponse,
  SitePublisherTemplateId,
  SitePublisherView,
  WorkspacePageProps,
} from './types.ts'
import './messages.ts'

interface PublisherDraft {
  readonly template: SitePublisherTemplateId
  readonly lang: 'en' | 'ar'
  readonly title: string
  readonly message: string
  readonly email: string
  readonly phone: string
  readonly revision: string
}

function selectedDomainName(domains: readonly { readonly id: string; readonly name: string }[] | undefined, id: string): string {
  return domains?.find(d => d.id === id)?.name ?? ''
}

export function SitePublisherPage(props: WorkspacePageProps) {
  const { page } = props
  const { locale, t } = useI18n()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()

  const [pickedDomainId, setSelectedDomainId] = useState('')
  const [actionError, setActionError] = useState<string | null>(null)
  const {
    data: workspace,
    loading,
    error: workspaceError,
    reload: loadDomains,
  } = useLiveResource((signal) => apiGet<DomainWorkspaceResponse>('/api/domains', { signal }))
  const loadError = workspaceError ? parseApiError(workspaceError, t('states.errorDefaultBody')).message : null

  // Preview & submit state
  const [previewHtml, setPreviewHtml] = useState<string | null>(null)
  const [previewing, setPreviewing] = useState(false)
  const [publishing, setPublishing] = useState(false)
  const [rollbackOpen, setRollbackOpen] = useState(false)

  const eligibleDomains = useMemo(
    () =>
      (workspace?.domains ?? []).filter(
        d => !d.suspended && d.kind !== 'alias' && (d.siteType === 'php' || d.siteType === 'static') && !d.redirect && !d.upstream,
      ),
    [workspace?.domains],
  )

  const selectedDomainId = useMemo(() => {
    const all = workspace?.domains
    if (!all) return ''
    if (pickedDomainId && all.some(d => d.id === pickedDomainId)) return pickedDomainId
    return eligibleDomains[0]?.id ?? ''
  }, [workspace?.domains, eligibleDomains, pickedDomainId])

  const {
    data: publisherView,
    loading: viewLoading,
    error: viewLoadError,
    reload: loadPublisherView,
  } = useLiveResource(
    (signal) =>
      selectedDomainId
        ? apiGet<SitePublisherView>(`/api/domains/${selectedDomainId}/site-publisher`, { signal })
        : Promise.resolve(null),
    { deps: [selectedDomainId] },
  )
  // The draft is the edit; it keeps the publisher revision it began from.
  const savedDraft = useMemo<PublisherDraft | null>(
    () =>
      publisherView
        ? { template: 'coming-soon', lang: locale, title: selectedDomainName(workspace?.domains, selectedDomainId), message: '', email: '', phone: '', revision: publisherView.revision }
        : null,
    [publisherView, locale, workspace?.domains, selectedDomainId],
  )
  const draft = useLiveForm<PublisherDraft>(savedDraft, { template: 'coming-soon', lang: locale, title: '', message: '', email: '', phone: '', revision: '' })
  const { template, lang: pageLang, title, message, email, phone } = draft.values
  const setTemplate = (value: SitePublisherTemplateId) => draft.set('template', value)
  const setPageLang = (value: 'en' | 'ar') => draft.set('lang', value)
  const setTitle = (value: string) => draft.set('title', value)
  const setMessage = (value: string) => draft.set('message', value)
  const setEmail = (value: string) => draft.set('email', value)
  const setPhone = (value: string) => draft.set('phone', value)
  // A host-gated read names what is missing beside the status pill; a banner arriving late shifted the wizard.
  const viewHostGated = viewLoadError instanceof ApiError && viewLoadError.hostGated ? viewLoadError.message : null
  const shownError = actionError ?? (viewLoadError && !viewHostGated ? parseApiError(viewLoadError, t('states.errorDefaultBody')).message : null)

  useEffect(() => {
    setPreviewHtml(null)
  }, [selectedDomainId])

  const selectedDomain = useMemo(
    () => eligibleDomains.find(d => d.id === selectedDomainId) ?? null,
    [eligibleDomains, selectedDomainId],
  )

  const draftPayload = useMemo(() => ({
    template,
    lang: pageLang,
    title: title.trim(),
    message: message.trim(),
    email: email.trim(),
    phone: phone.trim(),
  }), [template, pageLang, title, message, email, phone])

  const handleGeneratePreview = useCallback(async () => {
    if (!selectedDomainId) return
    setPreviewing(true)
    setActionError(null)
    try {
      const res = await apiPost<{ html: string; hash: string }>(
        `/api/domains/${selectedDomainId}/site-publisher/preview`,
        draftPayload,
      )
      setPreviewHtml(res.html)
    } catch (err) {
      setActionError(parseApiError(err, t('xpanelDomains.common.saveFailed')).message)
    } finally {
      setPreviewing(false)
    }
  }, [selectedDomainId, draftPayload, t])

  const handlePublish = async () => {
    if (!selectedDomainId || !publisherView) return
    setPublishing(true)
    setActionError(null)
    try {
      await apiPost<SitePublisherView>(
        `/api/domains/${selectedDomainId}/site-publisher/publish`,
        {
          expectedRevision: draft.values.revision,
          draft: draftPayload,
        },
      )
      draft.markSaved()
      await loadPublisherView()
      pushToast({ title: t('xpanelDomains.sitePublisher.publishedToast'), description: selectedDomain?.name, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
      setActionError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setPublishing(false)
    }
  }

  const handleRollback = async () => {
    if (!selectedDomainId || !publisherView) return
    await apiPost<SitePublisherView>(
      `/api/domains/${selectedDomainId}/site-publisher/rollback`,
      { expectedRevision: publisherView.revision },
    )
    await loadPublisherView()
    pushToast({ title: t('xpanelDomains.sitePublisher.rolledBackToast'), description: selectedDomain?.name, tone: 'ok' })
  }

  const recoveryLabel = useCallback((status: SitePublisherView['recovery']['status']): string => {
    switch (status) {
      case 'none':
        return t('xpanelDomains.sitePublisher.recoveryNone')
      case 'prepared':
        return t('xpanelDomains.sitePublisher.recoveryPrepared')
      case 'published':
        return t('xpanelDomains.sitePublisher.recoveryPublished')
      case 'restored':
        return t('xpanelDomains.sitePublisher.recoveryRestored')
    }
  }, [t])

  const templateLabel = useCallback((id: SitePublisherTemplateId): string => {
    switch (id) {
      case 'coming-soon':
        return t('xpanelDomains.sitePublisher.tplComingSoon')
      case 'maintenance':
        return t('xpanelDomains.sitePublisher.tplMaintenance')
      case 'business-card':
        return t('xpanelDomains.sitePublisher.tplBusinessCard')
    }
  }, [t])

  const preflightKey = `${selectedDomainId}|${template}|${pageLang}|${title}|${message}|${email}|${phone}`
  const runPreflight = useCallback(async () => {
    if (!selectedDomainId || !publisherView?.capabilities.canPublish) {
      return { ok: false, message: t('wizard.preflightWarning') }
    }
    if (!title.trim() || !message.trim()) {
      return { ok: false, message: t('wizard.preflightWarning') }
    }
    return { ok: true, message: t('wizard.preflightPassed') }
  }, [selectedDomainId, publisherView?.capabilities.canPublish, title, message, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={viewHostGated ? 'host-gated' : (page.disposition ?? 'verified')} detail={viewHostGated ?? undefined} />}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadDomains()
              void loadPublisherView()
            },
          },
          {
            id: 'rollback',
            label: t('xpanelDomains.sitePublisher.restoreBackup'),
            icon: <RotateCcw className="size-4" />,
            disabled: !publisherView?.capabilities.canRollback,
            onSelect: () => setRollbackOpen(true),
          },
        ]}
      />

      {loadError ? (
        <ErrorState
          message={loadError}
          onRetry={loadDomains}
        />
      ) : (loading && !workspace) || (viewLoading && !publisherView && !viewLoadError) ? (
        // The first publisher read settles the header's status line too, so the wizard waits for it.
        <Skeleton heightClass="h-96" />
      ) : eligibleDomains.length === 0 ? (
        <Card>
          <EmptyState
            title={t('states.emptyDefaultTitle')}
            description={t('xpanelDomains.sitePublisher.noEligibleDomains')}
          />
        </Card>
      ) : (
        <div className="space-y-4">
          {shownError && <ErrorState title={actionError ? undefined : t('states.errorDefaultTitle')} message={shownError} />}
          <LiveFormNotice form={draft} />

          <Wizard
            preflightKey={preflightKey}
            onPreflight={runPreflight}
            submitLabel={t('xpanelDomains.sitePublisher.publishNow')}
            submitting={publishing}
            onSubmit={handlePublish}
            summaryItems={[
              { label: t('xpanelDomains.common.domain'), value: selectedDomain ? <Bdi>{selectedDomain.name}</Bdi> : '—' },
              { label: t('xpanelDomains.sitePublisher.templateLabel'), value: templateLabel(template) },
              { label: t('xpanelDomains.sitePublisher.pageLanguage'), value: pageLang === 'ar' ? t('xpanelDomains.sitePublisher.langAr') : t('xpanelDomains.sitePublisher.langEn') },
              { label: t('xpanelDomains.sitePublisher.recoveryStatus'), value: publisherView ? recoveryLabel(publisherView.recovery.status) : '—' },
            ]}
            dryRunPlan={[
              t('xpanelDomains.sitePublisher.dryRunArchive'),
              t('xpanelDomains.sitePublisher.dryRunWriteIndex'),
            ]}
            steps={[
              {
                id: 'site',
                title: t('xpanelDomains.sitePublisher.stepSite'),
                validate: () => Boolean(selectedDomainId && publisherView),
                content: (
                  <div className="@container space-y-4">
                    <Field label={t('xpanelDomains.common.selectDomain')} required>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={selectedDomainId}
                          onValueChange={setSelectedDomainId}
                          options={eligibleDomains.map(d => ({ value: d.id, label: d.name, technical: true }))}
                        />
                      )}
                    </Field>

                    {viewLoading ? (
                      <Skeleton heightClass="h-32" />
                    ) : publisherView ? (
                      <div className="space-y-4">
                        <div className="grid grid-cols-1 gap-4 rounded-control border border-line bg-subtle p-4 @min-[36rem]:grid-cols-3">
                          <div>
                            <div className="text-[12px] leading-[18px] text-muted">{t('xpanelDomains.sitePublisher.docRootPath')}</div>
                            <div className="mt-1 font-mono text-[13px] text-text wrap-anywhere">
                              <Bdi>{publisherView.context.path}</Bdi>
                            </div>
                          </div>
                          <div>
                            <div className="text-[12px] leading-[18px] text-muted">{t('xpanelDomains.sitePublisher.recoveryStatus')}</div>
                            <div className="mt-1">
                              <StatusBadge
                                tone={publisherView.recovery.status === 'published' ? 'ok' : 'neutral'}
                                label={recoveryLabel(publisherView.recovery.status)}
                              />
                            </div>
                          </div>
                          <div>
                            <div className="text-[12px] leading-[18px] text-muted">{t('xpanelDomains.sitePublisher.backupCreated')}</div>
                            <div className="mt-1 text-[13px] text-text-2" data-ds-ts={publisherView.recovery.createdAt ? 'true' : undefined}>
                              {publisherView.recovery.createdAt ? <Bdi>{formatDateTime(publisherView.recovery.createdAt, locale)}</Bdi> : '—'}
                            </div>
                          </div>
                        </div>

                        <div className="space-y-2">
                          <div className="text-[13px] leading-[20px] font-semibold text-text">
                            {t('xpanelDomains.sitePublisher.indexFilesTitle')}
                          </div>
                          <div className="grid grid-cols-1 gap-3 @min-[36rem]:grid-cols-3">
                            {publisherView.files.map(file => (
                              <div key={file.name} className="rounded-control border border-line bg-surface p-3 space-y-1">
                                <div className="flex flex-wrap items-center justify-between gap-2">
                                  <span className="font-mono text-[13px] font-medium text-text"><Bdi>{file.name}</Bdi></span>
                                  <StatusBadge
                                    tone={file.exists ? 'info' : 'neutral'}
                                    label={file.exists ? t('xpanelDomains.sitePublisher.filePresent') : t('xpanelDomains.sitePublisher.fileMissing')}
                                  />
                                </div>
                                <div className="text-[12px] leading-[18px] text-muted tabular-nums">
                                  {file.exists ? formatBytes(file.sizeBytes, locale) : '—'}
                                </div>
                              </div>
                            ))}
                          </div>
                        </div>

                        {publisherView.capabilities.canRollback && (
                          <div>
                            <Button
                              variant="secondary"
                              size="sm"
                              leadingIcon={<RotateCcw className="size-4" />}
                              onClick={() => setRollbackOpen(true)}
                            >
                              {t('xpanelDomains.sitePublisher.restoreBackup')}
                            </Button>
                          </div>
                        )}
                      </div>
                    ) : null}
                  </div>
                ),
              },
              {
                id: 'template',
                title: t('xpanelDomains.sitePublisher.stepTemplate'),
                validate: () => Boolean(title.trim() && message.trim()),
                content: (
                  <div className="ds-form @container">
                    <div className="grid grid-cols-1 gap-4 @min-[30rem]:grid-cols-2">
                      <Field label={t('xpanelDomains.sitePublisher.templateLabel')} required>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={template}
                            onValueChange={v => setTemplate(v as SitePublisherTemplateId)}
                            options={[
                              { value: 'coming-soon', label: t('xpanelDomains.sitePublisher.tplComingSoon') },
                              { value: 'maintenance', label: t('xpanelDomains.sitePublisher.tplMaintenance') },
                              { value: 'business-card', label: t('xpanelDomains.sitePublisher.tplBusinessCard') },
                            ]}
                          />
                        )}
                      </Field>
                      <Field label={t('xpanelDomains.sitePublisher.pageLanguage')} required>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={pageLang}
                            onValueChange={v => setPageLang(v as 'en' | 'ar')}
                            options={[
                              { value: 'en', label: t('xpanelDomains.sitePublisher.langEn') },
                              { value: 'ar', label: t('xpanelDomains.sitePublisher.langAr') },
                            ]}
                          />
                        )}
                      </Field>
                    </div>

                    <Field label={t('xpanelDomains.sitePublisher.pageTitle')} required>
                      {({ id }) => (
                        <Input
                          id={id}
                          value={title}
                          onChange={e => setTitle(e.target.value)}
                          maxLength={120}
                        />
                      )}
                    </Field>

                    <TextareaField
                      label={t('xpanelDomains.sitePublisher.pageMessage')}
                      required
                      value={message}
                      onChange={setMessage}
                      rows={4}
                      maxLength={2000}
                    />

                    <div className="grid grid-cols-1 gap-4 @min-[30rem]:grid-cols-2">
                      <Field label={t('xpanelDomains.sitePublisher.contactEmail')}>
                        {({ id }) => (
                          <Input
                            id={id}
                            type="email"
                            value={email}
                            onChange={e => setEmail(e.target.value)}
                            maxLength={254}
                            technicalLtr
                          />
                        )}
                      </Field>
                      <Field label={t('xpanelDomains.sitePublisher.contactPhone')}>
                        {({ id }) => (
                          <Input
                            id={id}
                            type="tel"
                            value={phone}
                            onChange={e => setPhone(e.target.value)}
                            maxLength={40}
                            technicalLtr
                          />
                        )}
                      </Field>
                    </div>
                  </div>
                ),
              },
              {
                id: 'preview',
                title: t('xpanelDomains.sitePublisher.stepPreview'),
                content: (
                  <div className="space-y-4">
                    <div className="flex items-center justify-between gap-3">
                      <span className="text-[14px] leading-[22px] text-text-2">
                        {t('xpanelDomains.sitePublisher.previewEmpty')}
                      </span>
                      <Button
                        variant="secondary"
                        size="sm"
                        leadingIcon={<Eye className="size-4" />}
                        loading={previewing}
                        onClick={() => {
                          void handleGeneratePreview()
                        }}
                      >
                        {t('xpanelDomains.sitePublisher.generatePreview')}
                      </Button>
                    </div>

                    {previewHtml && (
                      <iframe
                        title={t('xpanelDomains.sitePublisher.previewTitle')}
                        sandbox=""
                        referrerPolicy="no-referrer"
                        srcDoc={previewHtml}
                        className="w-full min-h-[320px] rounded-control border border-line bg-surface"
                      />
                    )}
                  </div>
                ),
              },
            ]}
          />
        </div>
      )}

      <ConfirmDialog
        reversible
        open={rollbackOpen}
        onOpenChange={setRollbackOpen}
        title={t('xpanelDomains.sitePublisher.restoreTitle')}
        description={t('xpanelDomains.sitePublisher.restoreDesc')}
        targetLabel={selectedDomain?.name ?? ''}
        confirmLabel={t('xpanelDomains.sitePublisher.restoreBackup')}
        onConfirm={handleRollback}
      />
    </div>
  )
}
