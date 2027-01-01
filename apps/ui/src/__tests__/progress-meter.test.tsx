import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { JobLine, JobProgress, ProgressBar, ProgressMeter } from '../components/ProgressMeter.tsx'
import { ToastProvider } from '../components/Toast.tsx'
import { ApiError, setReaderLocale } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { isJobStarted, jobError, jobOutcome, type JobView, type Meter } from '../lib/jobs.ts'

const caller = vi.hoisted(() => ({ kind: 'root' }))
vi.mock('../lib/auth-context.tsx', () => ({ useAuth: () => ({ surface: 'xwhm', principal: caller }) }))

const render = (node: ReactNode) =>
  renderToStaticMarkup(<I18nProvider><ToastProvider>{node}</ToastProvider></I18nProvider>)

const meter = (over: Partial<Meter> = {}): Meter => ({
  steps: [{ id: 'databases', state: 'done' }, { id: 'archive', state: 'running' }, { id: 'store', state: 'pending' }],
  phase: 'archive',
  startedAt: '2026-12-21T10:00:00Z',
  updatedAt: '2026-12-21T10:00:30Z',
  ...over,
})

const job = (over: Partial<JobView> = {}): JobView => ({
  id: '6f1f5c3e-8f7a-4a43-9a52-2f7f0c7b6a11',
  referenceCode: 'XP-JOB-2026-000001',
  kind: 'backup.run',
  status: 'running',
  progress: 0,
  summary: 'Back up 3 accounts',
  summaryValues: [],
  accountId: null,
  actor: 'root',
  createdAt: '2026-12-21T10:00:00Z',
  startedAt: '2026-12-21T10:00:00Z',
  finishedAt: null,
  updatedAt: '2026-12-21T10:00:30Z',
  steps: [],
  error: null,
  failureClass: null,
  cancelRequested: false,
  cancellable: true,
  verification: null,
  logBytes: 0,
  meter: meter(),
  result: null,
  failure: null,
  ...over,
})

describe('ProgressBar', () => {
  it('states a measured share and leaves an unknown total without one', () => {
    const measured = renderToStaticMarkup(<ProgressBar percent={42} label="Backup" valueText="42%, Archive" />)
    expect(measured).toMatch(/<progress[^>]* aria-label="Backup"/)
    expect(measured).toContain('value="42"')
    expect(measured).toContain('max="100"')
    expect(measured).toContain('aria-valuetext="42%, Archive"')

    const unknown = renderToStaticMarkup(<ProgressBar label="Backup" valueText="Archive, total not known yet" />)
    expect(unknown).toContain('<progress')
    expect(unknown).not.toMatch(/<progress[^>]* value=/)
  })
})

it('is the one bar of the panel, beside the one of the installation', () => {
  // A bare element is drawn grey all over in some browsers.
  const sources: Record<string, string> = import.meta.glob(['../**/*.tsx', '!./**'], { query: '?raw', import: 'default', eager: true })
  const bare = Object.keys(sources).filter(path => /<progress\b/.test(sources[path]!))
  expect(bare.sort()).toEqual(['../components/ProgressMeter.tsx', '../setup/InstallScreen.tsx'])
})

describe('ProgressMeter', () => {
  it('shows the steps, bytes, speed and time left the server measured', () => {
    const html = render(
      <ProgressMeter
        title="Back up alice"
        status="running"
        meter={meter({ bytes: 1048576, bytesTotal: 4194304, rate: 524288, percent: 25, etaSeconds: 6 })}
      />,
    )
    expect(html).toContain('value="25"')
    expect(html).toContain('<bdi dir="ltr">')
    expect(html).toContain('Time left')
    expect(html).toContain('Speed')
    expect(html).toMatch(/<ol[^>]*aria-label="Steps"/)
    expect(html).not.toMatch(/[٠-٩]/)
  })

  it('never shows a share or a time left the server did not measure', () => {
    const html = render(<ProgressMeter title="Restore files" status="running" meter={meter({ bytes: 2048 })} />)
    expect(html).not.toMatch(/<progress[^>]* value=/)
    expect(html).toContain('total not known yet')
    expect(html).not.toContain('Time left')
  })

  it('shows a clear final state with the reason a run failed', () => {
    const done = render(<ProgressMeter title="Back up alice" status="succeeded" meter={meter({ percent: 80 })} />)
    expect(done).toContain('value="100"')
    expect(done).toContain('Done')
    expect(done).not.toContain('Speed')

    const failed = render(<ProgressMeter title="Back up alice" status="failed" meter={meter()} error="Disk quota exceeded" />)
    expect(failed).toContain('Failed')
    expect(failed).toContain('Disk quota exceeded')
  })

  it('names a File Manager archive job and counts its entries as items', () => {
    const html = render(<JobProgress job={job({
      kind: 'files.extract',
      meter: meter({ steps: [{ id: 'extract', state: 'running' }], phase: 'extract', done: 3, total: 4, unit: 'items', item: 'site/index.html', percent: 75 }),
    })} />)
    expect(html).toContain('Archive extraction')
    expect(html).toContain('Extracting the files')
    expect(html).toContain('Items')
    expect(html).toContain('site/index.html')
    expect(html).toContain('value="75"')
  })

  it('offers stop only while a stoppable run is going on', () => {
    const stoppable = render(<JobProgress job={job()} />)
    expect(stoppable).toContain('<button')
    expect(stoppable).toContain('Stop')
    expect(render(<JobProgress job={job({ cancellable: false })} />)).not.toContain('<button')
    expect(render(<JobProgress job={job({ status: 'succeeded' })} />)).not.toContain('<button')
    expect(render(<JobProgress job={job({ cancelRequested: true })} />)).toContain('disabled')
  })

  it('shows a reseller the jobs of its accounts without a stop the server refuses', () => {
    caller.kind = 'reseller'
    const html = render(<JobProgress job={job({ logBytes: 120 })} />)
    caller.kind = 'root'
    expect(html).toContain('<progress')
    expect(html).toContain('<details')
    expect(html).not.toContain('<button')
  })

  it('offers the log once the job has written one', () => {
    expect(render(<JobProgress job={job()} />)).not.toContain('<details')
    const logged = render(<JobProgress job={job({ logBytes: 120 })} />)
    expect(logged).toContain('<details')
    expect(logged).toContain('Log')
  })

  it('names a job by its kind and falls back to the server summary', () => {
    expect(render(<JobProgress job={job()} />)).toContain('Server backup run')
    expect(render(<JobProgress job={job({ kind: 'host.unknown' })} />)).toContain('Back up 3 accounts')
  })

  it('names a host job step by the title the server gave it', () => {
    const host = job({
      kind: 'php.install',
      steps: [{ id: 'install-packages', title: 'Install the PHP 8.4 packages', state: 'running', exitCode: null }],
      meter: meter({ steps: [{ id: 'install-packages', state: 'running' }], phase: 'install-packages' }),
    })
    expect(render(<JobProgress job={host} />)).toContain('Install the PHP 8.4 packages')
  })

  it('names the update of a site application and its stages, with no stop once it runs', () => {
    const change = job({
      kind: 'application.update',
      cancellable: false,
      meter: meter({
        steps: ['app-download', 'unpack', 'recovery', 'apply', 'site-check'].map((id, i) => ({
          id,
          state: i < 3 ? 'done' : i === 3 ? 'running' : 'pending',
        })),
        phase: 'apply',
        bytes: 1048576,
        bytesTotal: 2097152,
        percent: 50,
      }),
    })
    const html = render(<JobProgress job={change} />)
    expect(html).toContain('Application update')
    for (const stage of ['Downloading the application', 'Unpacking the archive', 'Recovery archive of the current files', 'Writing the application files', 'Checking that the site loads']) {
      expect(html).toContain(stage)
    }
    expect(html).not.toContain('<button')
  })

  it('names the fetch, the inspection and the sync of an account archive with their stages', () => {
    const shown = (kind: string, phase: string, measured: Partial<Meter>) =>
      render(<JobProgress job={job({ kind, cancellable: false, meter: meter({ steps: [], phase, ...measured }) })} />)
    // The source does not say how large the home is: its bytes stand without a share.
    const fetch = shown('restore.cpanel-import.fetch', 'home', { bytes: 1048576 })
    expect(fetch).toContain('Account archive fetch')
    expect(fetch).toContain('Copying the home folder')
    expect(fetch).not.toContain('%')
    const read = shown('restore.cpanel-import.inspect', 'read-archive', { bytes: 1048576, bytesTotal: 2097152, percent: 50 })
    expect(read).toContain('Account archive inspection')
    expect(read).toContain('Reading the archive&#x27;s contents')
    expect(read).toContain('50%')
    expect(shown('restore.cpanel-import.sync', 'exporting', {})).toContain('Imported account sync')
  })
})

describe('job results', () => {
  it('tells a started job from a reply answered at once', () => {
    expect(isJobStarted({ job: job() })).toBe(true)
    expect(isJobStarted({ backup: { file: 'a.tar.zst' } })).toBe(false)
    expect(isJobStarted(null)).toBe(false)
  })

  it('answers the start reply with the job result over it, field by field', () => {
    const started = { job: job(), zones: { restored: 2 }, counts: { restored: 1, skipped: 0 } }
    expect(jobOutcome(started, null)).toEqual({ zones: { restored: 2 }, counts: { restored: 1, skipped: 0 } })
    expect(jobOutcome(started, { counts: { restored: 5 } }))
      .toEqual({ zones: { restored: 2 }, counts: { restored: 5, skipped: 0 } })
    expect(jobOutcome({ job: job() }, 'done')).toBe('done')
  })

  it('rebuilds the error the request would have answered', () => {
    const failed = jobError(job({
      status: 'failed',
      failure: { status: 422, code: 'LIMIT_EXCEEDED', message: 'Disk quota exceeded', detail: { stateChanged: false } },
    }))
    expect(failed).toBeInstanceOf(ApiError)
    expect(failed.status).toBe(422)
    expect(failed.message).toBe('Disk quota exceeded')

    expect(jobError(job({ status: 'cancelled' })).status).toBe(409)
    expect(jobError(job({ status: 'failed', error: 'stopped' })).status).toBe(500)
    expect(failed.unknownOutcome).toBe(false)
  })

  it('says in the reader\'s language that a job stopped or failed without a reason', () => {
    setReaderLocale('ar')
    try {
      expect(jobError(job({ status: 'cancelled' })).message).toBe('أُوقفت المهمة قبل أن تنتهي.')
      expect(jobError(job({ status: 'failed' })).message).toBe('فشلت المهمة ولم تذكر السبب.')
    } finally {
      setReaderLocale(null)
    }
  })

  it('never calls a job whose end nobody saw a failure', () => {
    const interrupted = job({
      status: 'failed', failureClass: 'unknown_outcome', error: 'The agent stopped while this job ran', meter: meter(),
    })
    expect(jobError(interrupted).unknownOutcome).toBe(true)
    expect(jobError({ ...interrupted, failure: { status: 503, code: 'SERVICE_UNAVAILABLE', message: 'stopped' } }).unknownOutcome).toBe(true)
    const html = render(<JobProgress job={interrupted} />)
    expect(html).toContain('Outcome unverified')
    expect(html).toContain('The agent stopped while this job ran')
    expect(html).not.toContain('Failed')
  })
})

describe('a job in a row and in a record', () => {
  it('shows its share, its step and the time left on one line, and no share that was not measured', () => {
    const line = (over: Partial<Meter>) => render(<JobLine job={job({ meter: meter(over) })} label="bob.example.test" />)
    const measured = line({ percent: 42, etaSeconds: 90 })
    expect(measured).toContain('aria-label="bob.example.test"')
    expect(measured).toContain('value="42"')
    expect(measured).toContain('1m 30s')
    expect(line({})).not.toContain(' value=')
  })

  it('dates the run and each step that ended', () => {
    const steps = [{ id: 'databases', state: 'done', finishedAt: '2026-12-21T10:00:12Z' }, { id: 'store', state: 'skipped' }] as const
    const past = job({ status: 'succeeded', meter: meter({ steps }) })
    const dated = render(<JobProgress job={past} dated />)
    expect(dated).toContain('2026-12-21 10:00 UTC')
    expect(dated.match(/2026-12-21 10:00:\d\d UTC/g)).toEqual(['2026-12-21 10:00:12 UTC'])
    expect(render(<JobProgress job={past} />)).not.toContain('2026-12-21')
  })
})
