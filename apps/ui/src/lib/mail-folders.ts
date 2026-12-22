import { lookupMessage } from './i18n.tsx'
import type { LocaleCode } from './types.ts'

/** The name a reader sees for a mail folder: a standard one in their language, any other as it is stored. */
export function mailFolderLabel(folder: string, locale: LocaleCode): string {
  return lookupMessage(locale, `common.mailFolders.${folder.toLowerCase()}`) ?? folder
}
