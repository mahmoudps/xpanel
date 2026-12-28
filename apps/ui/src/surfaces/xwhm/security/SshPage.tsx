import { useMemo, useState } from 'react'
import { KeyRound, LockKeyhole, Plus, Power, RefreshCw, Save, Trash2 } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  CutNotice,
  DataTable,
  LiveFormNotice,
  Drawer,
  Field,
  Input,
  Select,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { AdminGroup } from './AccessPolicies.tsx'
import { describeApiError, useSecurityText } from './i18n.ts'
import { FactGrid, HostNoticeCard, SecurityPageShell } from './shared.tsx'
import { RootPasswordDialog } from './RootPasswordDialog.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

/** What root may sign in with, from every way to none. */
const ROOT_LOGINS = ['yes', 'prohibit-password', 'forced-commands-only', 'no'] as const
type SshRootLogin = (typeof ROOT_LOGINS)[number]

interface SshWorkspaceData {
  readonly settings: {
    readonly port: number
    readonly passwordAuth: boolean
    readonly pubkeyAuth: boolean
    readonly rootLogin: SshRootLogin
    readonly loginAlarm: boolean
    readonly previousPort: number | null
    readonly revision: string
  }
  readonly alarmChannels: readonly string[]
  readonly host: {
    readonly observedAt: string
    readonly service: { readonly active: string | null; readonly substate: string | null; readonly enabled: string | null }
    readonly today: { readonly accepted: number; readonly failed: number; readonly complete: boolean }
    readonly total: { readonly accepted: number; readonly failed: number; readonly complete: boolean }
    readonly openSessions?: { readonly state: 'read' | 'unavailable'; readonly count: number | null }
  } | null
}

interface SshKeyItem {
  readonly fingerprint: string
  readonly keyType: string
  readonly comment: string
  readonly managed: boolean
  readonly protected: boolean
  readonly addedAt: string | null
}

interface FailedLoginItem {
  readonly at: string
  readonly address: string
  readonly username: string
  readonly method: string
}

interface SecuritySshResponse {
  readonly ssh: {
    readonly observedAt: string
    readonly service: { readonly active: string | null }
    readonly keys: {
      readonly state: string
      readonly revision: string | null
      readonly items: readonly SshKeyItem[]
      readonly opaqueEntries: number
    }
    readonly failedLogins: {
      readonly state: string
      readonly items: readonly FailedLoginItem[]
    }
  } | null
  readonly keyActions: {
    readonly add: boolean
    readonly remove: boolean
  }
}

export function SshPage(props: WorkspacePageProps) {
  const { locale, t, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()
  const { me } = useAuth()
  const [rootPasswordOpen, setRootPasswordOpen] = useState(false)

  const [tab, setTab] = useState<'policy' | 'keys' | 'failures' | 'administrators'>('policy')
  const [saving, setSaving] = useState(false)

  const { data, loading, error, reload: loadData } = useLiveResource(
    async () => {
      const [sshRes, secRes] = await Promise.allSettled([
        apiGet<SshWorkspaceData>('/api/server/ssh'),
        apiGet<SecuritySshResponse>('/api/security/ssh?window=24h'),
      ])
      if (sshRes.status === 'rejected') throw sshRes.reason
      return { ssh: sshRes.value, sec: secRes.status === 'fulfilled' ? secRes.value : null }
    },
    { topics: ['state', 'job', 'host:ssh', 'host:services'] },
  )
  const sshData = data?.ssh ?? null
  const secSsh = data?.sec ?? null

  // Policy fields
  const savedPolicy = useMemo(
    () =>
      sshData
        ? {
            port: String(sshData.settings.port),
            passwordAuth: sshData.settings.passwordAuth,
            pubkeyAuth: sshData.settings.pubkeyAuth,
            rootLogin: sshData.settings.rootLogin,
            loginAlarm: sshData.settings.loginAlarm,
            revision: sshData.settings.revision,
          }
        : null,
    [sshData],
  )
  const policyForm = useLiveForm(savedPolicy, {
    port: '22',
    passwordAuth: false,
    pubkeyAuth: true,
    rootLogin: 'prohibit-password' as SshRootLogin,
    loginAlarm: false,
    revision: '',
  })
  const { port, passwordAuth, pubkeyAuth, rootLogin, loginAlarm } = policyForm.values
  const setPort = (value: string) => policyForm.set('port', value)
  const setPasswordAuth = (value: boolean) => policyForm.set('passwordAuth', value)
  const setPubkeyAuth = (value: boolean) => policyForm.set('pubkeyAuth', value)
  const setRootLogin = (value: SshRootLogin) => policyForm.set('rootLogin', value)
  const setLoginAlarm = (value: boolean) => policyForm.set('loginAlarm', value)
  // The ways to sign in that the save asked about closes, one line of sshd's for each.
  const [closedLogins, setClosedLogins] = useState('')

  // Add key drawer
  const [addKeyOpen, setAddKeyOpen] = useState(false)
  const [publicKeyText, setPublicKeyText] = useState('')
  const [removeKeyTarget, setRemoveKeyTarget] = useState<SshKeyItem | null>(null)

  const savePolicy = async () => {
    if (!sshData) return
    const alarmChanged = loginAlarm !== sshData.settings.loginAlarm
    let failed = 'xwhmSecurity.ssh.alarmUpdateFailed'
    setSaving(true)
    try {
      if (alarmChanged) {
        await apiPut('/api/server/ssh/login-alarm', { enabled: loginAlarm })
        policyForm.markSaved({ loginAlarm })
      }
      failed = 'xwhmSecurity.ssh.sshPolicyRefused'
      const res = await apiPut<{ application: { changed: boolean } }>('/api/server/ssh', {
        port: Number(port),
        passwordAuth,
        pubkeyAuth,
        rootLogin,
        expectedRevision: policyForm.values.revision,
      })
      policyForm.markSaved()
      pushToast({
        tone: 'ok',
        title: res.application.changed
          ? t('xwhmSecurity.ssh.sshPolicyVerifiedApplied')
          : alarmChanged
            ? t(loginAlarm ? 'xwhmSecurity.ssh.sshLoginAlarmEnabled' : 'xwhmSecurity.ssh.sshLoginAlarmDisabled')
            : t('xwhmSecurity.ssh.noChangesApply'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t(failed),
        description: describeApiError(err, locale).message,
      })
    } finally {
      await loadData()
      setSaving(false)
    }
  }

  const handleSavePolicy = () => {
    if (!sshData) return
    const { settings } = sshData
    const closed = [
      ROOT_LOGINS.indexOf(rootLogin) > ROOT_LOGINS.indexOf(settings.rootLogin) && `PermitRootLogin ${rootLogin}`,
      settings.pubkeyAuth && !pubkeyAuth && 'PubkeyAuthentication no',
      settings.passwordAuth && !passwordAuth && 'PasswordAuthentication no',
    ].filter(Boolean)
    if (closed.length > 0) setClosedLogins(closed.join('\n'))
    else void savePolicy()
  }

  const handleServiceAction = async (action: 'start' | 'stop') => {
    setSaving(true)
    try {
      const res = await apiPost<{ verified: boolean }>('/api/server/ssh/service', { action })
      pushToast(
        res.verified
          ? {
              tone: 'ok',
              title: action === 'start' ? t('xwhmSecurity.ssh.sshDaemonStarted') : t('xwhmSecurity.ssh.sshDaemonStopped'),
            }
          : {
              tone: 'warn',
              title: t('xwhmSecurity.ssh.sshDaemonStateNotConfirmed'),
              description: t('xwhmSecurity.ssh.commandRanButPortDid'),
            },
      )
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.ssh.serviceActionFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleAddKey = async () => {
    if (!secSsh?.ssh?.keys.revision) return
    setSaving(true)
    try {
      await apiPost('/api/security/ssh/keys', {
        publicKey: publicKeyText.trim(),
        expectedRevision: secSsh.ssh.keys.revision,
      })
      setAddKeyOpen(false)
      setPublicKeyText('')
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.ssh.rootSshKeyAdded'),
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.ssh.addKeyFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleRemoveKey = async () => {
    if (!removeKeyTarget || !secSsh?.ssh?.keys.revision) return
    await apiDelete('/api/security/ssh/keys', {
      fingerprint: removeKeyTarget.fingerprint,
      expectedRevision: secSsh.ssh.keys.revision,
    })
    pushToast({
      tone: 'ok',
      title: t('xwhmSecurity.ssh.rootSshKeyRemoved'),
    })
    await loadData()
  }

  const keyColumns = useMemo<DataTableColumn<SshKeyItem>[]>(
    () => [
      {
        id: 'comment',
        header: t('xwhmSecurity.ssh.keyCommentFingerprint'),
        sortValue: (row) => row.comment || row.fingerprint,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-semibold text-text">{row.comment || t('xwhmSecurity.ssh.unnamedKey')}</span>
            <span className="font-mono text-[12px] text-muted">
              <Bdi>{row.fingerprint}</Bdi>
            </span>
          </div>
        ),
      },
      {
        id: 'type',
        header: t('xwhmSecurity.ssh.algorithm'),
        sortValue: (row) => row.keyType,
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono text-[13px] text-text-2">
            <Bdi>{row.keyType}</Bdi>
          </span>
        ),
      },
      {
        id: 'origin',
        header: t('xwhmSecurity.ssh.management'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.protected ? 'info' : row.managed ? 'ok' : 'neutral'}
            label={
              row.protected
                ? t('xwhmSecurity.common.protected')
                : row.managed
                  ? t('xwhmSecurity.ssh.managed')
                  : t('xwhmSecurity.ssh.unmanaged')
            }
          />
        ),
      },
    ],
    [t],
  )

  const canRemove = (row: SshKeyItem) => Boolean(secSsh?.keyActions.remove) && row.managed && !row.protected
  const keyActions: readonly RowAction<SshKeyItem>[] = [
    {
      id: 'remove',
      action: (row) => (
        <Button
          variant="ghost"
          size="sm"
          disabled={!canRemove(row)}
          aria-label={t('xwhmSecurity.ssh.removeKey')}
          onClick={() => setRemoveKeyTarget(row)}
        >
          <Trash2 className={`size-4 ${canRemove(row) ? 'text-bad' : 'text-muted'}`} aria-hidden="true" />
        </Button>
      ),
    },
  ]

  const failureColumns = useMemo<DataTableColumn<FailedLoginItem>[]>(
    () => [
      {
        id: 'at',
        header: t('xwhmSecurity.ssh.time'),
        sortValue: (row) => row.at,
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="text-[13px] text-text-2" data-ds-ts="true">
            <Bdi>{formatTs(row.at)}</Bdi>
          </span>
        ),
      },
      {
        id: 'address',
        header: t('xwhmSecurity.ssh.sourceIp'),
        sortValue: (row) => row.address,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.address}</Bdi>
          </span>
        ),
      },
      {
        id: 'username',
        header: t('xwhmSecurity.common.username'),
        sortValue: (row) => row.username,
        cell: (row) => (
          <span className="font-mono text-text-2">
            <Bdi>{row.username}</Bdi>
          </span>
        ),
      },
      {
        id: 'method',
        header: t('xwhmSecurity.ssh.method'),
        sortValue: (row) => row.method,
        mobileRole: 'metric',
        cell: (row) => <StatusBadge tone="warn" label={row.method} />,
      },
    ],
    [t, formatTs],
  )

  const sshActive = sshData?.host?.service.active === 'active'

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        sshData?.host ? (
          <StatusBadge
            tone={sshActive ? 'ok' : 'bad'}
            label={sshActive ? t('xwhmSecurity.ssh.sshdActive') : sshData.host.service.active ?? t('xwhmSecurity.ssh.stopped')}
          />
        ) : undefined
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={tab === 'policy' ? {
        label: t('xwhmSecurity.common.saveChanges'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving || !sshData,
        onClick: handleSavePolicy,
      } : undefined}
      secondaryActions={[
        {
          id: 'add-key',
          label: t('xwhmSecurity.ssh.addRootSshKey'),
          icon: <KeyRound className="size-4" aria-hidden="true" />,
          disabled: !secSsh?.keyActions.add,
          onSelect: () => setAddKeyOpen(true),
        },
        {
          id: 'root-password',
          label: t('xwhmSecurity.common.changeRootPassword'),
          icon: <LockKeyhole className="size-4" aria-hidden="true" />,
          disabled: Boolean(me?.impersonation),
          onSelect: () => setRootPasswordOpen(true),
        },
        {
          id: 'toggle-sshd',
          label: sshActive ? t('xwhmSecurity.ssh.stopSshd') : t('xwhmSecurity.ssh.startSshd'),
          icon: <Power className="size-4" aria-hidden="true" />,
          destructive: sshActive,
          onSelect: () => void handleServiceAction(sshActive ? 'stop' : 'start'),
        },
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => void loadData(),
        },
      ]}
    >
      <Tabs
        value={tab}
        onValueChange={(next) => setTab(next as typeof tab)}
        items={[
          {
            value: 'policy',
            label: t('xwhmSecurity.ssh.daemonAuthenticationPolicy'),
            content: (
              <div className="space-y-6">
                {sshData?.host && (
                  <FactGrid
                    items={[
                      {
                        id: 'today-acc',
                        label: t('xwhmSecurity.ssh.todayAcceptedLogins'),
                        value: formatNum(sshData.host.today.accepted),
                      },
                      {
                        id: 'today-fail',
                        label: t('xwhmSecurity.ssh.todayFailedAttempts'),
                        value: (
                          <>
                            {formatNum(sshData.host.today.failed)} {!sshData.host.today.complete && <CutNotice />}
                          </>
                        ),
                      },
                      {
                        id: 'open-sessions',
                        label: t('xwhmSecurity.ssh.openSshSessions'),
                        value:
                          sshData.host.openSessions?.state === 'read' && sshData.host.openSessions.count !== null
                            ? formatNum(sshData.host.openSessions.count)
                            : '—',
                      },
                      {
                        id: 'observedAt',
                        label: t('xwhmSecurity.common.lastObserved'),
                        value: (
                          <span data-ds-ts="true">
                            <Bdi>{formatTs(sshData.host.observedAt)}</Bdi>
                          </span>
                        ),
                      },
                    ]}
                  />
                )}

                <Card>
                  <CardHeader
                    title={t('xwhmSecurity.ssh.sshdConfigurationPortTransition')}
                    subtitle={t('xwhmSecurity.ssh.portChangesOpenNewFirewall')}
                  />
                  <CardBody>
                    <LiveFormNotice form={policyForm} className="mb-4" />
                    <div className="grid gap-4 sm:grid-cols-2">
                      <Field label={t('xwhmSecurity.ssh.sshPort')}>
                        {({ id }) => (
                          <Input
                            id={id}
                            type="number"
                            min={1}
                            max={65535}
                            value={port}
                            onChange={(e) => setPort(e.target.value)}
                            technicalLtr
                          />
                        )}
                      </Field>
                      <Field label={t('xwhmSecurity.ssh.rootLoginPolicy')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={rootLogin}
                            onValueChange={(v) => setRootLogin(v as SshRootLogin)}
                            options={[
                              { value: 'prohibit-password', label: t('xwhmSecurity.ssh.prohibitpasswordKeysOnly') },
                              { value: 'no', label: t('xwhmSecurity.ssh.noDisableRootSsh') },
                              { value: 'forced-commands-only', label: 'forced-commands-only' },
                              { value: 'yes', label: 'yes' },
                            ]}
                          />
                        )}
                      </Field>
                      <Switch
                        checked={pubkeyAuth}
                        onCheckedChange={setPubkeyAuth}
                        label={t('xwhmSecurity.ssh.publicKeyAuthentication')}
                      />
                      <Switch
                        checked={passwordAuth}
                        onCheckedChange={setPasswordAuth}
                        label={t('xwhmSecurity.ssh.passwordAuthentication')}
                        description={t('xwhmSecurity.ssh.recommendedOffWhenSshKeys')}
                      />
                      <Switch
                        checked={loginAlarm}
                        onCheckedChange={setLoginAlarm}
                        label={t('xwhmSecurity.ssh.alertInteractiveRootSshSignin')}
                        description={
                          sshData?.alarmChannels.length
                            ? t('xwhmSecurity.ssh.activeChannelsChannels', {
                                channels: sshData.alarmChannels.join(', '),
                              })
                            : t('xwhmSecurity.ssh.configureAlertChannelMonitoringAlerts')
                        }
                      />
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={handleSavePolicy}>
                      {t('xwhmSecurity.common.saveChanges')}
                    </Button>
                  </CardFooter>
                </Card>
              </div>
            ),
          },
          {
            value: 'keys',
            label: t('xwhmSecurity.ssh.rootAuthorizedKeysCount', {
              count: formatNum(secSsh?.ssh?.keys.items.length ?? 0),
            }),
            content: secSsh?.ssh ? (
              <DataTable
                rows={secSsh.ssh.keys.items}
                columns={keyColumns}
                rowActions={keyActions}
                getRowId={(row) => row.fingerprint}
                getRowLabel={(row) => row.comment || row.fingerprint}
                searchPlaceholder={t('xwhmSecurity.ssh.searchFingerprintsComments')}
                searchMatcher={(row, q) =>
                  row.fingerprint.toLowerCase().includes(q) || row.comment.toLowerCase().includes(q)
                }
                toolbarExtra={
                  <Button
                    variant="primary"
                    size="sm"
                    leadingIcon={<Plus className="size-3.5" aria-hidden="true" />}
                    disabled={!secSsh.keyActions.add}
                    onClick={() => setAddKeyOpen(true)}
                  >
                    {t('xwhmSecurity.ssh.addKey')}
                  </Button>
                }
              />
            ) : (
              <HostNoticeCard
                title={t('xwhmSecurity.ssh.sshAuthorizedKeysObservationUnavailable')}
                message={t('xwhmSecurity.ssh.connectHostAgentInspectManage')}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'failures',
            label: t('xwhmSecurity.ssh.failedAttemptsCount', {
              count: formatNum(secSsh?.ssh?.failedLogins.items.length ?? 0),
            }),
            content: secSsh?.ssh ? (
              <DataTable
                rows={secSsh.ssh.failedLogins.items}
                columns={failureColumns}
                getRowId={(row, ) => `${row.at}-${row.address}-${row.username}-${row.method}`}
                getRowLabel={(row) => row.address}
                toolbarExtra={<span className="text-[13px] text-muted">{t('xwhmSecurity.ssh.newestAttemptsShown')}</span>}
                searchPlaceholder={t('xwhmSecurity.ssh.searchIpUsername')}
                searchMatcher={(row, q) =>
                  row.address.toLowerCase().includes(q) || row.username.toLowerCase().includes(q)
                }
              />
            ) : (
              <HostNoticeCard
                title={t('xwhmSecurity.ssh.sshJournalUnavailable')}
                message={t('xwhmSecurity.ssh.connectHostAgentInspectRecent')}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'administrators',
            label: t('xwhmSecurity.ssh.administrators'),
            content: <AdminGroup />,
          },
        ]}
      />

      <Drawer
        open={addKeyOpen}
        onOpenChange={setAddKeyOpen}
        title={t('xwhmSecurity.ssh.addRootSshPublicKey')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddKeyOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleAddKey()}>
              {t('xwhmSecurity.ssh.addKeyButton')}
            </Button>
          </>
        }
      >
        <Field
          label={t('xwhmSecurity.ssh.opensshPublicKey')}
          hint={t('xwhmSecurity.ssh.startsSshed25519Sshrsa')}
          required
          problem={/^(?:sk-)?(?:ssh|ecdsa)-\S+\s+[A-Za-z0-9+/=]+(?:\s.*)?$/.test(publicKeyText.trim()) ? null : t('xwhmSecurity.ssh.startsSshed25519Sshrsa')}
        >
          {({ id }) => (
            <textarea
              id={id}
              rows={5}
              value={publicKeyText}
              onChange={(e) => setPublicKeyText(e.target.value)}
              placeholder="ssh-ed25519 AAAA... admin@workstation"
              dir="ltr"
              className="ds-input font-mono py-2"
            />
          )}
        </Field>
      </Drawer>

      <ConfirmDialog
        reversible
        open={closedLogins !== ''}
        onOpenChange={(open) => { if (!open) setClosedLogins('') }}
        title={t('xwhmSecurity.ssh.closeSignInTitle')}
        description={t('xwhmSecurity.ssh.closeSignInEffect')}
        targetLabel={closedLogins}
        destructive
        confirmLabel={t('xwhmSecurity.common.saveChanges')}
        onConfirm={savePolicy}
      />
      <ConfirmDialog
        reversible={false}
        open={Boolean(removeKeyTarget)}
        onOpenChange={(open) => {
          if (!open) setRemoveKeyTarget(null)
        }}
        title={t('xwhmSecurity.ssh.removeRootSshKey')}
        description={t('xwhmSecurity.ssh.whoeverUsesKeyNoLonger')}
        targetLabel={removeKeyTarget?.fingerprint ?? ''}
        destructive
        confirmLabel={t('xwhmSecurity.common.remove')}
        onConfirm={handleRemoveKey}
      />
      {rootPasswordOpen && <RootPasswordDialog onClose={() => setRootPasswordOpen(false)} />}
    </SecurityPageShell>
  )
}
