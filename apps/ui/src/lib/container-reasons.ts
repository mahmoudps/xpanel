import { toAsciiDigits } from './formatters.ts'
import type { LocaleCode } from './types.ts'

/** Readable text for the reason codes the agent gives when containers cannot be read or run. */
const REASONS: Readonly<Record<string, readonly [en: string, ar: string]>> = {
  'not-installed': ['Podman is not installed on this server', 'Podman غير مثبّت على هذا الخادم'],
  'engine-absent': ['Podman is not installed on this server', 'Podman غير مثبّت على هذا الخادم'],
  'no-engine': ['No container engine is installed', 'لا يوجد محرك حاويات مثبّت'],
  'engine-unavailable': ['The container engine is not available for this account', 'محرك الحاويات غير متاح لهذا الحساب'],
  'engine-unreachable': ['The container engine did not answer', 'محرك الحاويات لم يستجب'],
  'invalid-engine-output': ['The container engine gave an answer that could not be read', 'أعاد محرك الحاويات ردًا تعذّرت قراءته'],
  'account-task-limit': [
    'The account reached its process limit. Stop a container or raise the plan\'s process limit.',
    'وصل الحساب إلى حد العمليات. أوقف حاوية أو ارفع حد العمليات في الخطة.',
  ],
  'stale-pause': [
    'The account\'s container session did not recover. Stop its containers, then refresh.',
    'لم تتعافَ جلسة حاويات الحساب. أوقف حاوياته ثم حدّث الصفحة.',
  ],
  'newuidmap-missing': ['The uidmap package is missing', 'حزمة uidmap غير مثبّتة'],
  'network-helper-missing': ['The container network helper (slirp4netns) is missing', 'أداة شبكة الحاويات (slirp4netns) غير مثبّتة'],
  'no-subordinate-ids': ['The account has no subordinate user IDs for containers', 'لا توجد للحساب معرّفات فرعية لتشغيل الحاويات'],
  'system-user': ['System users cannot run containers', 'لا يمكن لمستخدمي النظام تشغيل الحاويات'],
}

/** The reason in words, or the code itself when it is one this screen does not know yet. */
export function containerReasonLabel(locale: LocaleCode, reason: string | null | undefined): string | undefined {
  if (!reason) return undefined
  const pair = REASONS[reason]
  return pair ? toAsciiDigits(locale === 'ar' ? pair[1] : pair[0]) : reason
}
