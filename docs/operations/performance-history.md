# Host performance history

Open **System health → Performance history** in xWHM. Select an hour, a day
or a week. The charts run from oldest to newest, and the table starts with
the latest interval. Each headline shows the average for the latest interval
with that measurement. If a metric stopped reporting before the other readings,
its own last measurement time appears beside the value.

The root-only `GET /api/server/monitoring/performance` accepts one optional
`window` parameter. The default is `24h`. Unknown or repeated parameters and
unsupported windows fail validation.

| Window | UTC interval |
| --- | --- |
| `1h` | 1 minute |
| `6h`, `24h` | 5 minutes |
| `7d` | 30 minutes |
| `30d` | 2 hours |

`from` and `to` bound the requested time range. Only readings inside those
bounds contribute, including in the first and last intervals. The `at` field
marks the interval start. The report and each measured value include
`observedAt` for the latest contributing observation. An empty series has
no points and a null observation time. `samples` counts observations with
at least one reading. Each average and maximum uses only readings of that
metric. Missing values stay null. Used memory is total minus available
memory. Disk and memory use MiB.

The query scans the latest 16,384 host rows in the selected window and checks
one extra row for overflow. A capped read or an unreadable observation marks
the series as partial. Coverage depends on retention and collector uptime.
The host collector normally prunes data older than eight days, so a 30-day
request can contain fewer days. The dashboard uses the same daily series.

## Ops Assistant

The on-request `performance-check` uses the daily series. Both CPU and memory
need a reading within five minutes and the series must pass the completeness
checks above. The earlier of those two latest timestamps sets `performanceAt`
in Unix seconds. The scheduled `assess-performance` uses its latest CPU
observation from the last hour. Hermes checks the age of the source again
before using either result. Repeating an analysis cannot extend the lifetime
of an old observation.
