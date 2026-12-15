import { toAsciiDigits } from '../../../lib/formatters.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import type { ServerHealthCheckId } from './types.ts'

export function pick(locale: LocaleCode, en: string, ar: string): string {
  return toAsciiDigits(locale === 'ar' ? ar : en)
}

export function healthCheckLabel(id: ServerHealthCheckId, locale: LocaleCode): string {
  const labels: Record<ServerHealthCheckId, readonly [string, string]> = {
    load: ['CPU load average', 'معدل حمل المعالج'],
    memory: ['Available memory', 'الذاكرة المتاحة'],
    swap: ['Swap usage', 'استخدام مساحة التبديل'],
    'disk-space': ['Disk space', 'مساحة القرص'],
    'disk-inodes': ['Disk inodes', 'عقد الملفات (Inodes)'],
    services: ['System services', 'خدمات النظام'],
    drift: ['Configuration drift', 'انحراف الإعدادات'],
    certificates: ['TLS certificates', 'شهادات TLS'],
    reboot: ['Reboot requirement', 'الحاجة لإعادة التشغيل'],
    bandwidth: ['Account bandwidth', 'استهلاك النطاق الترددي'],
  }
  const pair = labels[id]
  return pick(locale, pair[0], pair[1])
}

export function healthStateBadge(state: 'ok' | 'warning' | 'problem' | 'unavailable', locale: LocaleCode): {
  readonly tone: 'ok' | 'warn' | 'bad' | 'neutral'
  readonly label: string
} {
  switch (state) {
    case 'ok':
      return { tone: 'ok', label: pick(locale, 'Healthy', 'سليم') }
    case 'warning':
      return { tone: 'warn', label: pick(locale, 'Warning', 'تحذير') }
    case 'problem':
      return { tone: 'bad', label: pick(locale, 'Problem', 'مشكلة') }
    default:
      return { tone: 'neutral', label: pick(locale, 'Unavailable', 'غير متاح') }
  }
}

export function jobStatusBadge(status: 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled', locale: LocaleCode): {
  readonly tone: 'ok' | 'warn' | 'bad' | 'info' | 'neutral'
  readonly label: string
} {
  switch (status) {
    case 'queued':
      return { tone: 'neutral', label: pick(locale, 'Queued', 'في الانتظار') }
    case 'running':
      return { tone: 'info', label: pick(locale, 'Running', 'قيد التنفيذ') }
    case 'succeeded':
      return { tone: 'ok', label: pick(locale, 'Succeeded', 'نجحت') }
    case 'failed':
      return { tone: 'bad', label: pick(locale, 'Failed', 'فشلت') }
    case 'cancelled':
      return { tone: 'warn', label: pick(locale, 'Cancelled', 'ملغاة') }
  }
}
