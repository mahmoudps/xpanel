import { loadNamespace } from '../../../lib/i18n.tsx'

// The xMail settings pages' messages (lib/locales/xmailSettings). A module that shows them imports this one, so
// the shown locale's catalog is here before that module runs.
await loadNamespace('xmailSettings')
