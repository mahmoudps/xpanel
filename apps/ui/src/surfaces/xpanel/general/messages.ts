import { loadNamespace } from '../../../lib/i18n.tsx'

// The xPanel general pages' messages (lib/locales/xpanelGeneral). A module that shows them imports this one, so
// the shown locale's catalog is here before that module runs.
await loadNamespace('xpanelGeneral')
