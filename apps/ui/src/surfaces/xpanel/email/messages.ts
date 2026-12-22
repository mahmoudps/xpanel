import { loadNamespace } from '../../../lib/i18n.tsx'

// The xPanel email pages' messages (lib/locales/xpanelEmail). A module that shows them imports this one, so
// the shown locale's catalog is here before that module runs.
await loadNamespace('xpanelEmail')
