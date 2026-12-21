import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Power, RefreshCw, Terminal as TerminalIcon } from 'lucide-react'
import { ApiError, apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import { useToast } from '../../../components/Toast.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import {
  FormattedTime,
  OpsPageShell,
  TechnicalCode,
  formatApiError,
  tr,
  useOpsPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

interface TerminalWorkspaceResponse {
  readonly account: {
    readonly username: string
    readonly uid: number
    readonly home: string
    readonly slice: string
  }
  readonly shell: 'jailed' | 'disabled'
  readonly audit: 'enabled' | string
  readonly execution: {
    readonly state: string
    readonly reason?: string
  }
  readonly session: {
    readonly open: boolean
  }
}

interface TerminalTicketResponse {
  readonly ticket: {
    readonly ticket: string
    readonly expiresAt: string
  }
  readonly execution: {
    readonly state: string
    readonly reason?: string
  }
}

type WsServerFrame =
  | {
      readonly type: 'ready'
      readonly session: {
        readonly id: string
        readonly startedAt: string
        readonly idleTimeoutSeconds: number
        readonly absoluteTimeoutSeconds: number
      }
    }
  | {
      readonly type: 'output'
      readonly data: string
    }
  | {
      readonly type: 'end'
      readonly reason: string
      readonly code?: number | null
    }

type SessionPhase = 'idle' | 'connecting' | 'connected' | 'ended' | 'error'

function clampCols(cols: number | undefined): number {
  if (!cols || !Number.isFinite(cols)) return 80
  return Math.min(500, Math.max(20, Math.floor(cols)))
}

function clampRows(rows: number | undefined): number {
  if (!rows || !Number.isFinite(rows)) return 24
  return Math.min(200, Math.max(5, Math.floor(rows)))
}

function chunkUtf8(value: string, maxBytes = 4096): string[] {
  const encoder = new TextEncoder()
  if (encoder.encode(value).length <= maxBytes) return [value]
  const chunks: string[] = []
  let current = ''
  let currentBytes = 0
  for (const ch of value) {
    const chBytes = encoder.encode(ch).length
    if (current.length > 0 && currentBytes + chBytes > maxBytes) {
      chunks.push(current)
      current = ch
      currentBytes = chBytes
    } else {
      current += ch
      currentBytes += chBytes
    }
  }
  if (current.length > 0) chunks.push(current)
  return chunks
}

function readTerminalColors(host: HTMLElement | null): {
  background?: string
  foreground?: string
} {
  if (!host || typeof window === 'undefined') return {}
  const styles = window.getComputedStyle(host)
  const background =
    styles.backgroundColor && styles.backgroundColor !== 'rgba(0, 0, 0, 0)'
      ? styles.backgroundColor
      : undefined
  const foreground = styles.color || undefined
  return { background, foreground }
}

export function TerminalPage({ surface, section, page }: WorkspacePageProps) {
  const { locale } = useOpsPageMeta(surface, section, page)
  const { pushToast } = useToast()

  const { data: info, loading, error: workspaceError, reload: loadWorkspace } = useLiveResource((signal) =>
    apiGet<TerminalWorkspaceResponse>('/api/account/terminal', { signal }),
  )
  const handedOff = workspaceError instanceof ApiError && workspaceError.reason === 'impersonated_session'
  // A session opened from xWHM is refused by design: that is a policy, not a failed load.
  const loadError = workspaceError && !handedOff
    ? formatApiError(workspaceError, tr(locale, 'Could not load terminal workspace', 'تعذر تحميل مساحة الطرفية'))
    : null

  const [phase, setPhase] = useState<SessionPhase>('idle')
  const [sessionMeta, setSessionMeta] = useState<{
    readonly id: string
    readonly startedAt: string
    readonly idleTimeoutSeconds: number
    readonly absoluteTimeoutSeconds: number
  } | null>(null)
  const [endNote, setEndNote] = useState<string | null>(null)

  const containerRef = useRef<HTMLDivElement | null>(null)
  const wsRef = useRef<WebSocket | null>(null)
  const disposeTermRef = useRef<(() => void) | null>(null)
  const mountedRef = useRef(true)

  const cleanupTransport = useCallback((sendCloseFrame: boolean) => {
    const ws = wsRef.current
    wsRef.current = null
    if (ws) {
      try {
        if (sendCloseFrame && ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: 'close' }))
        }
        if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) {
          ws.close(1000, 'Session closed')
        }
      } catch {
        // ignore close failures
      }
    }
    if (disposeTermRef.current) {
      try {
        disposeTermRef.current()
      } catch {
        // ignore dispose failures
      }
      disposeTermRef.current = null
    }
  }, [])

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
      cleanupTransport(true)
    }
  }, [cleanupTransport])

  const startSession = useCallback(async () => {
    if (phase === 'connecting') return
    cleanupTransport(false)
    setPhase('connecting')
    setEndNote(null)
    setSessionMeta(null)

    try {
      const [ticketRes, xtermMod, fitMod] = await Promise.all([
        apiPost<TerminalTicketResponse>('/api/account/terminal', {}),
        import('@xterm/xterm'),
        import('@xterm/addon-fit'),
        import('@xterm/xterm/css/xterm.css'),
      ])
      if (!mountedRef.current) return

      const host = containerRef.current
      if (!host) {
        setPhase('error')
        setEndNote(tr(locale, 'Terminal container is not ready.', 'حاوية الطرفية غير جاهزة.'))
        return
      }

      host.innerHTML = ''
      const colors = readTerminalColors(host)
      const term = new xtermMod.Terminal({
        cursorBlink: true,
        convertEol: false,
        scrollback: 2000,
        fontFamily: "'IBM Plex Mono', ui-monospace, monospace",
        fontSize: 13,
        lineHeight: 1.4,
        theme: {
          background: colors.background,
          foreground: colors.foreground,
          cursor: colors.foreground,
        },
      })
      const fitAddon = new fitMod.FitAddon()
      term.loadAddon(fitAddon)
      term.open(host)
      fitAddon.fit()

      const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:'
      const wsUrl = `${protocol}//${window.location.host}/api/terminal/ws`
      const ws = new WebSocket(wsUrl)
      wsRef.current = ws

      let connected = false

      const sendResize = () => {
        fitAddon.fit()
        if (!connected || ws.readyState !== WebSocket.OPEN) return
        ws.send(
          JSON.stringify({
            type: 'resize',
            cols: clampCols(term.cols),
            rows: clampRows(term.rows),
          }),
        )
      }

      const resizeObserver =
        typeof ResizeObserver !== 'undefined' ? new ResizeObserver(() => sendResize()) : null
      resizeObserver?.observe(host)
      window.addEventListener('resize', sendResize)

      const dataSub = term.onData(data => {
        if (!connected || ws.readyState !== WebSocket.OPEN || !data) return
        for (const chunk of chunkUtf8(data, 4096)) {
          ws.send(JSON.stringify({ type: 'input', data: chunk }))
        }
      })

      disposeTermRef.current = () => {
        window.removeEventListener('resize', sendResize)
        resizeObserver?.disconnect()
        dataSub.dispose()
        term.dispose()
      }

      ws.addEventListener('open', () => {
        fitAddon.fit()
        ws.send(
          JSON.stringify({
            type: 'open',
            ticket: ticketRes.ticket.ticket,
            cols: clampCols(term.cols),
            rows: clampRows(term.rows),
          }),
        )
      })

      ws.addEventListener('message', ev => {
        if (typeof ev.data !== 'string') return
        let frame: WsServerFrame | null = null
        try {
          frame = JSON.parse(ev.data) as WsServerFrame
        } catch {
          return
        }
        if (!frame || typeof frame !== 'object') return

        if (frame.type === 'ready') {
          connected = true
          if (!mountedRef.current) return
          setPhase('connected')
          setSessionMeta(frame.session)
          fitAddon.fit()
          term.focus()
          return
        }
        if (frame.type === 'output') {
          term.write(frame.data)
          return
        }
        if (frame.type === 'end') {
          connected = false
          if (!mountedRef.current) return
          setPhase('ended')
          const codePart =
            typeof frame.code === 'number'
              ? ` (${tr(locale, 'exit code', 'رمز الخروج')} ${frame.code})`
              : ''
          setEndNote(`${frame.reason}${codePart}`)
          try {
            ws.close(1000, 'Ended')
          } catch {
            // ignore
          }
          void loadWorkspace()
        }
      })

      ws.addEventListener('error', () => {
        connected = false
        if (!mountedRef.current) return
        setPhase('error')
        setEndNote(tr(locale, 'WebSocket connection failed.', 'فشل اتصال WebSocket.'))
      })

      ws.addEventListener('close', () => {
        connected = false
        if (!mountedRef.current) return
        setPhase(prev => (prev === 'connected' || prev === 'connecting' ? 'ended' : prev))
      })
    } catch (err) {
      cleanupTransport(false)
      if (!mountedRef.current) return
      const formatted = formatApiError(err, tr(locale, 'Could not start terminal session', 'تعذر بدء جلسة الطرفية'))
      setPhase('error')
      setEndNote(formatted.message)
      pushToast({
        tone: 'bad',
        title: tr(locale, 'Terminal error', 'خطأ في الطرفية'),
        description: formatted.message,
      })
    }
  }, [phase, cleanupTransport, locale, loadWorkspace, pushToast])

  const stopSession = useCallback(async () => {
    cleanupTransport(true)
    setPhase('ended')
    setEndNote(tr(locale, 'Session closed by operator.', 'تم إغلاق الجلسة بواسطة المشغّل.'))
    try {
      await apiDelete<{ closed: boolean }>('/api/account/terminal')
      await loadWorkspace()
    } catch (err) {
      const formatted = formatApiError(err, tr(locale, 'Failed to close terminal session', 'تعذر إغلاق جلسة الطرفية'))
      pushToast({
        tone: 'warn',
        title: tr(locale, 'Close notice', 'تنبيه الإغلاق'),
        description: formatted.message,
      })
    }
  }, [cleanupTransport, locale, loadWorkspace, pushToast])

  const executionAvailable = info?.execution.state === 'available' && info.shell !== 'disabled'
  const capability = info ? (executionAvailable ? 'verified' : 'host-gated') : undefined

  const phaseBadge = useMemo(() => {
    if (phase === 'connected') return <StatusBadge tone="ok" label={tr(locale, 'Connected', 'متصل')} />
    if (phase === 'connecting') return <StatusBadge tone="info" label={tr(locale, 'Connecting…', 'جارٍ الاتصال…')} />
    if (phase === 'error') return <StatusBadge tone="bad" label={tr(locale, 'Error', 'خطأ')} />
    if (phase === 'ended') return <StatusBadge tone="neutral" label={tr(locale, 'Ended', 'منتهية')} />
    return <StatusBadge tone="neutral" label={tr(locale, 'Idle', 'خاملة')} />
  }, [phase, locale])

  const statItems: readonly StatItem[] = info
    ? [
        {
          id: 'account',
          label: tr(locale, 'Account', 'الحساب'),
          value: <TechnicalCode>{info.account.username}</TechnicalCode>,
          helper: <TechnicalCode>{info.account.home}</TechnicalCode>,
        },
        {
          id: 'shell',
          label: tr(locale, 'Shell mode', 'وضع الصدفة'),
          value:
            info.shell === 'jailed'
              ? tr(locale, 'Jailed', 'معزولة')
              : tr(locale, 'Disabled', 'معطلة'),
          badge: {
            tone: info.shell === 'jailed' ? 'ok' : 'warn',
            label: stateLabel(locale, info.shell),
          },
        },
        {
          id: 'execution',
          label: tr(locale, 'Execution gate', 'حالة التنفيذ'),
          value: stateLabel(locale, info.execution.state),
          badge: {
            tone: executionAvailable ? 'ok' : 'warn',
            label: executionAvailable ? tr(locale, 'Ready', 'جاهز') : tr(locale, 'Gated', 'مقيد'),
          },
          helper: reasonLabel(locale, info.execution.reason),
        },
        {
          id: 'session',
          label: tr(locale, 'Session state', 'حالة الجلسة'),
          value: phaseBadge,
          helper: sessionMeta ? (
            <FormattedTime value={sessionMeta.startedAt} locale={locale} />
          ) : (
            <Bdi>{info.account.slice}</Bdi>
          ),
        },
      ]
    : []

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={capability}
      loading={loading}
      error={loadError}
      onRetry={handedOff ? undefined : loadWorkspace}
      primaryAction={
        phase === 'connected'
          ? {
              label: tr(locale, 'Disconnect', 'قطع الاتصال'),
              icon: <Power className="size-4" />,
              onClick: () => void stopSession(),
            }
          : {
              label:
                phase === 'connecting'
                  ? tr(locale, 'Connecting…', 'جارٍ الاتصال…')
                  : tr(locale, 'Start session', 'بدء الجلسة'),
              icon: <TerminalIcon className="size-4" />,
              onClick: () => void startSession(),
              disabled: handedOff || !executionAvailable || phase === 'connecting',
            }
      }
      secondaryActions={[
        {
          id: 'refresh-terminal',
          label: tr(locale, 'Refresh status', 'تحديث الحالة'),
          icon: <RefreshCw className="size-4" />,
          onSelect: () => void loadWorkspace(),
        },
      ]}
    >
      {handedOff && (
        <Card>
          <CardBody>
            <EmptyState
              icon={<TerminalIcon className="size-6" />}
              title={tr(locale, 'Only the account owner can open the terminal', 'يفتح الطرفية صاحب الحساب فقط')}
              description={tr(
                locale,
                'This session was opened from xWHM. Sign in to xPanel as the account owner to use the terminal.',
                'فُتحت هذه الجلسة من xWHM. سجّل الدخول إلى xPanel باسم صاحب الحساب لاستخدام الطرفية.',
              )}
            />
          </CardBody>
        </Card>
      )}

      {info && (
        <div className="space-y-6">
          <StatStrip items={statItems} />

          <Card>
            <CardHeader
              title={tr(locale, 'Interactive shell', 'الصدفة التفاعلية')}
              subtitle={
                sessionMeta
                  ? tr(
                      locale,
                      `Session ${sessionMeta.id} · Idle timeout ${Math.round(sessionMeta.idleTimeoutSeconds / 60)}m`,
                      `الجلسة ${sessionMeta.id} · مهلة الخمول ${Math.round(sessionMeta.idleTimeoutSeconds / 60)} د`,
                    )
                  : tr(
                      locale,
                      'Single-use ticket WebSocket PTY scoped to your Linux account.',
                      'جلسة طرفية عبر WebSocket بتذكرة أحادية الاستخدام ومحصورة في حساب لينكس الخاص بك.',
                    )
              }
              actions={
                <div className="flex items-center gap-2">
                  {phaseBadge}
                  {phase === 'connected' ? (
                    <Button size="sm" variant="danger" onClick={() => void stopSession()}>
                      {tr(locale, 'Disconnect', 'قطع الاتصال')}
                    </Button>
                  ) : (
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={!executionAvailable || phase === 'connecting'}
                      onClick={() => void startSession()}
                    >
                      {phase === 'idle'
                        ? tr(locale, 'Connect', 'اتصال')
                        : tr(locale, 'Reconnect', 'إعادة الاتصال')}
                    </Button>
                  )}
                </div>
              }
            />
            <CardBody>
              {!executionAvailable && phase === 'idle' ? (
                <EmptyState
                  icon={<TerminalIcon className="size-6" />}
                  title={tr(locale, 'Terminal execution is unavailable', 'تنفيذ الطرفية غير متاح')}
                  description={
                    reasonLabel(locale, info.execution.reason) ??
                    tr(
                      locale,
                      'Interactive shell access is currently disabled or host-gated for this account.',
                      'الوصول التفاعلي للطرفية معطّل حالياً أو مقيد على المضيف لهذا الحساب.',
                    )
                  }
                />
              ) : (
                <div className="space-y-3">
                  <div
                    ref={containerRef}
                    role="region"
                    dir="ltr"
                    aria-label={tr(locale, 'Terminal viewport', 'منفذ الطرفية')}
                    className="min-h-[360px] h-[55vh] w-full rounded-control border border-line bg-code p-3 text-code-text overflow-hidden"
                  />
                  {endNote && (
                    <p className="text-xs text-muted">
                      <Bdi>{endNote}</Bdi>
                    </p>
                  )}
                </div>
              )}
            </CardBody>
          </Card>
        </div>
      )}
    </OpsPageShell>
  )
}

export default TerminalPage
