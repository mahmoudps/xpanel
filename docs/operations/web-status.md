# Apache status and nginx activity

A server administrator can open **Server status → Apache status** in the xWHM tools grid or
**Services → Apache status** in the sidebar. The page at `/whm/services/web-status` takes a sample every 2 seconds while its tab is
visible, and on service and saved-state events. **Auto-refresh** off holds the page as it is, so the
list can be read. **Refresh** takes another sample at any time. A failed refresh hides the previous
sample, including the request list.

Most requests end within milliseconds. A finished request therefore stays in the list, marked
**Finished**, for 3 seconds after the page learned of it.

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
  slot, process ID, mode, elapsed milliseconds, client address, virtual host, and the method with
  the link. Apache keeps 63 characters of an active request and 31 of its host name: a longer link
  ends with `…` until the request finishes. A request still receiving headers has no details.
- Finished requests (`ended`) come from `/var/log/xpanel/apache/access.log`, which has one line for
  every request of every site, with its whole link. A sample answers those that ended within about 3
  seconds, the latest first, from at most the last 512 KiB of the log and at most 1000 rows. `id` is
  the place of the line in the file. Apache's requests to itself are left out. `ended` is `null` when
  the log could not be read.
- Links are shown whole, with their query strings, because the page answers root only and root reads
  the same lines in the log. They can hold private data, such as a password reset link, so a temporary
  administrator link does not open this read. Request headers are never answered.
- [nginx stub_status](https://nginx.org/en/docs/http/ngx_http_stub_status_module.html)
  supplies active connections, reading, writing and waiting counts, total accepted and
  handled connections, and total requests. Sampling contributes to the nginx counters.

## Host configuration and verification

The generation compiler enables extended Apache statistics and a named
[ScoreBoardFile](https://httpd.apache.org/docs/2.4/mod/mpm_common.html#scoreboardfile).
The first apply that changes the status include restarts Apache because a graceful reload
retains its existing shared memory. Schedule this apply for a service restart.

The agent verifies the running Apache parent and its shared memory mappings. It accepts
the Linux LP64 Apache 2.4 prefork/itk [scoreboard layout](https://github.com/apache/httpd/blob/2.4.62/include/scoreboard.h)
with one thread per process. [APR stores the segment length](https://github.com/apache/apr/blob/1.7.0/shmem/unix/shm.c#L254-L386)
in different places depending on its shared memory backend.

- For a POSIX object or a mapped file, the agent requires a private root-owned file
  with the mapped inode. The first eight bytes must match the file size. An invalid
  file mapping stops the sample.
- With no such file mapping, the agent checks for a System V segment. In this case
  `/run/httpd-xpanel-status` is a root-owned eight-byte size marker. Hosting accounts
  may be able to read that size. The worker records live in a separate private segment.
  The agent checks its key, identifier, creator PID, ownership, permissions and size
  against the marker and the Apache parent's mapping before attaching read-only.

Unsupported layouts and stale or unreadable segments leave Apache unavailable.
The compiler exposes no HTTP status handler. Apache documents that
[mod_status handlers can be selected in distributed configuration](https://httpd.apache.org/docs/2.4/mod/mod_status.html),
which would put other tenants' request data at risk.
The status module is off on Debian and Ubuntu, and on Enterprise Linux an apply takes the status and
info modules out of the files in `/etc/httpd/conf.modules.d` that load them.

nginx listens for status requests only on `/run/nginx-xpanel-status/status.sock`. The
managed nginx unit recreates its private directory at boot. Changes to that unit's drop-in
trigger a restart. The agent checks the socket peer and accepts only a complete successful
response within its read limit. On SELinux hosts the compiler restores the runtime
directory's policy label before nginx tests its configuration.

After a managed apply, confirm that root receives the expected sources, a reseller is
denied, and the sample time advances on refresh. Make a controlled request to a test site
and check that the corresponding counters advance. On enforcing hosts check for new
access denials. Verify that neither the status socket nor the worker records are readable
from a hosting account. Do not copy live request rows into logs or support reports.
