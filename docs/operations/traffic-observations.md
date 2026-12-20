# Reviewing traffic changes

In xWHM, open **Security → Flood Protection → Observed traffic**. Compare the latest host rate with the baseline for each protocol. A sustained increase can offer a tighter limit for a specific layer. Review the current and proposed per-source limits before applying. Save or discard any unfinished edits first.

Check the affected hosted sites, DNS and other services from a second connection. Keep the original xWHM session open. Confirm connectivity from that session within 120 seconds of applying. Otherwise the server tries to restore the prior policy. If the result is uncertain, refresh the page, check the services and resolve any pending recovery before retrying.

## Measurements and limits

The existing host metrics task samples cumulative counters once a minute and keeps them in the host metrics history. Opening a page does not advance this series. The sample contains totals only. It retains no address, account, URL, header or message content. All four series cover the host, including traffic outside the scope of the filters. An increase can reflect legitimate demand. It cannot identify a particular source or prove an attack.

| Layer | Counter used for detection | Scope of a reviewed limit | Per-source range per second |
| --- | --- | --- | --- |
| L3 | Linux IPv4 and IPv6 incoming ICMP echo requests | Echo requests when the firewall allows ping | 10–25 |
| L4 | Linux TCP passive opens across both families | New TCP SYNs on hosting ports, excluding SSH and management TCP ports | 30–60 |
| L4 | Linux IPv4 and IPv6 UDP datagrams delivered | Original-direction UDP packets to ports 53 and 443 | 60–120 |
| L7 | Total nginx requests from the private status socket | Requests per hosted site and client address | 20–45 |

The Linux sources are `/proc/net/snmp` and `/proc/net/snmp6`. Kernel counters do not measure packets lost upstream or all attempts dropped before delivery. The nginx counter includes status requests, panel traffic and other virtual hosts. Its collection adds a local status request to each sample. Clients sharing an address may collectively reach the proposed cap.

The API reads up to 256 recent host metric rows and selects the latest 16 scheduled samples. It divides successive counter differences by elapsed seconds and rounds up. The upper median of the first 12 rates is the baseline. Each of the last 3 rates must exceed both 4 times the baseline and twice the upper bound in the table. The proposed limit is twice the baseline, clamped to the range shown. The API checks each protocol independently. An isolated spike cannot change the policy.

A timestamp in the future or older than 90 seconds is stale. An interval outside 45–75 seconds, a decreasing counter, too little history or a missing measurement prevents a suggestion for that protocol. Echo and UDP require counters for both families. A new baseline takes about 15 minutes. A counter reset followed by enough new traffic to exceed its previous value between samples may be indistinguishable from normal growth.

## Permissions and recovery

Sampling alone never edits a rule. The [existing traffic policy](../decisions/traffic-protection.md) continues to govern packet meters, adaptive quiet periods and web request queues. Suggestions preserve the selected mode, explicit burst settings, concurrent connection caps, unrelated protocols and stricter limits. A disabled policy with stored overrides or a policy awaiting network review must first be reviewed manually. Network and transport suggestions require an active firewall. Blocking ping removes the echo suggestion. A confirmed change persists until another reviewed change replaces it.

The root-only `GET /api/server/sec/flood` adds a `traffic` report with the UTC sample time in epoch seconds, sample count, protocol signals and eligible proposals. To preview, send `PUT /api/server/sec/flood` with `expectedRevision`, the exact proposed `policy`, `adapt` set to the proposal name and `dryRun: true`. Applying uses the same body without `dryRun`. Both calls require an interactive root session. Under the firewall lock, the API recalculates the scoped proposal and rejects a mismatch. A normal manual policy save remains available independently.

Ops Assistant uses separate grants. `flood-check` reads the effective configuration and reports available aggregate rates and baselines. Automatic mode schedules this read. `adapt-echo`, `adapt-transport` and `adapt-web` each require their own grant and an interactive request, including in automatic mode. A delegated operation uses the same policy and confirmation window. No model supplies addresses or limits.

After confirmation or expiry, verify the result and acknowledge it in History. An acknowledgement never confirms connectivity. History can offer a reviewed reversal only while the saved policy still matches the exact forward change. Restoring it requires another confirmation from the initiating xWHM session.
