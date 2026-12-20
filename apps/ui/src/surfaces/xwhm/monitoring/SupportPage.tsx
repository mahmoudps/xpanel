import { Download, Mail, RefreshCw, ShieldCheck } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDateTime, formatDuration, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { pick } from './i18n.ts'
import type { SupportSummaryPayload, WorkspacePageProps } from './types.ts'

// The bundle manifest names its parts by id; the server's English text is the fallback.
const MANIFEST_TEXT: Record<string, readonly [string, string]> = {
  release: ['Installed panel release, operating system and uptime', 'إصدار اللوحة المثبّت ونظام التشغيل ومدة التشغيل'],
  services: ['System services and their state', 'خدمات النظام وحالة كل منها'],
  resources: ['Load, memory and disk use', 'الحِمل واستخدام الذاكرة والقرص'],
  generation: ['Active configuration generation', 'نسخة الإعدادات النشطة'],
  drift: ['Number of managed files that differ from it, by reason', 'عدد الملفات المُدارة المختلفة عنها حسب السبب'],
  failedJobs: ['Last failed jobs with their redacted error', 'آخر المهام الفاشلة مع نص الخطأ بعد التنقيح'],
  secrets: ['Tokens, private keys, password hashes', 'الرموز والمفاتيح الخاصة وبصمات كلمات المرور'],
  accounts: ['Account, domain, mailbox and database records', 'سجلات الحسابات والنطاقات وصناديق البريد وقواعد البيانات'],
  configuration: ['Configuration files and their paths', 'ملفات الإعدادات ومساراتها'],
}

function manifestText(locale: LocaleCode, id: string, fallback: string): string {
  const pair = MANIFEST_TEXT[id]
  return pair ? pick(locale, pair[0], pair[1]) : fallback
}

export default function SupportPage(props: WorkspacePageProps) {
  const { title, breadcrumbs, capabilityState } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()
  const isRoot = principal?.kind === 'root'

  const [downloading, setDownloading] = useState(false)

  const supportResource = useLiveResource<SupportSummaryPayload | null>(
    async (signal) => {
      if (!isRoot) return null
      return apiGet<SupportSummaryPayload>('/api/server/support', { signal })
    },
    { deps: [isRoot], topics: ['state', 'job'] },
  )

  const data = supportResource.data

  const handleDownloadBundle = useCallback(async () => {
    if (!data?.manifest?.id || downloading) return
    setDownloading(true)
    try {
      const response = await fetch(`/api/server/support/bundle?manifest=${encodeURIComponent(data.manifest.id)}`, {
        method: 'GET',
        credentials: 'same-origin',
        cache: 'no-store',
      })
      if (!response.ok) {
        const errPayload = (await response.json().catch(() => null)) as { message?: string } | null
        throw new Error(errPayload?.message || `HTTP ${response.status}`)
      }
      const blob = await response.blob()
      const disposition = response.headers.get('content-disposition') ?? ''
      const filenameMatch = /filename="([^"]+)"/.exec(disposition)
      const filename = filenameMatch?.[1] ?? 'xpanel-support-bundle.json'
      const url = URL.createObjectURL(blob)
      const anchor = document.createElement('a')
      anchor.href = url
      anchor.download = filename
      document.body.appendChild(anchor)
      anchor.click()
      anchor.remove()
      URL.revokeObjectURL(url)
      pushToast({
        title: pick(locale, 'Diagnostics bundle downloaded', 'تم تنزيل حزمة التشخيص'),
        description: filename,
        tone: 'ok',
      })
    } catch (err) {
      pushToast({
        title: pick(locale, 'Bundle download failed', 'تعذّر تنزيل الحزمة'),
        description: err instanceof Error ? err.message : t('states.errorDefaultBody'),
        tone: 'bad',
      })
    } finally {
      setDownloading(false)
    }
  }, [data?.manifest?.id, downloading, locale, pushToast, t])

  const summary = data?.summary ?? null

  const stats = useMemo<StatItem[]>(() => {
    const installed = (summary?.services.items ?? []).filter((service) => service.unit !== null)
    const stopped = installed.filter((service) => service.state !== 'active')
    const generation = summary?.generation
    const drift = summary?.drift
    const failed = summary?.failedJobs
    return [
      {
        id: 'release',
        label: pick(locale, 'Panel release', 'إصدار اللوحة'),
        value: summary?.release ? <Bdi>{summary.release}</Bdi> : '—',
        helper: generation?.id !== undefined
          ? pick(locale, 'Generation #{id}', 'الجيل #{id}').replace('{id}', formatNumber(generation.id, locale))
          : undefined,
      },
      {
        id: 'os',
        label: pick(locale, 'Operating system', 'نظام التشغيل'),
        value: summary ? <Bdi>{`${summary.os.id} ${summary.os.versionId}`}</Bdi> : '—',
        helper: summary?.os.prettyName ? <Bdi>{summary.os.prettyName}</Bdi> : undefined,
      },
      {
        id: 'uptime',
        label: pick(locale, 'Host uptime', 'مدة تشغيل الخادم'),
        value: summary && summary.uptimeSeconds !== null ? formatDuration(summary.uptimeSeconds, locale) : '—',
      },
      {
        id: 'services',
        label: pick(locale, 'Services running', 'الخدمات العاملة'),
        value: summary?.services.state === 'read'
          ? <Bdi>{`${formatNumber(installed.length - stopped.length, locale)} / ${formatNumber(installed.length, locale)}`}</Bdi>
          : '—',
        helper: stopped.length > 0
          ? <>{pick(locale, 'Stopped:', 'المتوقفة:')} <Bdi>{stopped.map((service) => service.label).join(', ')}</Bdi></>
          : undefined,
        badge: stopped.length > 0 ? { tone: 'warn', label: pick(locale, 'Attention', 'تنبيه') } : undefined,
      },
      {
        id: 'failed-jobs',
        label: pick(locale, 'Recent failed jobs', 'المهام الفاشلة الأخيرة'),
        value: failed?.state === 'read' ? formatNumber(failed.items.length, locale) : '—',
        helper: drift?.count !== undefined
          ? pick(locale, '{count} drifted files', '{count} ملفات منحرفة').replace('{count}', formatNumber(drift.count, locale))
          : undefined,
        badge: failed?.state === 'read'
          ? failed.items.length > 0
            ? { tone: 'warn', label: pick(locale, 'Attention', 'تنبيه') }
            : { tone: 'ok', label: pick(locale, 'Clear', 'سليم') }
          : undefined,
      },
    ]
  }, [locale, summary])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={
          isRoot
            ? {
                label: downloading
                  ? pick(locale, 'Preparing bundle...', 'جارٍ تجهيز الحزمة...')
                  : pick(locale, 'Download bundle', 'تنزيل حزمة التشخيص'),
                icon: <Download className="size-4" />,
                disabled: downloading || !summary,
                onClick: () => {
                  void handleDownloadBundle()
                },
              }
            : undefined
        }
        secondaryActions={
          isRoot
            ? [
                {
                  id: 'refresh',
                  label: t('common.refresh'),
                  icon: <RefreshCw className="size-4" />,
                  onSelect: supportResource.reload,
                },
              ]
            : []
        }
      />

      {!isRoot ? (
        <Card>
          <EmptyState
            title={pick(locale, 'Root administrator scope required', 'يتطلب صلاحية مدير النظام الجذر')}
            description={pick(locale, 'Host diagnostics bundles are generated only by root administrators. Contact your server administrator for support escalation.', 'يتم إنشاء حزم تشخيص الخادم بواسطة مديري النظام الجذر فقط.')}
          />
        </Card>
      ) : (
        <>
          {supportResource.error && (
            <ErrorState
              message={supportResource.error.message}
              unknownOutcome={supportResource.error instanceof ApiError ? supportResource.error.unknownOutcome : false}
              onRetry={supportResource.reload}
            />
          )}

          {supportResource.loading && !data ? (
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4" aria-busy="true">
              <Skeleton heightClass="h-28" />
              <Skeleton heightClass="h-28" />
              <Skeleton heightClass="h-28" />
              <Skeleton heightClass="h-28" />
            </div>
          ) : (
            <>
              <StatStrip items={stats} />

              <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                <Card>
                  <CardHeader
                    title={pick(locale, 'Support contact', 'بيانات التواصل للدعم')}
                    subtitle={pick(locale, 'Configured in Branding & themes.', 'يتم ضبطها في الهوية والمظاهر.')}
                  />
                  <CardBody>
                    {data?.contact.state === 'configured' ? (
                      <div className="space-y-3 text-[14px] leading-[22px]">
                        {data.contact.email && (
                          <div className="flex items-center gap-2">
                            <Mail className="size-4 text-muted shrink-0" aria-hidden="true" />
                            <a href={`mailto:${data.contact.email}`} className="text-accent hover:underline">
                              <Bdi>{data.contact.email}</Bdi>
                            </a>
                          </div>
                        )}
                        {data.contact.url && (
                          <div>
                            <a href={data.contact.url} target="_blank" rel="noreferrer noopener" className="text-accent hover:underline">
                              <Bdi>{data.contact.url}</Bdi>
                            </a>
                          </div>
                        )}
                      </div>
                    ) : (
                      <EmptyState
                        title={pick(locale, 'No support contact configured', 'لم يتم إعداد جهة اتصال للدعم')}
                        description={pick(locale, 'Add a support email or portal URL in Branding & themes.', 'أضف بريد الدعم أو رابط البوابة من إعدادات الهوية والمظاهر.')}
                      />
                    )}
                  </CardBody>
                </Card>

                <Card>
                  <CardHeader
                    title={pick(locale, 'Redacted bundle manifest', 'بيان الحزمة المنقّحة')}
                    subtitle={data?.manifest.id ? (
                      <span className="font-mono">
                        <Bdi>{data.manifest.id}</Bdi>
                      </span>
                    ) : undefined}
                    actions={<StatusBadge tone="ok" icon={<ShieldCheck className="size-3.5 shrink-0" />} label={pick(locale, 'Secrets excluded', 'الأسرار مستبعدة')} />}
                  />
                  <CardBody className="space-y-4">
                    <div>
                      <h3 className="mb-2 text-[13px] leading-[20px] font-semibold text-text">
                        {pick(locale, 'Included sections', 'الأقسام المضمّنة')}
                      </h3>
                      <ul className="ps-4 space-y-1 text-[13px] leading-[20px] text-text-2">
                        {(data?.manifest.sections ?? []).map((sec) => (
                          <li key={sec.id}>
                            {manifestText(locale, sec.id, sec.text)}
                          </li>
                        ))}
                      </ul>
                    </div>

                    <div>
                      <h3 className="mb-2 text-[13px] leading-[20px] font-semibold text-text">
                        {pick(locale, 'Excluded from export', 'مستبعد من التصدير')}
                      </h3>
                      <ul className="ps-4 space-y-1 text-[13px] leading-[20px] text-muted">
                        {(data?.manifest.excluded ?? []).map((ex) => (
                          <li key={ex.id}>
                            {manifestText(locale, ex.id, ex.text)}
                          </li>
                        ))}
                      </ul>
                    </div>
                  </CardBody>
                </Card>
              </div>

              {summary && summary.failedJobs.items.length > 0 && (
                <Card>
                  <CardHeader
                    title={pick(locale, 'Failed host jobs included in summary', 'المهام الفاشلة المضمّنة في الملخص')}
                  />
                  <CardBody className="space-y-2">
                    {summary.failedJobs.items.map((job) => (
                      <div
                        key={job.id}
                        className="rounded-control border border-bad-line bg-bad-soft p-3 flex flex-wrap items-center justify-between gap-3"
                      >
                        <div className="min-w-0">
                          <div className="font-mono text-[13px] leading-[20px] font-semibold text-text">
                            <Bdi>{job.referenceCode ?? job.id}</Bdi> · <Bdi>{job.kind}</Bdi>
                          </div>
                          {job.error && <div className="text-[12px] leading-[18px] text-text-2 wrap-anywhere"><Bdi>{job.error}</Bdi></div>}
                        </div>
                        <span className="text-[12px] leading-[18px] text-muted tabular-nums" data-ds-ts="true">
                          <Bdi>{formatDateTime(job.failedAt, locale)}</Bdi>
                        </span>
                      </div>
                    ))}
                  </CardBody>
                </Card>
              )}
            </>
          )}
        </>
      )}
    </div>
  )
}
