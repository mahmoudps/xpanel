import { loadNamespace } from '../../../lib/i18n.tsx'

// The xMail calendar and contacts pages' messages (lib/locales/xmailPim). A module that shows them imports this
// one, so the shown locale's catalog is here before that module runs.
await loadNamespace('xmailPim')
