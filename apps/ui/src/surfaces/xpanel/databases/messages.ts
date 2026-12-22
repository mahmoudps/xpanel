import { loadNamespace } from '../../../lib/i18n.tsx'

// The xPanel databases pages' messages (lib/locales/xpanelDatabases). A module that shows them imports this one,
// so the shown locale's catalog is here before that module runs.
await loadNamespace('xpanelDatabases')
