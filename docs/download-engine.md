# Download engine (0.3.0)

Large files can split across parallel HTTP Range connections. Smaller files, servers without byte ranges, and legacy single-stream partials stay on one connection.

| Behavior | What it does |
| --- | --- |
| **Multi-segment** | Parallel `Range` GETs into one `.part` when the file is at or above **Min size** and preflight proves Range with 206 (including a non-zero offset). HEAD `Accept-Ranges` alone is not enough |
| **GET-first start** | Browser captures, URLs that look signed (any query string, embedded credentials, or a long opaque path segment), and URLs whose probe redirects or is refused get no further probe. The first request is the GET that downloads the file. If that response is large enough, one sibling `Range` request tests for range support. A matching 206 upgrades to multi-segment and both open responses are kept. A quick transient failure is retried (up to 3 times for the first GET, once for the sibling). Anything else continues on the first response |
| **Probes** | HEAD and `Range` probes never follow redirects, and Pause or Cancel interrupts them. When a probe is redirected, the download continues from its `Location`, so a one-time redirector is asked only once. A `Content-Range` total from a 206 wins over a disagreeing HEAD `Content-Length` |
| **Connection health** | In a multi-segment transfer, a connection that stalls (1.5 s without body bytes, 2 s without headers) or runs 8x slower than its peers is replaced, but only while peers are making progress. The old response stays open until its replacement is served. If the host refuses the replacement with 401, 403, 404, or 410, the old response carries on and no more connections are replaced. Idle connections take a share of the segment expected to finish last, sized by each side's speed. Speed is measured from the first body byte. Off while a speed limit is set |
| **Per-request throttling** | When a response starts fast and then collapses, the engine tries one fresh request. If the speed comes back, later requests are sized to that burst |
| **Connection caps** | A segment connection that gets 403, gets 429 or a 5xx twice, or is dropped twice in a row while another segment keeps receiving data hands its work to the others, and splitting stops. One such worker tries again after a cooldown (1 s after drops, 4 s after refusals, growing after a failure), so parallelism comes back after a brief outage |
| **Spent quota** | When a segment request gets 401, 403, 404, or 410 and an open response still carries those bytes, that response finishes them. It waits for that answer across transient failures, and fills segments whose worker is queued for a connection or got no answer within 3 s |
| **Redirects** | Multi-segment transfers follow a redirect once and share the target; on resume one request finds the target for all. When a target that worked starts answering 401, 403, 404, or 410, the engine asks the original URL for a fresh one, however soon that happens, retrying transient failures. A redirector that rejects `Range` with 400 is asked again without it. Once any hop used HTTPS, a redirect to HTTP is refused. Each connection counts against the per-host limit of the host it is talking to |
| **Identity** | Any change of ETag (weak or strong) or `Last-Modified` between responses, including on resume and after a redirect refresh, stops the transfer. Every segment request carries `If-Range`. Progress the `.part` file no longer holds, including holes inside it on Linux and macOS, is downloaded again |
| **Filenames** | A name from `Content-Disposition` is reserved under the engine lock and its `.part` is created exclusively. A download that loses that race keeps its own name |
| **Range resume** | Single-stream jobs append from the existing `.part` length |
| **Map resume** | Multi jobs persist a segment map in `state.json` and resume each segment from `start + written`. After a map exists, file length is **not** treated as downloaded bytes (preallocate would look “complete”) |
| **Global speed limit** | One process-wide budget shared by every body reader (single-stream and segments). `0` = unlimited |
| **Fsync on pause** | Flush `.part` to disk when pausing (safer on power loss) |
| **Reconnect** | Transient network/TLS drops, stalls, short bodies, and retryable HTTP errors (408, 421, 429, 5xx) retry the same pinned URL (per segment for multi; up to 12 times, 200 ms–8 s). A weak link keeps the offset and continues. Range is attempted even when the server did not advertise `Accept-Ranges`; a 200 to that Range keeps the partial. A shorter 206 is a prefix, not a failed segment; a single stream requests the next slice (16 KiB or more) without backoff. `bytes a-b/*` slices continue until a 416 or the known size. A 416 retries the same offset before a from-zero restart, and that new partial gets the same 416 budget. A pause does not delete the partial. |
| **Redirect retries** | Once a redirect was followed, a transient failure at its target, including a dropped connection, is retried at that target. This covers the first GET, single-stream reconnects, and the request that resolves the route on a multi-segment resume, and a refresh of an expired target. That request also resolves hops after a redirected probe. If it gets no answer within 2 s and a connection is spare, the same hop is asked a second time and the first 206 wins. The retry without `Range` after a 400 applies on every hop |
| **Size checks** | A size corrected over a wrong HEAD `Content-Length` survives pause, resume, and retry: when HEAD disagrees with the stored size, a `Content-Range` total decides. Every segment's `Content-Range` total must match the segment map. A complete 206 slice shorter than the rest of the file is continued, also when it is tiny or chunked |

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
