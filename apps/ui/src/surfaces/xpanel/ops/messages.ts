import { loadNamespace } from '../../../lib/i18n.tsx'

// The xPanel ops pages' messages (lib/locales/xpanelOps). A module that shows them imports this one, so
// the shown locale's catalog is here before that module runs.
await loadNamespace('xpanelOps')
