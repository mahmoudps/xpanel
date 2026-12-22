import { Download, Play, RefreshCw, Terminal } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  CodeBlock,
  ErrorState,
  Field,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Tabs,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { RegisteredAppsSection } from './RegisteredAppsSection.tsx'
import {
  bi,
  extractErrorInfo,
  usePageIdentity,
  type ParsedErrorInfo,
  type WorkspacePageProps,
} from './shared.tsx'
import { LifecycleHooks } from './LifecycleHooks.tsx'

interface ApiShellFunction {
  readonly module: string
  readonly fn: string
  readonly method: string
  readonly path: string
  readonly params?: readonly string[]
}

interface DeveloperOverviewResponse {
  readonly surface: string
  readonly available: boolean
  readonly operations?: readonly { readonly id: string; readonly label?: string }[]
  readonly writes?: boolean
  readonly rawResponses?: boolean
}

interface DeveloperFunctionsResponse {
  readonly surface: string
  readonly command: string
  readonly available: boolean
  readonly functions: readonly ApiShellFunction[]
}

export default function DeveloperToolsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [ovRes, fnRes] = await Promise.allSettled([
      apiGet<DeveloperOverviewResponse>('/api/server/panel/developer', { signal }),
      apiGet<DeveloperFunctionsResponse>('/api/server/panel/developer/functions', { signal }),
    ])
    if (ovRes.status === 'rejected') throw ovRes.reason
    return {
      overview: ovRes.value,
      functionsData: fnRes.status === 'fulfilled' ? fnRes.value : null,
      functionsFailure: fnRes.status === 'rejected' ? (fnRes.reason as unknown) : null,
    }
  })
  const overview = data?.overview ?? null
  const functionsData = data?.functionsData ?? null
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const functionsError = data?.functionsFailure ? extractErrorInfo(data.functionsFailure, locale) : null

  const [selectedChoice, setSelectedKey] = useState('')
  const firstFunction = functionsData?.functions[0]
  const selectedKey = selectedChoice || (firstFunction ? `${firstFunction.module}.${firstFunction.fn}` : '')
  const [paramsJsonText, setParamsJsonText] = useState('{}')
  const [calling, setCalling] = useState(false)
  const [callResult, setCallResult] = useState<string | ParsedErrorInfo | null>(null)
  const [diagResult, setDiagResult] = useState<string | ParsedErrorInfo | null>(null)
  const [runningDiag, setRunningDiag] = useState<string | null>(null)

  const selectedFunction = useMemo(
    () => functionsData?.functions.find((f) => `${f.module}.${f.fn}` === selectedKey) ?? null,
    [functionsData, selectedKey],
  )

  const handleRunCall = async () => {
    if (!selectedFunction) return
    let parsedParams: Record<string, string>
    try {
      const obj = JSON.parse(paramsJsonText || '{}') as unknown
      if (!obj || typeof obj !== 'object' || Array.isArray(obj)) throw new Error('invalid')
      parsedParams = Object.fromEntries(
        Object.entries(obj as Record<string, unknown>).map(([k, v]) => [k, String(v ?? '')]),
      )
    } catch {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Parameters must be a valid JSON object', 'يجب أن تكون المعاملات كائن JSON صالحاً'),
      })
      return
    }

    setCalling(true)
    try {
      const res = await apiPost<Record<string, unknown>>('/api/server/panel/developer/call', {
        module: selectedFunction.module,
        fn: selectedFunction.fn,
        params: parsedParams,
      })
      setCallResult(JSON.stringify(res, null, 2))
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      setCallResult(parsed)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'API shell call failed', 'فشل استدعاء واجهة المطورين'),
        description: parsed.message,
      })
    } finally {
      setCalling(false)
    }
  }

  const handleRunDiagnostic = async (operation: 'identity' | 'preferences' | 'tokens') => {
    setRunningDiag(operation)
    try {
      const res = await apiPost<Record<string, unknown>>('/api/server/panel/developer', { operation })
      setDiagResult(JSON.stringify(res, null, 2))
    } catch (err) {
      setDiagResult(extractErrorInfo(err, locale))
    } finally {
      setRunningDiag(null)
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadAll(),
          },
        ]}
      />

      {loading ? (
        <Skeleton heightClass="h-60" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadAll()}
        />
      ) : (
        <Tabs
          defaultValue="api-shell"
          items={[
            {
              value: 'api-shell',
              label: bi(locale, 'xWHM API Explorer', 'مستكشف xWHM API'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <CardHeader
                      title={bi(locale, 'API shell call', 'استدعاء دالة API')}
                      subtitle={bi(
                        locale,
                        `CLI equivalent: ${functionsData?.command ?? 'xwhmapi'}`,
                        `الأمر المكافئ: ${functionsData?.command ?? 'xwhmapi'}`,
                      )}
                      actions={
                        <StatusBadge
                          tone={functionsData?.available ? 'ok' : 'warn'}
                          label={functionsData?.available ? bi(locale, 'Ready', 'جاهز') : bi(locale, 'Unavailable', 'غير متاح')}
                        />
                      }
                    />
                    <CardBody className="ds-form">
                      {functionsError ? (
                        <ErrorState
                          tone="warn"
                          title={t('states.partialDataTitle')}
                          message={functionsError.message}
                          unknownOutcome={functionsError.unknownOutcome}
                          onRetry={() => void loadAll()}
                        />
                      ) : (
                        <>
                          <Field label={bi(locale, 'Module function', 'دالة الوحدة')}>
                            {({ id }) => (
                              <Select
                                id={id}
                                value={selectedKey}
                                onValueChange={(val) => {
                                  setSelectedKey(val)
                                  const found = functionsData?.functions.find((f) => `${f.module}.${f.fn}` === val)
                                  if (found?.params?.length) {
                                    setParamsJsonText(
                                      JSON.stringify(
                                        Object.fromEntries(found.params.map((p) => [p, ''])),
                                        null,
                                        2,
                                      ),
                                    )
                                  } else {
                                    setParamsJsonText('{}')
                                  }
                                }}
                                options={(functionsData?.functions ?? []).map((f) => ({
                                  value: `${f.module}.${f.fn}`,
                                  label: `${f.module}.${f.fn} (${f.method} ${f.path})`,
                                }))}
                              />
                            )}
                          </Field>

                          {selectedFunction ? (
                            <div className="text-[13px] font-mono text-text-2">
                              <Bdi>{`${selectedFunction.method} ${selectedFunction.path}`}</Bdi>
                            </div>
                          ) : null}

                          <Field label={bi(locale, 'Parameters (JSON object)', 'المعاملات (كائن JSON)')}>
                            {({ id }) => (
                              <textarea
                                id={id}
                                rows={6}
                                dir="ltr"
                                value={paramsJsonText}
                                onChange={(e) => setParamsJsonText(e.target.value)}
                                className="ds-input font-mono text-[12px]"
                              />
                            )}
                          </Field>
                        </>
                      )}
                    </CardBody>
                    <CardFooter className="flex flex-wrap items-center gap-3">
                      <Button
                        variant="primary"
                        leadingIcon={<Play className="size-4" />}
                        loading={calling}
                        disabled={!selectedFunction}
                        onClick={() => void handleRunCall()}
                      >
                        {bi(locale, 'Execute API call', 'تنفيذ الاستدعاء')}
                      </Button>
                      <a
                        href="/api/server/panel/developer/openapi"
                        download="xwhm-openapi.json"
                        className="ds-btn ds-btn-secondary ds-btn-md"
                      >
                        <Download className="size-4 me-1.5" />
                        {bi(locale, 'OpenAPI 3.1 JSON', 'مواصفات OpenAPI')}
                      </a>
                    </CardFooter>
                  </Card>

                  <div className="min-w-0">
                    {typeof callResult === 'string' ? (
                      // The API shell returns raw response bodies, including session-only data.
                      <CodeBlock
                        title={bi(locale, 'Response inspector', 'عارض الاستجابة')}
                        language="JSON"
                        code={callResult}
                        copyable={false}
                      />
                    ) : callResult ? (
                      <ErrorState message={callResult.message} unknownOutcome={callResult.unknownOutcome} />
                    ) : (
                      <Card>
                        <CardHeader title={bi(locale, 'Response inspector', 'عارض الاستجابة')} />
                        <CardBody>
                          <p className="text-[14px] text-text-2">
                            {bi(locale, 'Select a function and run an API call to inspect its response.', 'اختر دالة ونفّذ الاستدعاء لمعاينة الاستجابة.')}
                          </p>
                        </CardBody>
                      </Card>
                    )}
                  </div>
                </div>
              ),
            },
            {
              value: 'diagnostics',
              label: bi(locale, 'Read-only runtime diagnostics', 'تشخيصات التشغيل'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Session & capability probes', 'فحوصات الجلسة والقدرات')}
                    actions={
                      <StatusBadge
                        tone={overview?.available ? 'ok' : 'warn'}
                        label={overview?.available ? bi(locale, 'Developer mode active', 'وضع المطورين مفعل') : bi(locale, 'Read-only disabled', 'معطل')}
                      />
                    }
                  />
                  <CardBody className="space-y-4">
                    <div className="flex flex-wrap gap-2">
                      {(['identity', 'preferences', 'tokens'] as const).map((op) => (
                        <Button
                          key={op}
                          variant="secondary"
                          leadingIcon={<Terminal className="size-4" />}
                          loading={runningDiag === op}
                          onClick={() => void handleRunDiagnostic(op)}
                        >
                          {op}
                        </Button>
                      ))}
                    </div>

                    {typeof diagResult === 'string' ? (
                      <CodeBlock title={bi(locale, 'Diagnostic JSON output', 'مخرجات التشخيص')} language="JSON" code={diagResult} />
                    ) : diagResult ? (
                      <ErrorState message={diagResult.message} unknownOutcome={diagResult.unknownOutcome} />
                    ) : null}
                  </CardBody>
                </Card>
              ),
            },
            { value: 'hooks', label: bi(locale, 'Lifecycle hooks', 'خطافات دورة الحياة'), content: <LifecycleHooks /> },
            {
              value: 'applications',
              label: bi(locale, 'Registered applications', 'التطبيقات المسجلة'),
              content: <RegisteredAppsSection />,
            },
          ]}
        />
      )}
    </div>
  )
}
