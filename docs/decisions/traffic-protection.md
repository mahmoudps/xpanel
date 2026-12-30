# Traffic protection

The operator selects manual or adaptive protection on the xWHM Flood Protection page. The saved policy is independent of the firewall's default accept or drop setting. The existing firewall compiler and nginx WAF consume the same effective policy. Disabled protection introduces no limits of its own. Existing WAF rules, SSH bans and ICMP policy remain in effect.

## How traffic changes enforcement

- **L3** meters IPv4 and IPv6 echo requests by source. An existing ping block takes precedence. The meter leaves packet-too-big, unreachable, neighbor discovery and other control messages alone.
- **L4** counts tracked TCP connections and meters new SYNs for hosting services. The ports are 21, 25, 53, 80, 443, 465, 587, 993, 995, 2078 and 2080, excluding the current or transitioning SSH and panel ports. Existing TCP sessions stay open. The UDP meter covers traffic to ports 53 and 443 in the original direction, including packets from a tracked flow.
- **Adaptive response** uses a separate expiring set for each source family and class (echo, new TCP, UDP). Crossing a rate limit drops the excess and puts that source in a 20-second quiet period for that class only. Hits during that period do not extend it. Afterward the source can send again within its replenished bucket. The rate meter expires after 60 seconds of inactivity. Simultaneous TCP counts follow conntrack lifetimes. Sets hold at most 65536 entries each. A new firewall generation starts with empty meters. There is no permanent address list.
- **L7** uses the nginx request and connection limits on hosted sites, keyed per site and client address. Adaptive mode delays excess requests in a bounded queue. After the burst allowance is exhausted nginx rejects further requests. A zero burst leaves no queue. The WAF and traffic policy use the lower of their configured request rates and burst sizes. A site or upstream service can have its own additional limits. Panel listeners are outside the site rules.

## Levels

`level` is `light`, `balanced` (the default) or `strict`. It fills every limit that has no value of its own; an explicit value always wins. Beside the limits for one address, `networkConnectionsPerSecond` holds new connections of a whole network (`/24`, `/48`), so an attack that spreads over the addresses of one network meets a limit too. `signInPerMinute` holds the sign-in pages of the hosted sites.

An address over a limit is held off for `quietSeconds`; one that keeps on after that is refused at every port for `blockMinutes`. *Blocked* lists it with the limit it broke, and it can be let in at once. Trusted addresses, Cloudflare's networks where a website is connected to it, and loopback meet no limit.

## Attack mode

Attack mode is the `strict` level for a time the administrator chooses, with an end that the agent keeps itself. The saved policy does not change, so nothing has to be put back. With **Check browsers**, a visitor without a valid pass gets a page of the server that asks the browser for a number whose hash begins with a given pattern: about 33000 tries, a second on a phone. The pass is a signed cookie for that address and browser, good for 12 hours. The answer is `503` with `Retry-After: 30`, so a search engine comes back instead of dropping the page. Certificates' challenge paths and the websites chosen as open skip the check.

## Applying an existing policy after an upgrade

A stored policy without `networkReviewed` retains its existing web connection cap. Saved packet limits remain visible for review and have no effect on host traffic. Inspect `effective` for the actual policy. A preview computes the proposed limits without persisting approval. Saving an enabled policy through the revision-checked route starts the normal confirmation window. Recovery restores the previous review state as well as its limits.

## Recovering interrupted changes

The API records recovery before saving either rules or traffic limits. When the same session replaces its unconfirmed rules, an interruption can leave either revision on disk. Recovery recognizes both and restores the last confirmed settings. A verified replacement drops the temporary reference. A different, independently written revision is preserved.

## Operating the controls

Review the configured limits before applying. Manual rate limits drop the excess without starting the 20-second adaptive block. A firewall ping block still overrides the echo limit. Empty fields use the displayed defaults only in adaptive mode. Explicit values take precedence. Rates and concurrent counts are 1 to 100000. Bursts are 0 to 100000. A zero TCP burst uses one packet of capacity. A zero HTTP burst omits the nginx burst argument. Manual limits drop excess packets without adding a quiet period. Check DNS clients, connection pooling and shared addresses before enabling these controls. A lower rate paired with a large HTTP queue can cause long delays.

Use a separate management connection to check the host, a hosted site and the expected services before confirming. The change shares the firewall confirmation window. Without confirmation the previous policy is restored. A failed host check or an unverified recovery requires investigation. Read back the policy and verify the host before retrying.

Dynamic meters run locally. They require a kernel with nftables dynamic sets, conntrack counting and rate limiting. The host checks a generation before applying it. These controls do not establish upstream DDoS protection. See the [nftables manual](https://manpages.debian.org/trixie/nftables/nft.8.en.html), [nginx request limiting](https://nginx.org/en/docs/http/ngx_http_limit_req_module.html) and [nginx connection limiting](https://nginx.org/en/docs/http/ngx_http_limit_conn_module.html).
