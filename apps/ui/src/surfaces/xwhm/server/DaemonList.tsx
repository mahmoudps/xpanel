import { Play, RotateCw, Square } from 'lucide-react'
import { Bdi, StatusBadge } from '../../../components/index.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { PolicyCard } from './PolicyCard.tsx'
import { RecordList, type RecordsView } from './RecordList.tsx'
import { bi, formatCount, formatTimestamp } from './shared.tsx'

/** What systemd says about a unit of the host tools. */
export interface UnitObservation {
  readonly unit: string
  readonly loadState: string | null
  readonly activeState: string | null
  readonly restarts: number | null
  readonly startedAt: string | null
}

export function UnitStatus({ unit }: { readonly unit: UnitObservation }) {
  const { locale } = useI18n()
  const label = {
    active: bi(locale, 'Running', 'يعمل'),
    activating: bi(locale, 'Starting', 'يبدأ'),
    inactive: bi(locale, 'Stopped', 'متوقف'),
    failed: bi(locale, 'Failed', 'فشل'),
  }[unit.activeState ?? '']
  const tone = unit.activeState === 'active' ? 'ok' : unit.activeState === 'failed' ? 'bad' : 'neutral'
  return <StatusBadge tone={tone} label={label ?? unit.activeState ?? bi(locale, 'Unknown', 'غير معروف')} />
}

interface Daemon {
  readonly id: string
  readonly name: string
  readonly command: string
  readonly user: string
  readonly directory: string
  readonly restart: string
  readonly enabled: boolean
  readonly remark: string
  readonly observed: UnitObservation
}

interface DaemonsView extends RecordsView<Daemon> {
  readonly users: readonly string[]
}

export function DaemonList() {
  const { locale } = useI18n()
  return (
    <div className="space-y-6">
      <RecordList<Daemon, DaemonsView>
        endpoint="/api/server/host-tools/daemons"
        nameOf={(row) => row.name}
        fields={(view) => [
          { id: 'name', kind: 'technical', initial: '', required: true, label: bi(locale, 'Name', 'الاسم'), hint: bi(locale, 'Lowercase letters, digits and hyphens.', 'أحرف لاتينية صغيرة وأرقام وشرطات.') },
          { id: 'command', kind: 'lines', initial: '', required: true, label: bi(locale, 'Program and arguments', 'البرنامج ووسائطه'), hint: bi(locale, 'The full path of the program on the first line, then one argument per line.', 'المسار الكامل للبرنامج في السطر الأول، ثم وسيط في كل سطر.') },
          { id: 'user', kind: 'select', initial: 'root', label: bi(locale, 'Runs as', 'يعمل بالمستخدم'), options: view.users.map(user => ({ value: user, label: user, technical: true })) },
          { id: 'directory', kind: 'technical', initial: '', label: bi(locale, 'Working folder', 'مجلد العمل') },
          {
            id: 'restart', kind: 'select', initial: 'on-failure', label: bi(locale, 'Start again', 'إعادة التشغيل'),
            options: [
              { value: 'on-failure', label: bi(locale, 'After a failure', 'بعد الفشل') },
              { value: 'always', label: bi(locale, 'Every time it ends', 'كلما انتهى') },
            ],
          },
          { id: 'enabled', kind: 'switch', initial: true, label: bi(locale, 'Start with the server', 'البدء مع الخادم') },
          { id: 'remark', kind: 'text', initial: '', label: bi(locale, 'Remark', 'ملاحظة') },
        ]}
        columns={() => [
          {
            id: 'name', header: bi(locale, 'Daemon', 'الخدمة الخلفية'), mobileRole: 'primary', sortValue: (row) => row.name,
            cell: (row) => (
              <div>
                <Bdi className="font-mono font-medium text-text">{row.name}</Bdi>
                {row.remark && <div className="text-[12px] text-text-2">{row.remark}</div>}
              </div>
            ),
          },
          { id: 'user', header: bi(locale, 'Runs as', 'يعمل بالمستخدم'), mobileRole: 'secondary', sortValue: (row) => row.user, cell: (row) => <Bdi className="font-mono">{row.user}</Bdi> },
          { id: 'state', header: bi(locale, 'Status', 'الحالة'), mobileRole: 'metric', cell: (row) => <UnitStatus unit={row.observed} /> },
          { id: 'started', header: bi(locale, 'Started', 'بدأ في'), cell: (row) => <Bdi>{formatTimestamp(row.observed.startedAt, locale)}</Bdi> },
          { id: 'restarts', header: bi(locale, 'Restarts', 'مرات الإعادة'), numeric: true, cell: (row) => formatCount(row.observed.restarts, locale) },
        ]}
        actions={[
          { id: 'start', label: bi(locale, 'Start', 'تشغيل'), icon: <Play className="size-4" />, done: bi(locale, 'Start requested', 'طُلب التشغيل'), disabled: (row) => row.observed.activeState === 'active' },
          { id: 'stop', label: bi(locale, 'Stop', 'إيقاف'), icon: <Square className="size-4" />, done: bi(locale, 'Stopped', 'أُوقف'), disabled: (row) => row.observed.activeState === 'inactive' },
          { id: 'restart', label: bi(locale, 'Restart', 'إعادة تشغيل'), icon: <RotateCw className="size-4" />, done: bi(locale, 'Restart requested', 'طُلبت إعادة التشغيل') },
        ]}
        log="read"
        addLabel={bi(locale, 'Add daemon', 'إضافة خدمة خلفية')}
        emptyTitle={bi(locale, 'No supervised daemons', 'لا توجد خدمات خلفية مُشرف عليها')}
        emptyDescription={bi(locale, 'The server keeps a daemon running and starts it again by the rule you choose.', 'يبقي الخادم الخدمة الخلفية عاملة ويعيد تشغيلها حسب القاعدة التي تختارها.')}
        removeDescription={bi(locale, 'The daemon stops and no longer starts with the server. Its files stay, and you can add it again.', 'تتوقف الخدمة ولا تبدأ مع الخادم بعد الآن. تبقى ملفاتها ويمكنك إضافتها من جديد.')}
      />
      <PolicyCard
        endpoint="/api/server/host-tools/daemon-profile"
        title={bi(locale, 'Restart limits of every daemon', 'حدود إعادة التشغيل لكل خدمة خلفية')}
        subtitle={bi(locale, 'A daemon that ends too often is left stopped until you start it.', 'تبقى الخدمة التي تنتهي كثيرًا متوقفة حتى تشغّلها.')}
        fields={() => [
          { id: 'restartSec', kind: 'number', initial: 3, min: 1, max: 600, label: bi(locale, 'Wait before a restart (s)', 'الانتظار قبل الإعادة (ث)') },
          { id: 'burst', kind: 'number', initial: 5, min: 1, max: 100, label: bi(locale, 'Restarts allowed', 'مرات الإعادة المسموحة') },
          { id: 'windowSec', kind: 'number', initial: 60, min: 10, max: 86400, label: bi(locale, 'Counted within (s)', 'تُحسب خلال (ث)') },
        ]}
      />
    </div>
  )
}
