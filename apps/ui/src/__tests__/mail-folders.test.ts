import { expect, it } from 'vitest'
import { mailFolderLabel } from '../lib/mail-folders.ts'

it('names the standard mail folders in the reader\'s language and leaves every other name as it is', () => {
  const folders = ['INBOX', 'Sent', 'Drafts', 'Junk', 'Trash', 'Archive']
  expect(folders.map(folder => mailFolderLabel(folder, 'en'))).toEqual(['Inbox', 'Sent', 'Drafts', 'Junk', 'Trash', 'Archive'])
  expect(folders.map(folder => mailFolderLabel(folder, 'ar')))
    .toEqual(['البريد الوارد', 'المرسل', 'المسودات', 'الرسائل المزعجة', 'سلة المهملات', 'الأرشيف'])
  for (const own of ['INBOX.Sent', 'Sent/2026', 'Clients', 'constructor', '']) expect(mailFolderLabel(own, 'ar')).toBe(own)
})
