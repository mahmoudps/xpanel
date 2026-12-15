import { Code2, Download, Play, RefreshCw, Terminal } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Tabs,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import {
  bi,
  extractErrorInfo,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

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

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [overview, setOverview] = useState<DeveloperOverviewResponse | null>(null)
  const [functionsData, setFunctionsData] = useState<DeveloperFunctionsResponse | null>(null)

  const [selectedKey, setSelectedKey] = useState('')
  const [paramsJsonText, setParamsJsonText] = useState('{}')
  const [calling, setCalling] = useState(false)
  const [callResult, setCallResult] = useState<string | null>(null)
  const [diagResult, setDiagResult] = useState<string | null>(null)
  const [runningDiag, setRunningDiag] = useState<string | null>(null)

  const loadAll = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [ovRes, fnRes] = await Promise.all([
        apiGet<DeveloperOverviewResponse>('/api/server/panel/developer'),
        apiGet<DeveloperFunctionsResponse>('/api/server/panel/developer/functions').catch(() => null),
      ])
      setOverview(ovRes)
      setFunctionsData(fnRes)
      const first = fnRes?.functions[0]
      if (first) {
        setSelectedKey(`${first.module}.${first.fn}`)
      }
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadAll()
  }, [loadAll])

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
      setCallResult(parsed.message)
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
      const parsed = extractErrorInfo(err, locale)
      setDiagResult(parsed.message)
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
                <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
                  <Card className="lg:col-span-6">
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

                  <Card className="lg:col-span-6">
                    <CardHeader
                      title={bi(locale, 'Response inspector', 'عارض الاستجابة')}
                      actions={<Code2 className="size-4 text-text-2" />}
                    />
                    <CardBody>
                      <pre dir="ltr" className="ds-code text-[12px] min-h-[260px] max-h-[420px] overflow-auto whitespace-pre-wrap">
                        {callResult ?? bi(locale, 'Select a function and run an API call to inspect its response.', 'اختر دالة ونفّذ الاستدعاء لمعاينة الاستجابة.')}
                      </pre>
                    </CardBody>
                  </Card>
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

                    <Field label={bi(locale, 'Diagnostic JSON output', 'مخرجات التشخيص')}>
                      {({ id }) => (
                        <Input
                          id={id}
                          readOnly
                          value={diagResult ? bi(locale, 'Snapshot captured below', 'تم التقاط المخرجات أدناه') : ''}
                        />
                      )}
                    </Field>

                    {diagResult ? (
                      <pre dir="ltr" className="ds-code text-[12px] max-h-[340px] overflow-auto whitespace-pre-wrap">
                        {diagResult}
                      </pre>
                    ) : null}
                  </CardBody>
                </Card>
              ),
            },
          ]}
        />
      )}
    </div>
  )
}
