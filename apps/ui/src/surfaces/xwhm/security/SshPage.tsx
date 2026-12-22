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
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { AdminGroup } from './AccessPolicies.tsx'
import { describeApiError, useSecurityText } from './i18n.ts'
import { FactGrid, HostNoticeCard, SecurityPageShell } from './shared.tsx'
import { RootPasswordDialog } from './RootPasswordDialog.tsx'
import type { WorkspacePageProps } from './types.ts'

type SshRootLogin = 'yes' | 'prohibit-password' | 'forced-commands-only' | 'no'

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
  const { locale, text, formatTs, formatNum } = useSecurityText()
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
  const loginAlarm = sshData?.settings.loginAlarm ?? false

  // Policy fields
  const savedPolicy = useMemo(
    () =>
      sshData
        ? {
            port: String(sshData.settings.port),
            passwordAuth: sshData.settings.passwordAuth,
            pubkeyAuth: sshData.settings.pubkeyAuth,
            rootLogin: sshData.settings.rootLogin,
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
    revision: '',
  })
  const { port, passwordAuth, pubkeyAuth, rootLogin } = policyForm.values
  const setPort = (value: string) => policyForm.set('port', value)
  const setPasswordAuth = (value: boolean) => policyForm.set('passwordAuth', value)
  const setPubkeyAuth = (value: boolean) => policyForm.set('pubkeyAuth', value)
  const setRootLogin = (value: SshRootLogin) => policyForm.set('rootLogin', value)

  // Add key drawer
  const [addKeyOpen, setAddKeyOpen] = useState(false)
  const [publicKeyText, setPublicKeyText] = useState('')
  const [removeKeyTarget, setRemoveKeyTarget] = useState<SshKeyItem | null>(null)

  const handleSavePolicy = async () => {
    if (!sshData) return
    setSaving(true)
    try {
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
          ? text('SSH policy verified & applied', 'تم التحقق من سياسة SSH وتطبيقها')
          : text('No changes to apply', 'لا توجد تغييرات لتطبيقها'),
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('SSH policy refused', 'تم رفض سياسة SSH'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleToggleAlarm = async (next: boolean) => {
    setSaving(true)
    try {
      await apiPut('/api/server/ssh/login-alarm', { enabled: next })
      await loadData()
      pushToast({
        tone: 'ok',
        title: next
          ? text('SSH login alarm enabled', 'تم تفعيل تنبيه تسجيل الدخول عبر SSH')
          : text('SSH login alarm disabled', 'تم تعطيل تنبيه تسجيل الدخول عبر SSH'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Alarm update failed', 'فشل تحديث التنبيه'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleServiceAction = async (action: 'start' | 'stop') => {
    setSaving(true)
    try {
      const res = await apiPost<{ verified: boolean }>('/api/server/ssh/service', { action })
      pushToast(
        res.verified
          ? {
              tone: 'ok',
              title: action === 'start' ? text('SSH daemon started', 'تم تشغيل خدمة SSH') : text('SSH daemon stopped', 'تم إيقاف خدمة SSH'),
            }
          : {
              tone: 'warn',
              title: text('SSH daemon state not confirmed', 'لم يتم التأكد من حالة خدمة SSH'),
              description: text('The command ran, but the port did not answer as expected. Check the status below.', 'نُفّذ الأمر، لكن المنفذ لم يستجب كما هو متوقع. راجع الحالة أدناه.'),
            },
      )
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Service action failed', 'فشل إجراء الخدمة'),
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
        title: text('Root SSH key added', 'تمت إضافة مفتاح SSH لحساب root'),
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Add key failed', 'فشلت إضافة المفتاح'),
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
      title: text('Root SSH key removed', 'تمت إزالة مفتاح SSH لحساب root'),
    })
    await loadData()
  }

  const keyColumns = useMemo<DataTableColumn<SshKeyItem>[]>(
    () => [
      {
        id: 'comment',
        header: text('Key comment / fingerprint', 'التعليق / البصمة'),
        sortValue: (row) => row.comment || row.fingerprint,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-semibold text-text">{row.comment || text('Unnamed key', 'مفتاح بدون اسم')}</span>
            <span className="font-mono text-[12px] text-muted">
              <Bdi>{row.fingerprint}</Bdi>
            </span>
          </div>
        ),
      },
      {
        id: 'type',
        header: text('Algorithm', 'الخوارزمية'),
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
        header: text('Management', 'الإدارة'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.protected ? 'info' : row.managed ? 'ok' : 'neutral'}
            label={
              row.protected
                ? text('Protected', 'محمي')
                : row.managed
                  ? text('Managed', 'مُدار')
                  : text('Unmanaged', 'غير مُدار')
            }
          />
        ),
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => {
          const canRemove = Boolean(secSsh?.keyActions.remove) && row.managed && !row.protected
          return (
            <div className="flex justify-end">
              <Button
                variant="ghost"
                size="sm"
                disabled={!canRemove}
                aria-label={text('Remove key', 'إزالة المفتاح')}
                onClick={() => setRemoveKeyTarget(row)}
              >
                <Trash2 className={`size-4 ${canRemove ? 'text-bad' : 'text-muted'}`} aria-hidden="true" />
              </Button>
            </div>
          )
        },
      },
    ],
    [text, secSsh?.keyActions.remove],
  )

  const failureColumns = useMemo<DataTableColumn<FailedLoginItem>[]>(
    () => [
      {
        id: 'at',
        header: text('Time', 'الوقت'),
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
        header: text('Source IP', 'عنوان المصدر'),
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
        header: text('Username', 'اسم المستخدم'),
        sortValue: (row) => row.username,
        cell: (row) => (
          <span className="font-mono text-text-2">
            <Bdi>{row.username}</Bdi>
          </span>
        ),
      },
      {
        id: 'method',
        header: text('Method', 'الطريقة'),
        sortValue: (row) => row.method,
        mobileRole: 'metric',
        cell: (row) => <StatusBadge tone="warn" label={row.method} />,
      },
    ],
    [text, formatTs],
  )

  const sshActive = sshData?.host?.service.active === 'active'

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        sshData?.host ? (
          <StatusBadge
            tone={sshActive ? 'ok' : 'bad'}
            label={sshActive ? text('sshd active', 'sshd نشط') : sshData.host.service.active ?? text('Stopped', 'متوقف')}
          />
        ) : undefined
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Review & apply', 'مراجعة وتطبيق'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving || !sshData,
        onClick: () => void handleSavePolicy(),
      }}
      secondaryActions={[
        {
          id: 'add-key',
          label: text('Add root SSH key', 'إضافة مفتاح SSH لـ root'),
          icon: <KeyRound className="size-4" aria-hidden="true" />,
          disabled: !secSsh?.keyActions.add,
          onSelect: () => setAddKeyOpen(true),
        },
        {
          id: 'root-password',
          label: text('Change root password', 'تغيير كلمة مرور root'),
          icon: <LockKeyhole className="size-4" aria-hidden="true" />,
          disabled: Boolean(me?.impersonation),
          onSelect: () => setRootPasswordOpen(true),
        },
        {
          id: 'toggle-sshd',
          label: sshActive ? text('Stop sshd', 'إيقاف sshd') : text('Start sshd', 'تشغيل sshd'),
          icon: <Power className="size-4" aria-hidden="true" />,
          destructive: sshActive,
          onSelect: () => void handleServiceAction(sshActive ? 'stop' : 'start'),
        },
        {
          id: 'refresh',
          label: text('Refresh', 'تحديث'),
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
            label: text('Daemon & authentication policy', 'سياسة الخدمة والمصادقة'),
            content: (
              <div className="space-y-6">
                {sshData?.host && (
                  <FactGrid
                    columns={4}
                    items={[
                      {
                        id: 'today-acc',
                        label: text('Today accepted logins', 'الدخول المقبول اليوم'),
                        value: formatNum(sshData.host.today.accepted),
                      },
                      {
                        id: 'today-fail',
                        label: text('Today failed attempts', 'المحاولات الفاشلة اليوم'),
                        value: formatNum(sshData.host.today.failed),
                      },
                      {
                        id: 'open-sessions',
                        label: text('Open SSH sessions', 'جلسات SSH المفتوحة'),
                        value:
                          sshData.host.openSessions?.state === 'read' && sshData.host.openSessions.count !== null
                            ? formatNum(sshData.host.openSessions.count)
                            : '—',
                      },
                      {
                        id: 'observedAt',
                        label: text('Last observed', 'آخر رصد'),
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
                    title={text('sshd configuration & port transition', 'إعدادات sshd وانتقال المنفذ')}
                    subtitle={text(
                      'Port changes open the new firewall port and verify an SSH banner before closing the previous port.',
                      'تغييرات المنفذ تفتح المنفذ الجديد في جدار الحماية وتتحقق من استجابة SSH قبل إغلاق المنفذ القديم.',
                    )}
                  />
                  <CardBody>
                    <LiveFormNotice form={policyForm} className="mb-4" />
                    <div className="ds-form max-w-xl">
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={text('SSH port', 'منفذ SSH')}>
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
                        <Field label={text('Root login policy', 'سياسة دخول root')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={rootLogin}
                              onValueChange={(v) => setRootLogin(v as SshRootLogin)}
                              options={[
                                { value: 'prohibit-password', label: text('prohibit-password (keys only)', 'prohibit-password (بالمفاتيح فقط)') },
                                { value: 'no', label: text('no (disable root SSH)', 'no (تعطيل دخول root عبر SSH)') },
                                { value: 'forced-commands-only', label: 'forced-commands-only' },
                                { value: 'yes', label: 'yes' },
                              ]}
                            />
                          )}
                        </Field>
                      </div>

                      <Switch
                        checked={pubkeyAuth}
                        onCheckedChange={setPubkeyAuth}
                        label={text('Public key authentication', 'المصادقة بالمفتاح العام')}
                      />
                      <Switch
                        checked={passwordAuth}
                        onCheckedChange={setPasswordAuth}
                        label={text('Password authentication', 'المصادقة بكلمة المرور')}
                        description={text(
                          'Recommended off when SSH keys are enrolled.',
                          'يُوصى بتعطيله عند الاعتماد على مفاتيح SSH.',
                        )}
                      />
                      <Switch
                        checked={loginAlarm}
                        onCheckedChange={(checked) => void handleToggleAlarm(checked)}
                        label={text('Alert on interactive root SSH sign-in', 'تنبيه عند دخول root التفاعلي عبر SSH')}
                        description={
                          sshData?.alarmChannels.length
                            ? text('Active channels: {channels}', 'القنوات النشطة: {channels}', {
                                channels: sshData.alarmChannels.join(', '),
                              })
                            : text('Configure an alert channel in Monitoring -> Alerts first.', 'أضف قناة تنبيه في المراقبة -> التنبيهات أولًا.')
                        }
                      />
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSavePolicy()}>
                      {text('Review & apply', 'مراجعة وتطبيق')}
                    </Button>
                  </CardFooter>
                </Card>
              </div>
            ),
          },
          {
            value: 'keys',
            label: text('Root authorized keys ({count})', 'مفاتيح root المصرح بها ({count})', {
              count: formatNum(secSsh?.ssh?.keys.items.length ?? 0),
            }),
            content: secSsh?.ssh ? (
              <DataTable
                rows={secSsh.ssh.keys.items}
                columns={keyColumns}
                getRowId={(row) => row.fingerprint}
                getRowLabel={(row) => row.comment || row.fingerprint}
                searchPlaceholder={text('Search fingerprints or comments...', 'ابحث بالبصمة أو التعليق...')}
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
                    {text('Add key', 'إضافة مفتاح')}
                  </Button>
                }
              />
            ) : (
              <HostNoticeCard
                title={text('SSH authorized_keys observation unavailable', 'ملاحظة مفاتيح SSH غير متاحة')}
                message={text(
                  'Connect the host agent to inspect and manage root SSH authorized keys.',
                  'قم بتوصيل وكيل المضيف لفحص وإدارة مفاتيح SSH المصرح بها لحساب root.',
                )}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'failures',
            label: text('Failed attempts ({count})', 'المحاولات الفاشلة ({count})', {
              count: formatNum(secSsh?.ssh?.failedLogins.items.length ?? 0),
            }),
            content: secSsh?.ssh ? (
              <DataTable
                rows={secSsh.ssh.failedLogins.items}
                columns={failureColumns}
                getRowId={(row, ) => `${row.at}-${row.address}-${row.username}-${row.method}`}
                getRowLabel={(row) => row.address}
                searchPlaceholder={text('Search IP or username...', 'ابحث بعنوان IP أو اسم المستخدم...')}
                searchMatcher={(row, q) =>
                  row.address.toLowerCase().includes(q) || row.username.toLowerCase().includes(q)
                }
              />
            ) : (
              <HostNoticeCard
                title={text('SSH journal unavailable', 'سجل SSH غير متاح')}
                message={text(
                  'Connect the host agent to inspect recent SSH authentication failures.',
                  'قم بتوصيل وكيل المضيف لعرض محاولات الدخول الفاشلة الأخيرة عبر SSH.',
                )}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'administrators',
            label: text('Administrators', 'المديرون'),
            content: <AdminGroup />,
          },
        ]}
      />

      <Drawer
        open={addKeyOpen}
        onOpenChange={setAddKeyOpen}
        title={text('Add root SSH public key', 'إضافة مفتاح SSH عام لحساب root')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddKeyOpen(false)} disabled={saving}>
              {text('Cancel', 'إلغاء')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleAddKey()}>
              {text('Add key', 'إضافة المفتاح')}
            </Button>
          </>
        }
      >
        <Field
          label={text('OpenSSH public key', 'مفتاح OpenSSH العام')}
          hint={text('Starts with ssh-ed25519 or ssh-rsa.', 'يبدأ بـ ssh-ed25519 أو ssh-rsa.')}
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
        reversible={false}
        open={Boolean(removeKeyTarget)}
        onOpenChange={(open) => {
          if (!open) setRemoveKeyTarget(null)
        }}
        title={text('Remove root SSH key', 'إزالة مفتاح SSH لحساب root')}
        description={text(
          'Whoever uses this key can no longer sign in as root. Keep another working key. This cannot be undone, but you can add the key again.',
          'لن يتمكن من يستخدم هذا المفتاح من الدخول بحساب root. أبقِ مفتاحًا آخر يعمل. لا يمكن التراجع، لكن يمكنك إضافة المفتاح من جديد.',
        )}
        targetLabel={removeKeyTarget?.fingerprint ?? ''}
        destructive
        confirmLabel={text('Remove', 'إزالة')}
        onConfirm={handleRemoveKey}
      />
      {rootPasswordOpen && <RootPasswordDialog onClose={() => setRootPasswordOpen(false)} />}
    </SecurityPageShell>
  )
}
