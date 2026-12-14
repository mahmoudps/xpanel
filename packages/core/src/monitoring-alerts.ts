import { msgid } from './i18n/index.ts'

/** Rules table rows in health-check order. A row with a unit has a threshold (bounds come from the API); the others fire on a health warning or problem. */
export const MONITORING_ALERT_ROWS: readonly { id: string; title: string; unit: string | null }[] = [
  { id: 'load', title: msgid('Load per processor'), unit: msgid('per processor') },
  { id: 'memory', title: msgid('Available memory'), unit: msgid('% available') },
  { id: 'swap', title: msgid('Swap use'), unit: msgid('% used') },
  { id: 'disk-space', title: msgid('Disk space per filesystem'), unit: msgid('% used') },
  { id: 'disk-inodes', title: msgid('Inodes per filesystem'), unit: msgid('% used') },
  { id: 'services', title: msgid('Failed services'), unit: null },
  { id: 'drift', title: msgid('Configuration drift'), unit: null },
  { id: 'certificates', title: msgid('Certificates expiring'), unit: msgid('days left') },
  { id: 'reboot', title: msgid('Reboot required'), unit: null },
  { id: 'bandwidth', title: msgid('Monthly bandwidth per account'), unit: msgid('% of plan limit') },
]
