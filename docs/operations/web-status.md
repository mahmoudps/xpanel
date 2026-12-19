# Apache status and nginx activity

A server administrator can open **Server status → Apache status** in the xWHM tools grid or
**Services → Apache status** in the sidebar. The page at `/whm/services/web-status` refreshes on
host metrics, service and saved-state events. **Refresh** takes another sample. A failed
refresh hides the previous sample, including the request list.

The root-only `GET /api/server/services/web-status` and `xwhmapi service web-status` return
the same read. `observedAt` dates the sample. `engine` is the configured engine, or `null`
when unknown. Each missing source is `null`. The top-level `state` is `read` when all applicable
sources answered, `partial` when only one answered, and `unavailable` when neither answered.
When OpenLiteSpeed is selected, only nginx applies.

## Interpreting a sample

- Apache reports its version, uptime, total accesses and bytes, and average requests and bytes
  per second over that uptime. Rates are unavailable for a zero-length interval. The worker bar
  groups the scoreboard by state. A free slot has no running worker. Busy workers can be holding
  an open connection without an active request.
- Current requests cover workers reading a request, sending a reply, logging or resolving a
  name. The display is capped at 1000 rows and reports the full active count. The fields are
  slot, process ID, mode, elapsed milliseconds, client address, virtual host and a redacted
  request label. Apache can limit the length of host names in its scoreboard. A request still
  receiving headers has no identifiable details. No query string, request headers, user
  information or arbitrary path segments leave the agent. Treat even this reduced output as
  private operational data.
- [nginx stub_status](https://nginx.org/en/docs/http/ngx_http_stub_status_module.html)
  supplies active connections, reading, writing and waiting counts, total accepted and
  handled connections, and total requests. Sampling contributes to the nginx counters.

## Host configuration and verification

The generation compiler enables extended Apache statistics and a named
[ScoreBoardFile](https://httpd.apache.org/docs/2.4/mod/mpm_common.html#scoreboardfile).
The first apply that changes the status include restarts Apache because a graceful reload
retains its existing shared memory. Schedule this apply for a service restart. The
agent checks the live parent executable, mapped inode, root ownership, private permissions and
record sizes against the [Apache scoreboard layout](https://github.com/apache/httpd/blob/2.4.x/include/scoreboard.h).
It accepts the Linux LP64 Apache 2.4 prefork/itk layout with one thread per process.
Unsupported layouts and stale or unreadable segments produce an unavailable source. The
compiler exposes no HTTP status handler. Apache documents that
[mod_status handlers can be selected in distributed configuration](https://httpd.apache.org/docs/2.4/mod/mod_status.html),
which would put other tenants' request data at risk.

nginx listens for status requests only on `/run/nginx-xpanel-status/status.sock`. The
managed nginx unit recreates its private directory at boot. Changes to that unit's drop-in
trigger a restart. The agent checks the socket peer and accepts only a complete successful
response within its read limit. On SELinux hosts the compiler restores the runtime
directory's policy label before nginx tests its configuration.

After a managed apply, confirm that root receives the expected sources, a reseller is
denied, and the sample time advances on refresh. Make a controlled request to a test site
and check that the corresponding counters advance. On enforcing hosts check for new
access denials. Verify that neither the status socket nor the scoreboard is readable
from a hosting account. Do not copy live request rows into logs or support reports.
