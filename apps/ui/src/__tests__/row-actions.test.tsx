import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { Button } from '../components/Button.tsx'
import { DataTable, type RowAction } from '../components/DataTable.tsx'
import { I18nProvider } from '../lib/i18n.tsx'

interface Service { readonly name: string; readonly running: boolean; readonly own: boolean }

const actions: readonly RowAction<Service>[] = [
  { id: 'power', action: row => <Button>{row.running ? 'Stop' : 'Start'}</Button> },
  { id: 'logs', action: row => row.running && <Button>Logs</Button> },
  { id: 'delete', action: row => row.own && <Button>Delete</Button> },
]
const render = (rows: readonly Service[]) => renderToStaticMarkup(
  <I18nProvider>
    <DataTable rows={rows} columns={[{ id: 'name', header: 'Name', cell: row => row.name }]} rowActions={actions} getRowId={row => row.name} />
  </I18nProvider>,
)

describe('row actions', () => {
  it('give every row the same places in the same order, and leave the place of a missing action empty', () => {
    const html = render([{ name: 'nginx', running: true, own: true }, { name: 'cron', running: false, own: false }])
    const rows = [...html.matchAll(/<td data-cell="actions"[^>]*>(.*?)<\/td>/gs)].map(([, cell = '']) =>
      [...cell.matchAll(/<div data-action="(\w+)">(.*?)<\/div>/gs)].map(([, id, button = '']) => [id, button.replace(/<[^>]+>/g, '')]))
    expect(rows).toEqual([
      [['power', 'Stop'], ['logs', 'Logs'], ['delete', 'Delete']],
      [['power', 'Start'], ['logs', ''], ['delete', '']],
    ])
    expect(html).toMatch(/<th[^>]*colSpan="3"[^>]*>Actions<\/th>/i)
  })

  it('count as columns of an empty table', () => {
    expect(render([])).toMatch(/<td colSpan="4"/i)
  })
})
