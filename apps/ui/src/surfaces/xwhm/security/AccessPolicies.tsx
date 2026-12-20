import { ShieldPlus, UserMinus } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, ConfirmDialog, DataTable, ErrorState, Select, Skeleton, StatusBadge, useToast } from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { PolicyCard, type PolicyView } from '../server/PolicyCard.tsx'
import { bi, extractErrorInfo } from '../server/shared.tsx'

interface AppliedView extends PolicyView {
  readonly application: 'applied' | 'drift' | 'unavailable' | 'unmanaged'
}

function Application({ state }: { readonly state: AppliedView['application'] }) {
  const { locale } = useI18n()
  const label = {
    applied: bi(locale, 'The server matches the saved choice', 'الخادم مطابق للاختيار المحفوظ'),
    drift: bi(locale, 'The server differs from the saved choice', 'الخادم مختلف عن الاختيار المحفوظ'),
    unavailable: bi(locale, 'The server state could not be read', 'تعذّرت قراءة حالة الخادم'),
    unmanaged: bi(locale, 'As the distribution installed it', 'كما ثبّتته التوزيعة'),
  }[state]
  return <StatusBadge tone={state === 'applied' ? 'ok' : state === 'unmanaged' ? 'neutral' : 'warn'} label={label} />
}

/** Keeps accounts from sending mail past this server's own mail service. */
export function SmtpRestrictionCard() {
  const { locale } = useI18n()
  return (
    <PolicyCard<AppliedView>
      endpoint="/api/server/sec/smtp-restrictions"
      title={bi(locale, 'Direct outgoing SMTP', 'SMTP الصادر المباشر')}
      subtitle={bi(
        locale,
        'A compromised site often sends spam straight to other mail servers, where the limits above do not count it.',
        'كثيرًا ما يرسل الموقع المخترق بريدًا مزعجًا إلى خوادم البريد الأخرى مباشرة، فلا تشمله الحدود أعلاه.',
      )}
      observed={(view) => <Application state={view.application} />}
      fields={() => [{
        id: 'enabled', kind: 'switch', initial: false,
        label: bi(locale, 'Block accounts from ports 25, 465 and 587 of other servers', 'منع الحسابات من المنافذ 25 و465 و587 في الخوادم الأخرى'),
        hint: bi(locale, 'Mail through this server keeps working. Sites that use an external SMTP service stop sending.', 'يستمر البريد المرسل عبر هذا الخادم. وتتوقف المواقع التي تستخدم خدمة SMTP خارجية عن الإرسال.'),
      }]}
    />
  )
}

interface TracerouteView extends AppliedView {
  readonly tools: readonly { readonly path: string; readonly mode: string }[]
}

export function TracerouteCard() {
  const { locale } = useI18n()
  return (
    <PolicyCard<TracerouteView>
      endpoint="/api/server/sec/traceroute"
      title={bi(locale, 'Traceroute', 'Traceroute')}
      subtitle={bi(locale, 'Traceroute shows the network path and the routers in front of this server.', 'يُظهر traceroute مسار الشبكة والموجّهات التي أمام هذا الخادم.')}
      observed={(view) => view.tools.length > 0
        ? (
            <div className="flex flex-wrap items-center gap-2">
              <Application state={view.application} />
              {view.tools.map(tool => <Bdi key={tool.path} className="font-mono text-[12px] text-text-2">{tool.path} {tool.mode}</Bdi>)}
            </div>
          )
        : <StatusBadge tone="neutral" label={bi(locale, 'No traceroute program is installed', 'لا يوجد برنامج traceroute مثبّت')} />}
      // Until a choice is saved the programs stay as the distribution installed them: open.
      fields={() => [{ id: 'allowed', kind: 'switch', initial: true, label: bi(locale, 'Accounts may use traceroute', 'يمكن للحسابات استخدام traceroute') }]}
    />
  )
}

interface GroupView {
  readonly group: string
  readonly state: 'read' | 'group_missing'
  readonly members: readonly { readonly username: string; readonly account: boolean }[]
  readonly accounts: readonly { readonly username: string; readonly member: boolean }[]
}

const GROUP = '/api/server/sec/admin-group'

/** Hosting accounts that may become root with sudo. */
export function AdminGroup() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<GroupView>(GROUP, { signal }),
    { deps: [locale], topics: ['state', 'host:ssh'] },
  )
  const [picked, setPicked] = useState('')
  const [pending, setPending] = useState<{ action: 'add' | 'remove'; username: string } | null>(null)
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  const open = data.accounts.filter(account => !account.member)
  return (
    <>
      <DataTable
        rows={data.members}
        getRowId={(row) => row.username}
        getRowLabel={(row) => row.username}
        toolbarExtra={data.state === 'read' && (
          <div className="flex flex-wrap items-center gap-2">
            <Select
              ariaLabel={bi(locale, 'Account', 'الحساب')}
              placeholder={bi(locale, 'Choose an account', 'اختر حسابًا')}
              value={picked}
              onValueChange={setPicked}
              options={open.map(account => ({ value: account.username, label: account.username, technical: true }))}
            />
            <Button
              variant="primary"
              leadingIcon={<ShieldPlus className="size-4" />}
              disabled={!open.some(account => account.username === picked)}
              onClick={() => setPending({ action: 'add', username: picked })}
            >
              {bi(locale, 'Make administrator', 'جعله مديرًا')}
            </Button>
          </div>
        )}
        emptyTitle={data.state === 'read'
          ? bi(locale, `No members in the ${data.group} group`, `لا يوجد أعضاء في مجموعة ${data.group}`)
          : bi(locale, `The ${data.group} group does not exist on this server`, `مجموعة ${data.group} غير موجودة على هذا الخادم`)}
        emptyDescription={bi(locale, 'Members of this group can become root with sudo.', 'يستطيع أعضاء هذه المجموعة استخدام صلاحيات root عبر sudo.')}
        columns={[
          { id: 'user', header: bi(locale, `Members of ${data.group}`, `أعضاء ${data.group}`), mobileRole: 'primary', sortValue: (row) => row.username, cell: (row) => <Bdi className="font-mono font-medium text-text">{row.username}</Bdi> },
          { id: 'kind', header: bi(locale, 'Kind', 'النوع'), mobileRole: 'secondary', cell: (row) => row.account ? bi(locale, 'Hosting account', 'حساب استضافة') : bi(locale, 'System user, managed on the server', 'مستخدم نظام يُدار على الخادم') },
          {
            id: 'actions', header: t('common.actions'), align: 'end', mobileRole: 'actions',
            cell: (row) => row.account && (
              <Button size="sm" variant="danger" leadingIcon={<UserMinus className="size-4" />} onClick={() => setPending({ action: 'remove', username: row.username })}>
                {bi(locale, 'Remove', 'إزالة')}
              </Button>
            ),
          },
        ]}
      />
      <ConfirmDialog
        open={pending !== null}
        onOpenChange={(next) => { if (!next) setPending(null) }}
        title={pending?.action === 'add' ? bi(locale, 'Give this account root access?', 'منح هذا الحساب صلاحيات root؟') : bi(locale, 'Remove root access?', 'إزالة صلاحيات root؟')}
        description={pending?.action === 'add'
          ? bi(locale, 'The account can then read and change everything on this server, including every other account. You can remove the access later.', 'يستطيع الحساب بعدها قراءة كل شيء على هذا الخادم وتغييره، ومنه كل الحسابات الأخرى. يمكنك إزالة الصلاحيات لاحقًا.')
          : bi(locale, 'The account can no longer act as root. A session that is already open keeps its access until it ends. You can give the access again.', 'لن يعمل الحساب بصلاحيات root. تحتفظ الجلسة المفتوحة بصلاحياتها حتى تنتهي، ويمكنك منح الصلاحيات من جديد.')}
        targetLabel={pending?.username ?? ''}
        confirmLabel={pending?.action === 'add' ? bi(locale, 'Give access', 'منح الصلاحيات') : bi(locale, 'Remove access', 'إزالة الصلاحيات')}
        destructive
        onConfirm={async () => {
          if (!pending) return
          await apiPost(GROUP, { ...pending, confirmUsername: pending.username })
          setPicked('')
          pushToast({ tone: 'ok', title: bi(locale, 'The administrator group changed', 'تغيّرت مجموعة المديرين'), description: pending.username })
          await reload()
        }}
      />
    </>
  )
}
