import { ChevronDown } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, CodeBlock, Columns } from '../../../components/index.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { formatCount } from './shared.tsx'
import { lostData, manualWork, serviceNote, serviceStates, settledNotes, type ReportNote, type ReportNotice, type SourceService } from './transfer-report.ts'
import './messages.ts'

/** An application of the account as the source ran it. */
export interface SourceApplication {
  readonly site: string
  readonly path: string
  readonly runtime: 'node' | 'python' | 'ruby'
  readonly version: string | null
  readonly root: string
  readonly startup: string
}

const RUNTIME = { node: 'Node.js', python: 'Python', ruby: 'Ruby' } as const
const TONE = { ok: 'text-ok', warn: 'text-warn', bad: 'text-bad', neutral: 'text-muted' } as const
const HEADING = 'text-[15px] font-semibold text-text'

/** What of the account comes with the transfer, before anything is written: a number for each service and what is left of it. */
export function TransferServices({ services, notices }: {
  readonly services: readonly SourceService[]
  readonly notices: readonly ReportNotice[]
}) {
  const { locale, t } = useI18n()
  const rows = serviceStates(services, notices)
  return (
    <section className="@container grid min-w-0 gap-4">
      <h3 className={HEADING}>{t('xwhmServer.transferServices.title')}</h3>
      <dl className="grid grid-cols-2 gap-x-4 gap-y-6 @md:grid-cols-5">
        {rows.map(row => {
          const note = serviceNote(locale, row)
          return (
            // The number, the name and what is left stand on one line each across a row of services.
            <div key={row.service} className="row-span-3 grid min-w-0 grid-rows-subgrid gap-y-1 border-t border-line pt-3">
              <dt className="row-start-2 text-[13px] leading-(--ds-lh-13) text-text-2">{t(`xwhmServer.transferServices.services.${row.service}`)}</dt>
              <dd className={`row-start-1 text-[20px] leading-(--ds-lh-20) font-semibold tabular-nums ${row.found ? 'text-text' : 'text-muted'}`}>
                {row.found || row.state === 'none' ? <Bdi>{formatCount(row.found, locale)}</Bdi> : '—'}
              </dd>
              <dd className={`row-start-3 text-[13px] leading-(--ds-lh-13) font-medium ${TONE[note.tone]}`}>{note.text}</dd>
            </div>
          )
        })}
      </dl>
      {rows.some(r => r.state === 'unknown') && <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmServer.transferServices.unknownHint')}</p>}
    </section>
  )
}

/** The applications that are registered here with the import. */
export function TransferApplications({ applications }: { readonly applications: readonly SourceApplication[] }) {
  const { t } = useI18n()
  return (
    <section className="@container grid min-w-0 gap-4">
      <h3 className={HEADING}>{t('xwhmServer.transferServices.applications')}</h3>
      <dl className="grid gap-4 @md:grid-cols-2">
        {applications.map(app => (
          <div key={app.site + app.path} className="grid min-w-0 content-start gap-1">
            <dt className="text-[14px] leading-(--ds-lh-14) font-medium text-text wrap-anywhere"><Bdi>{app.site}{app.path === '/' ? '' : app.path}</Bdi></dt>
            <dd className="text-[13px] leading-(--ds-lh-13) text-text-2"><Bdi>{RUNTIME[app.runtime]}{app.version ? ` ${app.version}` : ''}</Bdi></dd>
            <dd className="font-mono text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere"><Bdi>{app.root}/{app.startup}</Bdi></dd>
          </div>
        ))}
      </dl>
    </section>
  )
}

/** The notes of an item. What one of them gives to run or to paste stands under it in its own frame. */
function NoteList({ notes }: { readonly notes: readonly ReportNote[] }) {
  return (
    <ul className="grid min-w-0 list-disc gap-3 ps-4 text-[13px] leading-(--ds-lh-13) wrap-anywhere">
      {notes.map(({ text, snippet }) => (
        <li key={`${text}\n${snippet ?? ''}`} className="min-w-0">
          {text}
          {snippet && <div className="mt-2"><CodeBlock wrap code={snippet} /></div>}
        </li>
      ))}
    </ul>
  )
}

/** One item with its notes: the first of them shows while it is closed, so nobody opens it to learn what it is about. */
function Notes({ title, page, notes, open }: { readonly title: string; readonly page?: string; readonly notes: readonly ReportNote[]; readonly open: boolean }) {
  const { t } = useI18n()
  return (
    <details open={open} className="group border-t border-line">
      <summary className="flex min-h-11 cursor-pointer list-none items-start gap-3 rounded-control py-3 [&::-webkit-details-marker]:hidden">
        <ChevronDown className="mt-0.5 size-4 shrink-0 text-muted group-open:rotate-180" aria-hidden="true" />
        <span className="grid min-w-0 flex-1 gap-1">
          <span className="text-[14px] leading-(--ds-lh-14) font-medium text-text">{title}</span>
          <span className="truncate text-[13px] leading-(--ds-lh-13) text-text-2 group-open:hidden" aria-hidden="true">{notes[0]?.text}</span>
        </span>
      </summary>
      <div className="grid gap-2 ps-7 pb-4 text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere">
        {page && <p className="font-medium text-text">{t('xwhmServer.transferReport.page')} {t(`nav.pages.xpanel.${page}`)}</p>}
        <NoteList notes={notes} />
      </div>
    </details>
  )
}

/** The data that does not come, before the choices: it can be a reason not to start. */
export function TransferLost({ notices }: { readonly notices: readonly ReportNotice[] }) {
  const { t } = useI18n()
  const lost = lostData(notices)
  return lost.length > 0 && (
    <section className="grid min-w-0 gap-2 rounded-control border border-bad-line bg-bad-soft p-4">
      <h3 className="text-[15px] font-semibold text-bad">{t('xwhmServer.transferServices.lost')}</h3>
      <NoteList notes={lost} />
    </section>
  )
}

/** What the import leaves for a person, in the order of the account's report. */
export function TransferWork({ notices }: { readonly notices: readonly ReportNotice[] }) {
  const { locale, t } = useI18n()
  const [open, setOpen] = useState(false)
  const work = manualWork({ state: 'review', notices, checks: [] })
  const settled = settledNotes(notices)
  const items = [
    ...work.map(({ id, page, details }) => ({ id, page, title: t(`xwhmServer.transferReport.work.${id}`), notes: details })),
    ...(settled.length ? [{ id: 'settled', page: undefined, title: `${t('xwhmServer.transferReport.settled')} (${formatCount(settled.length, locale)})`, notes: settled }] : []),
  ]
  // Two stacks, so that a note which opens moves only what stands under it.
  const half = Math.ceil(items.length / 2)
  return (
    <section className="grid min-w-0 gap-4">
      <div className="flex flex-wrap items-start justify-between gap-x-4 gap-y-2">
        <div className="grid min-w-0 gap-1">
          <h3 className={HEADING}>
            {t('xwhmServer.transferReport.byHand')}{work.length > 0 && <>{' '}<Bdi className="tabular-nums">({formatCount(work.length, locale)})</Bdi></>}
          </h3>
          <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t(work.length ? 'xwhmServer.transferServices.workHint' : 'xwhmServer.transferReport.nothingByHand')}</p>
        </div>
        {work.length > 1 && (
          <Button variant="ghost" size="sm" aria-pressed={open} onClick={() => setOpen(!open)}>
            {t(open ? 'xwhmServer.transferServices.closeNotes' : 'xwhmServer.transferServices.openNotes')}
          </Button>
        )}
      </div>
      <Columns>
        {[items.slice(0, half), items.slice(half)].filter(column => column.length > 0).map((column, index) => (
          <div key={index}>
            {column.map(({ id, ...item }) => <Notes key={id} {...item} open={open} />)}
          </div>
        ))}
      </Columns>
    </section>
  )
}
