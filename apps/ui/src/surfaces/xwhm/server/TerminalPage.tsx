import { KeyRound, Power, RefreshCw, Terminal as TerminalIcon } from 'lucide-react'
import type { Terminal as XtermTerminal } from '@xterm/xterm'
import { useCallback, useEffect, useRef, useState } from 'react'
import {
  Button,
  Card,
  CardBody,
  CardHeader,
  ErrorState,
  Field,
  Form,
  Input,
  LiveReadState,
  PageHeader,
  Skeleton,
  StatStrip,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatDuration } from '../../../lib/formatters.ts'
import { askPasskey, passkeysWork, type RequestOptions } from '../../../lib/passkeys.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { isTextReply } from '../../../lib/terminal-input.ts'
import {
  extractErrorInfo,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { SavedCommandList } from './LinuxTools.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface TerminalStatusResponse {
  readonly capability: {
    readonly reauthentication: 'required'
    readonly secondFactor: 'required' | 'not_enrolled'
    readonly audit: 'enabled'
  }
  readonly execution:
    | {
        readonly state: 'available'
        readonly idleTimeoutSeconds: number
        readonly absoluteTimeoutSeconds: number
        readonly maxInputBytes: number
      }
    | {
        readonly state: 'unavailable'
        readonly reason: string
      }
  readonly session: {
    readonly open: boolean
  }
}

interface TerminalTicketResponse {
  readonly ticket: { readonly ticket: string; readonly expiresAt: string }
  readonly execution: TerminalStatusResponse['execution']
}

type ConnectionPhase = 'idle' | 'authenticating' | 'connecting' | 'connected' | 'closed'

export default function TerminalPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()
  const { context } = useAuth()

  const { data: status, loading, error: loadError, reload: loadStatus } = useLiveResource((signal) =>
    apiGet<TerminalStatusResponse>('/api/server/terminal', { signal }),
  )
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const [password, setPassword] = useState('')
  const [totpCode, setTotpCode] = useState('')
  const [phase, setPhase] = useState<ConnectionPhase>('idle')
  const [closeReason, setCloseReason] = useState<string | null>(null)

  const containerRef = useRef<HTMLDivElement | null>(null)
  const socketRef = useRef<WebSocket | null>(null)
  const disposeTerminalRef = useRef<(() => void) | null>(null)
  const terminalRef = useRef<XtermTerminal | null>(null)

  const cleanupConnection = useCallback(() => {
    if (socketRef.current) {
      try {
        if (socketRef.current.readyState === WebSocket.OPEN) {
          socketRef.current.send(JSON.stringify({ type: 'close' }))
        }
        socketRef.current.close()
      } catch {
        // Ignore close errors.
      }
      socketRef.current = null
    }
    if (disposeTerminalRef.current) {
      disposeTerminalRef.current()
      disposeTerminalRef.current = null
    }
  }, [])

  useEffect(() => cleanupConnection, [cleanupConnection])

  const handleOpenTerminal = async (withPasskey: boolean) => {
    setPhase('authenticating')
    setCloseReason(null)
    try {
      const passkey = withPasskey ? await askPasskey(await apiPost<RequestOptions>('/api/auth/passkeys/confirm', {})) : undefined
      if (passkey === null) return setPhase('idle')
      const issued = await apiPost<TerminalTicketResponse>('/api/server/terminal', passkey ? { passkey } : {
        password,
        ...(totpCode.trim() ? { totpCode: totpCode.trim() } : {}),
      })
      setPassword('')
      setTotpCode('')
      setPhase('connecting')

      const [{ Terminal }, { FitAddon }] = await Promise.all([
        import('@xterm/xterm'),
        import('@xterm/addon-fit'),
        import('@xterm/xterm/css/xterm.css'),
      ])

      const hostEl = containerRef.current
      if (!hostEl) {
        setPhase('closed')
        return
      }
      hostEl.innerHTML = ''

      const rootStyles = getComputedStyle(document.documentElement)
      const bg = rootStyles.getPropertyValue('--code').trim() || undefined
      const fg = rootStyles.getPropertyValue('--code-text').trim() || undefined
      const cursor = rootStyles.getPropertyValue('--accent').trim() || undefined

      const term = new Terminal({
        cursorBlink: true,
        fontFamily: rootStyles.getPropertyValue('--font-mono-stack').trim() || 'monospace',
        fontSize: 13,
        theme: {
          ...(bg ? { background: bg } : {}),
          ...(fg ? { foreground: fg } : {}),
          ...(cursor ? { cursor } : {}),
        },
      })
      const fitAddon = new FitAddon()
      term.loadAddon(fitAddon)
      term.open(hostEl)
      terminalRef.current = term
      fitAddon.fit()

      const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:'
      const ws = new WebSocket(`${protocol}//${window.location.host}/api/terminal/ws`)
      socketRef.current = ws

      const resizeObserver = new ResizeObserver(() => {
        try {
          fitAddon.fit()
          if (ws.readyState === WebSocket.OPEN) {
            ws.send(JSON.stringify({ type: 'resize', cols: term.cols, rows: term.rows }))
          }
        } catch {
          // Ignore fit errors during teardown.
        }
      })
      resizeObserver.observe(hostEl)

      const dataDisposable = term.onData((data) => {
        if (ws.readyState !== WebSocket.OPEN || isTextReply(data)) return
        const encoder = new TextEncoder()
        const encoded = encoder.encode(data)
        if (encoded.byteLength <= 4096) {
          ws.send(JSON.stringify({ type: 'input', data }))
          return
        }
        // Split large pastes within the 4096-byte frame cap.
        for (let i = 0; i < data.length; i += 1024) {
          ws.send(JSON.stringify({ type: 'input', data: data.slice(i, i + 1024) }))
        }
      })

      ws.addEventListener('open', () => {
        ws.send(
          JSON.stringify({
            type: 'open',
            ticket: issued.ticket.ticket,
            cols: Math.max(20, Math.min(500, term.cols)),
            rows: Math.max(5, Math.min(200, term.rows)),
          }),
        )
      })

      ws.addEventListener('message', (event) => {
        if (typeof event.data !== 'string') return
        try {
          const msg = JSON.parse(event.data) as { type?: string; data?: string; reason?: string }
          if (msg.type === 'ready') {
            setPhase('connected')
            term.focus()
          } else if (msg.type === 'output' && typeof msg.data === 'string') {
            term.write(msg.data)
          } else if (msg.type === 'end') {
            setPhase('closed')
            setCloseReason(msg.reason ?? 'closed')
          }
        } catch {
          // Ignore malformed server frame.
        }
      })

      ws.addEventListener('close', () => {
        setPhase(prev => (prev === 'connected' || prev === 'connecting' ? 'closed' : prev))
        void loadStatus()
      })

      disposeTerminalRef.current = () => {
        resizeObserver.disconnect()
        dataDisposable.dispose()
        term.dispose()
      }
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      setPhase('idle')
      pushToast({ title: translate(locale, 'xwhmServer.terminal.terminalAuthenticationFailed'), description: info.message, tone: 'bad' })
    }
  }

  const handleCloseRemoteSession = async () => {
    cleanupConnection()
    try {
      await apiDelete('/api/server/terminal')
      setPhase('closed')
      pushToast({ title: translate(locale, 'xwhmServer.terminal.terminalSessionClosed'), tone: 'ok' })
      await loadStatus()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.terminal.closeActiveSession') }), description: info.message, tone: 'bad' })
    }
  }

  const execution = status?.execution

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={execution?.state === 'available' ? capabilityState : 'host-gated'} />}
        secondaryActions={[
          ...(phase === 'connected' || status?.session.open
            ? [
                {
                  id: 'close-session',
                  label: translate(locale, 'xwhmServer.terminal.closeActiveSession'),
                  icon: <Power className="size-4" />,
                  destructive: true,
                  onSelect: () => {
                    void handleCloseRemoteSession()
                  },
                },
              ]
            : []),
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadStatus()
            },
          },
        ]}
      />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadStatus()} />
      ) : loading ? (
        <Skeleton heightClass="h-64" />
      ) : (
        <div data-ds-dashboard="true" className="space-y-6">
          <StatStrip
            items={[
              {
                id: 'execution',
                label: translate(locale, 'xwhmServer.terminal.ptyHostRuntime'),
                value: execution?.state === 'available' ? t('states.verified') : t('states.unavailable'),
                badge: {
                  tone: execution?.state === 'available' ? 'ok' : 'warn',
                  label: execution?.state === 'available' ? 'PTY' : stateLabel(locale, execution?.reason ?? 'unavailable'),
                },
              },
              {
                id: 'session',
                label: translate(locale, 'xwhmServer.terminal.sessionState'),
                value: phase === 'connected' ? translate(locale, 'xwhmServer.terminal.connected') : status?.session.open ? translate(locale, 'xwhmServer.terminal.openElsewhere') : translate(locale, 'xwhmServer.terminal.idle'),
                badge: {
                  tone: phase === 'connected' ? 'ok' : status?.session.open ? 'warn' : 'neutral',
                  label: stateLabel(locale, closeReason ?? phase),
                },
              },
              {
                id: 'idle-timeout',
                label: translate(locale, 'xwhmServer.terminal.idleTimeout'),
                value: execution?.state === 'available' ? formatDuration(execution.idleTimeoutSeconds, locale) : '—',
              },
              {
                id: 'max-duration',
                label: translate(locale, 'xwhmServer.terminal.maximumSession'),
                value: execution?.state === 'available' ? formatDuration(execution.absoluteTimeoutSeconds, locale) : '—',
              },
            ]}
          />

          {phase !== 'connected' && phase !== 'connecting' && (
            <Card>
              <CardHeader
                title={translate(locale, 'xwhmServer.terminal.reauthenticateOpenRootTerminal')}
                subtitle={translate(locale, 'xwhmServer.terminal.rootShellSessionsRequireCurrent')}
              />
              <CardBody>
                <Form
                  className="flex flex-wrap items-end gap-4"
                  onSubmit={(e) => {
                    e.preventDefault()
                    if (password) void handleOpenTerminal(false)
                  }}
                >
                  <Field className="max-w-md grow basis-64" label={t('auth.passwordLabel')} required>
                    {({ id }) => (
                      <Input
                        id={id}
                        type="password"
                        allowPasswordToggle
                        value={password}
                        onChange={(e) => setPassword(e.target.value)}
                        autoComplete="current-password"
                      />
                    )}
                  </Field>

                  {status?.capability.secondFactor === 'required' && (
                    <Field className="max-w-md grow basis-64" label={t('auth.totpLabel')} required>
                      {({ id }) => (
                        <Input
                          id={id}
                          technicalLtr
                          value={totpCode}
                          onChange={(e) => setTotpCode(e.target.value)}
                          placeholder="000000"
                          maxLength={6}
                        />
                      )}
                    </Field>
                  )}

                  <div className="flex flex-wrap items-center gap-3">
                    <Button
                      type="submit"
                      variant="primary"
                      leadingIcon={<TerminalIcon className="size-4" />}
                      loading={phase === 'authenticating'}
                      disabled={!password || execution?.state !== 'available' || status?.session.open}
                    >
                      {translate(locale, 'xwhmServer.terminal.openRootShell')}
                    </Button>
                    {passkeysWork(context) && (
                      <Button variant="secondary" leadingIcon={<KeyRound className="size-4" aria-hidden="true" />}
                        disabled={phase === 'authenticating' || execution?.state !== 'available' || status?.session.open}
                        onClick={() => void handleOpenTerminal(true)}>
                        {translate(locale, 'xwhmServer.terminal.confirmWithPasskey')}
                      </Button>
                    )}
                    {status?.session.open && (
                      <Button variant="danger" onClick={() => void handleCloseRemoteSession()}>
                        {translate(locale, 'xwhmServer.terminal.closeExistingSession')}
                      </Button>
                    )}
                  </div>
                </Form>
              </CardBody>
            </Card>
          )}

          <Card flush>
            <CardHeader
              className="px-6 pt-5 pb-4"
              title={translate(locale, 'xwhmServer.terminal.interactiveConsole')}
              actions={
                <div className="flex items-center gap-2">
                  <StatusBadge
                    tone={phase === 'connected' ? 'ok' : phase === 'connecting' ? 'info' : 'neutral'}
                    label={stateLabel(locale, phase)}
                  />
                  {(phase === 'connected' || phase === 'connecting') && (
                    <Button variant="danger" size="sm" onClick={() => void handleCloseRemoteSession()}>
                      {translate(locale, 'xwhmServer.terminal.disconnect')}
                    </Button>
                  )}
                </div>
              }
            />
            <div className="bg-code text-code-text p-3">
              <div
                ref={containerRef}
                role="region"
                dir="ltr"
                // xterm measures its letters far to the left of its box: right to left, that would widen the page.
                className="w-full min-h-[356px] overflow-hidden"
                aria-label={translate(locale, 'xwhmServer.terminal.rootTerminalViewport')}
              />
            </div>
            {closeReason && (
              <div className="px-6 py-3 border-t border-line text-[13px] text-muted">
                {translate(locale, 'xwhmServer.terminal.sessionEnded')} {stateLabel(locale, closeReason)}
              </div>
            )}
          </Card>

          <SavedCommandList
            onInsert={phase === 'connected'
              ? (command) => {
                  // bash and zsh hold a paste at the prompt until Enter.
                  terminalRef.current?.paste(command)
                  terminalRef.current?.focus()
                }
              : undefined}
          />
        </div>
      )}
    </div>
  )
}
