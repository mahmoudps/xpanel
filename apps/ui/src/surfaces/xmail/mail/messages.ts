import { loadNamespace } from '../../../lib/i18n.tsx'

// The xMail mail pages' messages (lib/locales/xmailMail). A module that shows them imports this one, so the shown
// locale's catalog is here before that module runs.
await loadNamespace('xmailMail')
