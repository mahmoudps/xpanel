import { Download, FileText } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, StatusBadge, useToast } from '../../../components/index.ts'
import { apiPost } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { UnitStatus, type UnitObservation } from './DaemonList.tsx'
import { PolicyCard, type PolicyView } from './PolicyCard.tsx'
import { RecordList, RecordLog, type RecordField, type RecordsView } from './RecordList.tsx'
import { bi, extractErrorInfo } from './shared.tsx'

interface FrpView extends PolicyView {
  readonly installed: boolean
  readonly version: string
  readonly observed: UnitObservation
}

interface Tunnel {
  readonly id: string
  readonly name: string
  readonly localPort: number
  readonly remotePort: number
}

const BASE = '/api/server/host-tools'

/** frp publishes a service of a server without a public address through one that has it. */
export function FrpTab() {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const [installing, setInstalling] = useState(false)
  const [log, setLog] = useState<'server' | 'client' | null>(null)

  const install = async (reload: () => Promise<void>) => {
    setInstalling(true)
    try {
      await apiPost(`${BASE}/frp-install`, {})
      pushToast({ tone: 'ok', title: bi(locale, 'frp is installed', 'ثُبّت frp') })
    } catch (err) {
      pushToast({ tone: 'bad', title: bi(locale, 'frp was not installed', 'لم يُثبَّت frp'), description: extractErrorInfo(err, locale).message })
    } finally {
      setInstalling(false)
    }
    await reload()
  }

  const token = (view: FrpView): RecordField => ({
    id: 'token', kind: 'technical', initial: '', label: bi(locale, 'Token', 'الرمز'),
    hint: view.policy.tokenSet === true
      ? bi(locale, 'A token is saved. Leave the field empty to keep it.', 'يوجد رمز محفوظ. اترك الحقل فارغًا للإبقاء عليه.')
      : bi(locale, '16 to 128 letters, digits, hyphens or underscores. Both sides use the same one.', 'من 16 إلى 128 من الأحرف أو الأرقام أو الشرطات. يستخدم الطرفان الرمز نفسه.'),
  })
  const enabled: RecordField = { id: 'enabled', kind: 'switch', initial: false, label: bi(locale, 'Run on this server', 'التشغيل على هذا الخادم') }

  const observed = (view: FrpView) => (
    <div className="flex flex-wrap items-center gap-2">
      {view.installed
        ? <UnitStatus unit={view.observed} />
        : <StatusBadge tone="neutral" label={bi(locale, 'Not installed', 'غير مثبّت')} />}
      <Bdi className="font-mono text-[12px] text-text-2">frp {view.version}</Bdi>
    </div>
  )
  const actions = (side: 'server' | 'client') => (view: FrpView, reload: () => Promise<void>) => view.installed
    ? <Button size="sm" leadingIcon={<FileText className="size-4" />} onClick={() => setLog(side)}>{bi(locale, 'Show log', 'عرض السجل')}</Button>
    : <Button size="sm" variant="primary" loading={installing} leadingIcon={<Download className="size-4" />} onClick={() => void install(reload)}>{bi(locale, 'Install frp', 'تثبيت frp')}</Button>

  return (
    <div className="space-y-6">
      <div className="grid gap-6 lg:grid-cols-2 items-start">
        <PolicyCard<FrpView>
          endpoint={`${BASE}/frp-server`}
          title={bi(locale, 'Public side (frp server)', 'الطرف العام (خادم frp)')}
          subtitle={bi(locale, 'Accepts tunnels from servers without a public address. Open its ports in the firewall.', 'يقبل الأنفاق من خوادم ليس لها عنوان عام. افتح منافذه في الجدار الناري.')}
          observed={observed}
          actions={actions('server')}
          fields={(view) => [
            enabled,
            { id: 'bindPort', kind: 'number', initial: 7000, min: 1024, max: 65535, label: bi(locale, 'Service port', 'منفذ الخدمة') },
            { id: 'portMin', kind: 'number', initial: 7100, min: 1024, max: 65535, label: bi(locale, 'First tunnel port', 'أول منفذ للأنفاق') },
            { id: 'portMax', kind: 'number', initial: 7199, min: 1024, max: 65535, label: bi(locale, 'Last tunnel port', 'آخر منفذ للأنفاق') },
            token(view),
          ]}
        />
        <PolicyCard<FrpView>
          endpoint={`${BASE}/frp-client`}
          title={bi(locale, 'Private side (frp client)', 'الطرف الخاص (عميل frp)')}
          subtitle={bi(locale, 'Connects this server to a public frp server.', 'يصل هذا الخادم بخادم frp عام.')}
          observed={observed}
          actions={actions('client')}
          fields={(view) => [
            enabled,
            { id: 'serverAddr', kind: 'technical', initial: '', label: bi(locale, 'Address of the frp server', 'عنوان خادم frp') },
            { id: 'serverPort', kind: 'number', initial: 7000, min: 1, max: 65535, label: bi(locale, 'Its service port', 'منفذ خدمته') },
            token(view),
          ]}
        />
      </div>
      <RecordList<Tunnel, RecordsView<Tunnel>>
        endpoint={`${BASE}/frp-tunnels`}
        nameOf={(row) => row.name}
        fields={() => [
          { id: 'name', kind: 'technical', initial: '', required: true, label: bi(locale, 'Name', 'الاسم'), hint: bi(locale, 'Lowercase letters, digits and hyphens.', 'أحرف لاتينية صغيرة وأرقام وشرطات.') },
          { id: 'localPort', kind: 'number', initial: 80, min: 1, max: 65535, label: bi(locale, 'Port on this server', 'المنفذ على هذا الخادم') },
          { id: 'remotePort', kind: 'number', initial: 7100, min: 1024, max: 65535, label: bi(locale, 'Port on the public server', 'المنفذ على الخادم العام') },
        ]}
        columns={() => [
          { id: 'name', header: bi(locale, 'Tunnel', 'النفق'), mobileRole: 'primary', sortValue: (row) => row.name, cell: (row) => <Bdi className="font-mono font-medium text-text">{row.name}</Bdi> },
          { id: 'local', header: bi(locale, 'Port here', 'المنفذ هنا'), numeric: true, mobileRole: 'secondary', cell: (row) => <Bdi>{row.localPort}</Bdi> },
          { id: 'remote', header: bi(locale, 'Public port', 'المنفذ العام'), numeric: true, mobileRole: 'metric', cell: (row) => <Bdi>{row.remotePort}</Bdi> },
        ]}
        addLabel={bi(locale, 'Add tunnel', 'إضافة نفق')}
        emptyTitle={bi(locale, 'No tunnels', 'لا توجد أنفاق')}
        emptyDescription={bi(locale, 'A tunnel of the client publishes one local TCP port on the public server.', 'ينشر نفق العميل منفذ TCP محليًا واحدًا على الخادم العام.')}
        removeDescription={bi(locale, 'The public port closes when the client applies the change. You can add the entry again.', 'يُغلق المنفذ العام عندما يطبّق العميل التغيير. يمكنك إضافة المدخل من جديد.')}
      />
      {log && (
        <RecordLog
          path={`${BASE}/frp-${log}/log`}
          title={log === 'server' ? bi(locale, 'frp server log', 'سجل خادم frp') : bi(locale, 'frp client log', 'سجل عميل frp')}
          onClose={() => setLog(null)}
        />
      )}
    </div>
  )
}
