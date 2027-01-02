# Download engine (0.3.0)

Large files can split across parallel HTTP Range connections. Smaller files, servers without byte ranges, and legacy single-stream partials stay on one connection.

| Behavior | What it does |
| --- | --- |
| **Multi-segment** | Parallel `Range` GETs into one `.part` when the file is at or above **Min size** and preflight proves Range with 206 (including a non-zero offset). HEAD `Accept-Ranges` alone is not enough |
| **GET-first start** | Browser captures, URLs that look signed (any query string, embedded credentials, or a long opaque path segment), and URLs whose probe redirects or is refused get no further probe. The first request is the GET that downloads the file. If that response is large enough, one sibling `Range` request tests for range support. A matching 206 upgrades to multi-segment and both open responses are kept. A quick transient failure is retried (up to 3 times for the first GET, once for the sibling). Anything else continues on the first response |
| **Probes** | HEAD and `Range` probes never follow redirects, and Pause or Cancel interrupts them. When a probe is redirected, the download continues from its `Location`, so a one-time redirector is asked only once. A `Content-Range` total from a 206 wins over a disagreeing HEAD `Content-Length` |
| **Connection health** | In a multi-segment transfer, a connection that stalls (1.5 s without body bytes, 2 s without headers) or runs 8x slower than its peers is replaced, but only while peers are making progress. The old response stays open until its replacement has a definite answer, under the [open body hold](#open-body-hold) rules. If the host refuses the replacement with 401, 403, 404, or 410, the old response carries on and no more connections are replaced. Idle connections take a share of the segment expected to finish last, sized by each side's speed. Speed is measured from the first body byte. Off while a speed limit is set |
| **Per-request throttling** | When a response starts fast and then collapses, the engine tries one fresh request. If the speed comes back, later requests are sized to that burst |
| **Connection caps** | A segment connection that gets 403, gets 429 or a 5xx twice, or is dropped twice in a row while another segment keeps receiving data hands its work to the others, and splitting stops. When an open response carries that work, the [open body hold](#open-body-hold) rules apply. One such worker tries again after a cooldown (1 s after drops, 4 s after refusals, growing after a failure), so parallelism comes back after a brief outage |
| **Spent quota** | When a segment request gets 401, 403, 404, or 410 and an open response still carries those bytes, that response finishes them. It stays open until that answer arrives, across any number of transient failures, and fills segments nobody is asking for or that got no answer within 3 s, in [file order](#order-of-takeover) |
| **Redirects** | Multi-segment transfers follow a redirect once and share the target; on resume one request finds the target for all. When a target that worked starts answering 401, 403, 404, or 410, the engine asks the original URL for a fresh one, however soon that happens, retrying transient failures. A redirector that rejects `Range` with 400 is asked again without it. Once any hop used HTTPS, a redirect to HTTP is refused. Each connection counts against the per-host limit of the host it is talking to |
| **Identity** | Any change of ETag (weak or strong) or `Last-Modified` between responses, including on resume and after a redirect refresh, stops the transfer. Every segment request carries `If-Range`. Progress the `.part` file no longer holds, including holes inside it on Linux and macOS, is downloaded again |
| **Filenames** | A name from `Content-Disposition` is reserved under the engine lock and its `.part` is created exclusively. A download that loses that race keeps its own name |
| **Range resume** | Single-stream jobs append from the existing `.part` length |
| **Map resume** | Multi jobs persist a segment map in `state.json` and resume each segment from `start + written`. After a map exists, file length is **not** treated as downloaded bytes (preallocate would look “complete”) |
| **Global speed limit** | One process-wide budget shared by every body reader (single-stream and segments). `0` = unlimited |
| **Fsync on pause** | Flush `.part` to disk when pausing (safer on power loss) |
| **Reconnect** | Transient network/TLS drops, stalls, short bodies, and retryable HTTP errors (408, 421, 429, 5xx) retry the same pinned URL, except as **Redirect retries** describes (per segment for multi; up to 12 times, 200 ms–8 s). A weak link keeps the offset and continues. Range is attempted even when the server did not advertise `Accept-Ranges`; a 200 to that Range keeps the partial. A shorter 206 is a prefix, not a failed segment; a single stream requests the next slice (16 KiB or more) without backoff. `bytes a-b/*` slices continue until a 416 or the known size. A 416 retries the same offset before a from-zero restart, and that new partial gets the same 416 budget. A pause does not delete the partial. |
| **Redirect retries** | Once a redirect was followed, a transient failure at its target is retried at that target, under the [retry target](#retry-target) rules. This covers the first GET, the sibling `Range` request, single-stream reconnects, a refresh of an expired target, and the request that resolves the route on a multi-segment resume. That request also resolves hops after a redirected probe and gets a [second request](#second-request-on-resume) when it stalls. The retry without `Range` after a 400 applies on every hop |
| **Size checks** | A size corrected over a wrong HEAD `Content-Length` survives pause, resume, and retry: when HEAD disagrees with the stored size, a `Content-Range` check decides under the [size correction](#size-correction) rules. Every segment's `Content-Range` total must match the segment map. A complete 206 slice shorter than the rest of the file is continued, also when it is tiny or chunked |

## Invariants

Each rule below holds on every path through the engine. The behavior table above follows from them.

### Retry target

A retry goes to the furthest redirect target this attempt reached. The redirector before it is asked again only to find out whether it is reusable, and only another redirect proves that it is.

- A retryable HTTP status (408, 421, 429, 5xx) is always retried at the target.
- After 2 connection failures in a row before the target's headers (dropped, refused, or timed out), the next attempt asks the original URL once and waits up to 8 s. A redirect replaces the target. Any other definite answer marks the original URL single-use for the rest of the attempt, and that same attempt continues at the target. A transient failure of the original URL also continues at the target. One attempt asks the original URL again at most 8 times.
- A target kept after a transient failure that answers 401, 403, 404, or 410 before serving anything asks the original URL once in the same way. Without a new redirect, the target's refusal stands.
- One policy decides this for the first GET, the sibling `Range` request, single-stream reconnects, route resolution on resume, and the refresh of an expired target. A refreshed target that is still failing after 4 retries is kept for the attempts that follow. Once a target has served a response, these rules no longer send retries back to the original URL.
- Every answer counts as what it is. When neither of two overlapping requests brings a 206 and the second reached a target the first did not, the second one's result and target are used. When the second gets a transient failure on the same hop, the first has 2 s more to answer before that failure is used. A retryable status on the retry without `Range` is reported as that status.

### Second request on resume

The request that resolves the route for all workers gets a second request alongside it after 2 s without headers, whether or not the connection budget is full. With no connection spare, the second request uses one extra permit per host outside the budget; if another job on that host holds that permit, no second request is sent. Whichever request wins keeps the budgeted permit, so the extra one is free again once the race ends. Time spent queued for a connection does not count.

### Size correction

A HEAD `Content-Length` replaces a stored size only after the `Content-Range` check gave a definite answer: a different total, or a non-retryable response without one. Pause, Cancel, 408, 421, 429, 5xx, a dropped connection, and a timeout are not answers. The check is retried up to 2 times after a transient failure, except after a timeout or a `Retry-After` over 2 s. If it stays unanswered, a resume keeps the stored size and a download with no bytes on disk fails with a retryable error. With no bytes on disk and an unchanged ETag and Last-Modified, a confirmed total also replaces a size stored by an earlier attempt.

### Browser cookies

For a download whose request headers the extension observed, the `Cookie` header Chromium sent on that exact request is the one the engine sends. An absent header means no cookies. Nothing is added from other requests or from the cookie jar, in normal and incognito windows alike, and nothing Chromium sent is removed for a hop Chromium itself followed. `Strict` cookies are removed only after a cross-site redirect that Chromium did not follow. When the headers were not observed, cookies come from the download's own cookie jar under SameSite rules, and a download started in a subframe is cross-site unless both its initiator and its top-level page are same-site.

- Requests are recorded per request id for 60 s and matched by exact URL. When several match, the newest one that ended at that URL wins, preferring one whose response looked like a download. If the download replays a session URL from an earlier request, that request's hops for the same URL are used.
- Each origin carries one `Cookie` header. When hops on the same origin carried different ones, the last non-empty one is used.
- A cookie the jar can't match by name and value counts as `Strict`. Hops Chromium followed are recognized by origin.
- Chromium hides the headers of `<a download>` requests, so those use the jar.

### Open body hold

An open response is never closed while the request meant to replace it has no definite answer. A definite answer is an accepted 206 or a non-retryable refusal. This covers both a response that finished its own segment and still carries later ones, and a response the supervisor set aside to replace.

- 408, 421, 429, 5xx, `Retry-After`, dropped connections, backoff, waiting for a route, and a redirect refresh leave the request unanswered. So does a worker that retires: its segment stays unanswered.
- Every request for a segment counts, including a reconnect after a dropped body and the request for the rest of a shorter 206.
- A segment that nobody is asking for, because its worker retired, is queued for a connection, or was never assigned, is filled from the open response when that response reaches it. Until then another free worker may ask for it.
- After 3 s without an answer the open response takes the segment over, whatever its worker is waiting on. A set-aside response gives its replacement 5 s in total, longer on slow hosts and at most 30 s, and then carries on itself. It carries on at once when the next backoff would pass that limit.
- When retries run out, the open response fills the segment. A set-aside response also carries on when its worker would retire. A response that carried on without an answer is not replaced again, and per-request sizing stops.
- 401, 403, 404, and 410 hand the segment to the open response and stop further replacement. A host that caps connections with 403 at exactly the number in use looks the same, so that transfer finishes on its open responses. Other non-retryable answers fail the transfer.

### Order of takeover

An open response reads forward only. It never moves past a segment whose request is unanswered. One check decides this for every kind of takeover: the earliest segment ahead that is either free to take or unanswered settles what happens next. Only segments with an accepted response are passed over, so a later failure of such a segment is handled without this response.

## Settings → Download Engine

| Setting | Default | Clamp |
| --- | --- | --- |
| Max segments | 8 | 1–16 per job |
| Min size (MiB) | 5 | 1–1024; below this, single connection |
| Total connections | 32 | 1–256 process-wide body connections |
| Per-host connections | 8 | 1–64; cannot exceed total |
| Speed limit (KiB/s) | 0 | Shared; 0 = unlimited |

If **Max concurrent × Max segments** exceeds **Total connections**, extra segments wait on the budget — that is expected, not an error. Jobs that already have a segment map keep using that map until they finish or you Restart, with at most **Max segments** connections. The engine picks multi-connection when the file is large enough and the server supports ranges.

The engine persists `segment_map.written` only after fsync on pause, cancel, error, complete, or start identity. Live progress ticks do not write that field. Quit sends Drain, which pauses in-flight jobs and waits up to 2 seconds for them to leave `active` before flushing `state.json`. Max concurrent occupancy is reserved when a job becomes Starting.

> **Do not downgrade mid multi download.** A 0.3.0 multi job writes `transfer_format_version = 1` and a segment map. Older builds ignore those fields and can mis-resume a preallocated `.part` (holes treated as real bytes). Finish or Restart multi jobs on 0.3.0 before installing an older release.

## Benchmarks

`scripts/engine-bench/` runs real downloads through the engine against a local server that emulates per-connection caps, stalls, throttling, expiring redirects, and one-time links. Every completed file is checked with SHA-256.

```bash
before=$(scripts/engine-bench/run.sh build ../RusticDL-before)
after=$(scripts/engine-bench/run.sh build .)
scripts/engine-bench/run.sh compare "$before" "$after"
```

`build` uses a new private temporary directory unless given a new or empty directory you own with mode 0700.
