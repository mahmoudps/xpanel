import { loadNamespace } from '../../../lib/i18n.tsx'

// The xWHM mail pages' messages (lib/locales/xwhmMail). A module that shows them imports this one, so
// the shown locale's catalog is here before that module runs.
await loadNamespace('xwhmMail')
