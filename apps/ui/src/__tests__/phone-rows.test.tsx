import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { Button } from '../components/Button.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../components/DataTable.tsx'
import { I18nProvider } from '../lib/i18n.tsx'

interface Entry { readonly name: string; readonly size: string | null; readonly links: number }

const place = (columns: readonly DataTableColumn<Entry>[], actions: readonly RowAction<Entry>[]) => renderToStaticMarkup(
  <I18nProvider>
    <DataTable
      rows={[{ name: 'index.php', size: '42 KiB', links: 0 }, { name: 'logs', size: null, links: 2 }]}
      columns={columns}
      rowActions={actions}
      getRowId={row => row.name}
    />
  </I18nProvider>,
)
const action = (id: string, phone?: 'none'): RowAction<Entry> => ({ id, phone, action: () => <Button>{id}</Button> })
const name: DataTableColumn<Entry> = { id: 'name', header: 'Name', cell: row => row.name }
const cells = (html: string) => [...html.matchAll(/<td data-cell="(\w+)"(?: data-phone="(\w+)")?[^>]*>(.*?)<\/td>/gs)]
  .map(([, , phone = '', content = '']) => [phone, content.replace(/<[^>]+>/g, '')])

describe('phone rows', () => {
  it('stand each value where its column says and leave out a value the row does not have', () => {
    const html = place([name, { id: 'size', header: 'Size', phone: 'opposite', cell: row => row.size }, { id: 'links', header: 'Links', numeric: true, phone: 'under', phoneLabel: true, cell: row => row.links }], [action('Edit'), action('Delete')])
    expect(html).toContain('data-phone="lines"')
    expect(html.match(/data-phone-label="true"/g)).toHaveLength(2)
    expect(cells(html)).toEqual([
      ['', 'index.php'], ['opposite', 'Size42 KiB'], ['under', 'Links0'], ['opposite', 'EditDelete'],
      ['', 'logs'], ['none', 'Size—'], ['under', 'Links2'], ['opposite', 'EditDelete'],
    ])
  })

  it('give more than two actions a line of their own, and leave a table without places as it is', () => {
    const size: DataTableColumn<Entry> = { id: 'size', header: 'Size', phone: 'opposite', cell: row => row.size }
    expect(cells(place([name, size], [action('Edit'), action('Copy'), action('Delete')]))[2]).toEqual(['', 'EditCopyDelete'])
    expect(cells(place([name, size], [action('Edit', 'none'), action('Copy'), action('Delete')]))[2]?.[0]).toBe('opposite')
    expect(place([name, { ...size, phone: undefined }], [action('Edit')])).not.toContain('data-phone')
  })
})
