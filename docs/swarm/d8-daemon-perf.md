# Division 8: runefind performance and recovery

Stage 1 design against `0c7f033`. All five audits are included. No production changes, service restarts or account mutations are part of this handoff. Paths below are relative to `crates/`. Measurements are diagnostics, not guarantees about the proposed Rust implementation.

## Ship order and ownership

1. `runefind/src/{main,lib,api}.rs`: establish single ownership, credential scope and bounded background work. Then migrate `db.rs` and fix the read path.
2. `db.rs`, `sync.rs`, new `ws.rs`: ship the progress outbox **before** enabling live writes. Connect app invalidation in the same release.
3. `proxy.rs`, new `mkv.rs`: fix HTTP semantics first, then validated extent splicing and bounded warming. Reuse the same authenticated transfer code for downloads.
4. New `downloads.rs`, `proxy.rs`, core and player: ship job recovery, season batches and the external track map together.
5. New `artwork.rs`, app layout and image cache: ship exact sizing and deduplication before background prefetch. This can run in parallel after step 1.

### Common contract

- **One writer per data directory.** Auditors saw a manual daemon holding TCP 7878 while the service repeatedly restarted. Today `main.rs` starts sync and unlinks the Unix socket before TCP bind. Acquire an exclusive process-lifetime lock in the data directory, bind TCP, then initialize `AppState`. Probe an existing Unix socket; refuse a live listener, remove only a confirmed stale socket owned by this user, and bind before starting workers. On shutdown stop accepting work, cancel and join workers, unlink only our socket, release lock last. A losing process must never migrate, recover jobs, run GC or disturb the winner. Verify current port ownership before deployment; never kill a recorded PID blindly.
- **One account per store.** Bind catalog, outbox, downloads and caches to server identity and resolved user ID. Persist the last verified binding for offline boot. On first upgrade verify ownership before replaying legacy rows; quarantine ambiguous data. `update_config` currently saves settings without replacing the client or cached user. For connection changes serialize the transition, stop old workers, bump an epoch, reset client/user and restart only against the matching store. Reject mismatched accounts until a separate store is selected. Reject late writes from prior epochs. Mask credentials on config reads, preserve masked values on writes, and never persist or log authenticated URLs, headers or raw transport errors.
- **One commit before notification.** SQLite owns catalog and job state. A network response is a candidate, not permission to overwrite newer state. Make item columns, JSON, search index and applicable outbox mutation atomic. Use a monotonic DB revision per change, not wall time, to order local writes. Send SSE only after commit, outside locks. No DB mutex across network, file I/O or an async wait. Run blocking DB work off runtime workers; measure lock wait and hold times separately.
- **Bound work.** One full-sync coordinator coalesces startup, periodic, reconnect and `POST /sync` requests. Keep the current 60-second fallback initially; it is a delay *after* sync, not a freshness guarantee. Manual callers join the active pass. Live patches never wait behind the full network scan. Limit bulk downloads to two jobs, speculative media requests to two, artwork fetches to six (at most three speculative). Give foreground seeks and live updates priority. Cancel stale speculation on playback or account change.
- `AppState` owns the coordinator, epoch, worker handles, stream client/cache, dispatcher and artwork runtime. Replace the struct literal in `runefind/tests/api_tests.rs` with a shared isolated constructor accepting directories, DB and fake upstream. Keep existing routes and event envelopes. Default any new serialized config/model fields so old files still load.

## 1. SQLite: shrink work under the mutex

On a 1,167-item in-memory catalog copy, the SQL specialist measured median full FTS refresh **1,700 → 240 ms** and `next_up` **9.2 → 0.26 ms** with identical four results. These were Python/SQLite experiments with zero downloads, not Rust endpoint timings. The largest detail response had 176 episodes and about 901 KB of JSON. Include decoding and response serialization in endpoint benchmarks.

### Replace `hydrate_item`

Use a single `query_items(sql, params)` row decoder and cached statements. Qualify every item column, including dynamic sort clauses (fixed allowlist only). Base projection:

```sql
SELECT i.payload_json, d.status, d.local_path, d.streams_json
FROM items AS i LEFT JOIN downloads AS d ON d.item_id = i.id
```

Add `streams_json` in the migration below first. `downloads.item_id` is already unique. Always overwrite `offline_status` and `offline_path`, including with NULL; expose a playable path and frozen stream list only for a completed job. Strip these overlays **before** persisting JSON, including in `update_local_progress`. Never write the offline stream snapshot back into the server catalog. Propagate SQL errors; log corrupt payload IDs without dumping payloads.

| Read | Change and query-count invariant |
|---|---|
| `home_payload` | Three joined rails (16 resume, 16 next, 20 recent), then existing queue, libraries and sync meta. Hero reuses the first available rail item. Six statements regardless of rail length. |
| `library_items` | One joined list; preserve YouTube Episode/Video vs Movie/Series, filters and sort. Add `i.id` tiebreaker. |
| `get_item`, `item_detail` | Joined point lookup, season and episode lists, similar list as applicable. No per-episode loads. Keep next-to-play selection in memory. |
| `search`, `items_by_person`, `items_by_studio`, `find_similar` | Join in the initial select. Preserve empty-search fallback to recent. |
| `room_night_filter` | Push type, `i.played=0` and `(?1 IS NULL OR i.runtime_secs<=0 OR i.runtime_secs<=?1)` into SQL, binding seconds. Keep precise anime and excluded-ID checks in Rust. |

Replace the three correlated lookups per episode with one candidate per active series:

```sql
WITH active AS MATERIALIZED (
  SELECT series_id, MAX(COALESCE(last_played_date,'')) AS last_at
  FROM items WHERE item_type='Episode' AND series_id IS NOT NULL
  GROUP BY series_id HAVING MAX(played=1 OR position_secs>10.0)=1
), cand AS (
  SELECT a.last_at, a.series_id,
    (SELECT e.id FROM items e
     WHERE e.series_id=a.series_id AND e.item_type='Episode' AND e.played=0
     ORDER BY COALESCE(e.season_number,1), COALESCE(e.episode_number,0), e.id
     LIMIT 1) AS id
  FROM active a
)
SELECT i.payload_json, d.status, d.local_path, d.streams_json
FROM cand c JOIN items i ON i.id=c.id LEFT JOIN downloads d ON d.item_id=i.id
WHERE i.position_secs<=10.0
ORDER BY c.last_at DESC, c.series_id LIMIT ?1;
```

Keep the final position predicate outside the candidate selection. An in-progress first unplayed episode belongs in resume; do not skip ahead to the next one.

### Fix FTS maintenance and ranking

`items_fts.id` is UNINDEXED. Deleting by that field once per item scans the virtual table repeatedly. In `Db::migrate`, compare counts and check `EXISTS (SELECT 1 FROM items i LEFT JOIN items_fts f ON f.rowid=i.rowid WHERE f.id IS NOT i.id)`. On mismatch rebuild under one transaction:

```sql
DELETE FROM items_fts;
INSERT INTO items_fts(rowid,id,name,original_title,series_name,people_text,studios_text,genres_text,overview)
SELECT rowid,id,name,COALESCE(original_title,''),COALESCE(series_name,''),
       people_text,studios_text,genres_text,overview FROM items;
```

Use `ON CONFLICT ... DO UPDATE ... RETURNING rowid`, then delete and insert FTS by that rowid in the same transaction. On removal capture rowid before deleting. Skip FTS for progress-only writes. Repeat the alignment check on open and after any `VACUUM` because `items.id` is a text primary key. Never assume legacy FTS rowids match.

Retain the quoted token-prefix MATCH builder. Bind `?1` to MATCH text, `?2` to trimmed ASCII-lowercase input and `?3` to the bounded limit:

```sql
SELECT i.payload_json, d.status, d.local_path, d.streams_json
FROM items_fts JOIN items i ON i.rowid=items_fts.rowid
LEFT JOIN downloads d ON d.item_id=i.id
WHERE items_fts MATCH ?1 AND i.item_type IN ('Movie','Series','Episode','Video')
ORDER BY CASE WHEN lower(i.name)=?2 OR lower(i.original_title)=?2 THEN 0
              WHEN instr(lower(i.name),?2)=1 THEN 1
              WHEN instr(' '||lower(i.name),' '||?2)>0 THEN 2 ELSE 3 END,
         CASE WHEN i.item_type IN ('Movie','Series') THEN 0 ELSE 1 END,
         bm25(items_fts,0.0,10.0,8.0,4.0,3.0,2.0,2.0,0.5) ASC,
         i.name COLLATE NOCASE, i.id LIMIT ?3;
```

An exact episode can beat an overview-only movie. Diacritics still match via FTS but may miss the ASCII title boost. Verify “angel”, “evangelion”, person names and hyphenated titles. Keep WAL and existing type, library/type, series/season/episode, resume and created indexes. Six trial indexes saved at most ~0.03 ms outside `next_up` on this copy. Recheck plans on a 100k fixture before adding any. WAL alone cannot bypass `Mutex<Db>`; if lock wait still dominates, separate a bounded read connection from the sole writer and read multi-list responses in one snapshot.

## 2. Live sync and durable watch state

### Protocol and latency boundary

The target Jellyfin 12.0.0 rejected lowercase `?api_key=` on the socket (403). Use `ws`/`wss` with the configured base path plus `/socket`, the existing `MediaBrowser` Authorization header including stable DeviceId and token, and no token in the URL. Add a TLS-enabled `tokio-tungstenite` workspace dependency. Never downgrade TLS or forward auth across origins.

| Credential / message | Action |
|---|---|
| Existing server API key | Subscribe with `{"MessageType":"SessionsStart","Data":"0,1000"}`. Filter complete `Sessions` snapshots by resolved user, exclude this device, ignore unknown users. Do not rely on user-scoped pushes. |
| Optional `jellyfin_user_token` | Verify it resolves to the configured user before subscribing. Enables `UserDataChanged` and `LibraryChanged`. Use a separate credential scope from admin calls. Expose capability and last successful contact in health, never the token. |
| `ForceKeepAlive` | Honor server interval (observed 60 s); send `{"MessageType":"KeepAlive"}` every 15 s or sooner for shorter intervals, respond to ping, reconnect after 40 s silence or earlier negotiated expiry. |
| Disconnect / auth failure | One supervisor, capped jittered 1–30 s reconnect, 60 s on 401/403, immediate wake on credential change. Resubscribe, reconcile recent 50 and tracked IDs, request one background repair scan. |

**Target p95 <1 s from usable socket frame to app refresh**, measured separately at receive, commit, SSE, refetch and paint. The scratch fake-server test measured 8–13 ms to the event channel only. [UserDataChangeNotifier](https://github.com/jellyfin/jellyfin/blob/v12.0/Emby.Server.Implementations/EntryPoints/UserDataChangeNotifier.cs) skips continuous playback and batches other changes for 500 ms. [LibraryChangedNotifier](https://github.com/jellyfin/jellyfin/blob/v12.0/Emby.Server.Implementations/EntryPoints/LibraryChangedNotifier.cs) uses [a 30-second default](https://github.com/jellyfin/jellyfin/blob/v12.0/MediaBrowser.Model/Configuration/ServerConfiguration.cs). Sonarr/Radarr import, Jellyfin scan and push delay are outside the daemon. For a tighter import target, separately authorize server configuration changes or an authenticated post-scan invalidation carrying resolved IDs. No subsecond import guarantee with the current setup.

### `ws.rs` → `db.rs` → `/events`

1. Keep the socket reader independent of REST. Diff by session/item; convert ticks with 10,000,000 ticks/s. Coalesce duplicate positions, preserve seeks backwards, prioritize start/stop. On disappearance or item switch re-read the previous item immediately and after 750 ms for server completion rules. Discard the delayed read if playback restarted. Never infer stop from a broken connection.
2. Normalize GUIDs. Filter `UserDataChanged` by user and apply only present fields. Deduplicate added/updated/removed IDs from `LibraryChanged`; fetch changed IDs in bounded batches with user data and map ancestors to library IDs before writing. An incomplete DTO must not erase stream metadata. Confirm ambiguous removals by scoped lookup. Delete catalog and FTS together, retaining completed offline items as offline-only snapshots and preserving pending writes. On overflow mark dirty and schedule repair instead of dropping changes silently.
3. Capture a start revision before every scan or targeted REST read. Under the writer lock skip/requeue newer item revisions, including deletion tombstones. Preserve pending progress on metadata refresh. On a **complete, successfully paginated** library scan prune missing membership only for rows no newer than scan start. Never prune on partial fetch, auth error or a failed page. Retire tombstones only after older readers cannot commit. One observed sequential full fetch took 75 s; never call it per frame.
4. Publish `item.updated` with `{ids,removed,library_ids,revision}`; retain `sync.updated` for full passes. In `api.rs::events_sse` convert broadcast lag to `sync.invalidated` instead of dropping errors. `runefin-app/src/client.rs::sse_loop` currently ignores item updates. Coalesce for ~50 ms, refetch Home and affected active library/detail/search, invalidate changed artwork, and refresh on reconnect/lag. Discard out-of-order app responses via request generation. Keep playback commands separate.

### Progress outbox, not best-effort replay

Version migrations in `Db::migrate` inside a transaction, inspecting existing columns first. Add `items.change_rev INTEGER NOT NULL DEFAULT 0`, a `meta` write counter, deletion tombstones keyed by ID and revision, and `pending_progress(rev, observed_ms, synced_ms)` alongside existing fields. Backfill legacy timestamps from `updated_at`; keep uncertain rows pending. Reuse the global revision for each new intent so delete/reinsert cannot reuse an in-flight revision.

- `api.rs::post_playback_progress` and explicit played/unplayed actions call `record_progress` once. Reject invalid/nonfinite values and loading placeholders. In the player, do not replace missing `time-pos` with zero. In one transaction compute absolute position and played state, update item columns and clean JSON, and upsert pending intent with `synced_ms=NULL`. Preserve a previous completion across `played=None`; explicit unplayed resets it. Keep current local completion policy (>30 s and ≥92%) until intentionally changed. Emit completion only on transition. Return success only after durable commit.
- A worker serializes pushes per item and coalesces superseded positions. For backlog compare server `LastPlayedDate` with observed UTC time, never maximum position. If reliably newer, apply server state and clear only the matching revision. For ambiguous clock skew or conflicting equal timestamps retain the intent and flag conflict. `Sessions/Playing/*` can update now-playing, but an API-key session may have no user. Use `POST /UserItems/{id}/UserData?userId={uid}` with `PlaybackPositionTicks`, `Played`, `LastPlayedDate`; verify returned state and unrelated fields on a disposable account before rollout. Do not blindly repeat play-count side effects.
- Acknowledge `UPDATE pending_progress SET synced_ms=? WHERE item_id=? AND rev=?`; bump item change revision on acknowledgement. An older response cannot clear newer progress. Overlay unacknowledged rows on **all** inbound paths, including socket, and retain acknowledged state until a subsequent authoritative read confirms it or a demonstrably newer remote change wins. Retry transport failures with bounded backoff. Pending rows survive shutdown and missing credentials. Track reachability separately from `jellyfin.is_some()`.

## 3. HTTP correctness and time to first frame

`proxy.rs` currently checks whether the entire requested range fits the head. mpv asks for `bytes=N-`, so the cached prefix almost never qualifies. On the 9.7 GB anime fixture mpv requested offsets `0`, `28524208`, `9718518415` (Cues), `28524643` (first cluster), then `683178802` when resuming at 600 s. Increasing only the current 512 KiB tail misses these Cues.

### One range policy for offline, warm and upstream

Register explicit HEAD on `/proxy/stream/{id}`. Select verified completed file, matching cache generation, then upstream. No user lookup for byte requests. Share a header-authenticated streaming client in `runefin-core/src/jellyfin.rs` with identity encoding, 10 s connect and 30 s idle-read timeout, no whole-film deadline. Strip URLs from failures. Do not expose Jellyfin auth to mpv.

| Input for length L | Response |
|---|---|
| HEAD, even with Range | 200, full length and type, no body. Local stat or trusted meta first, otherwise upstream HEAD, never stream GET. |
| No Range, malformed, reversed, unknown unit, multiple ranges/headers, unsupported `If-Range` | Ignore Range completely, 200 full, no `Content-Range`. Never return only the first part. |
| `bytes=a-`, `a-b`, `-n` | Parse decimal with checked/saturating arithmetic. Resolve to half-open `[a,L)`, `[a,min(b+1,L))`, `[L.saturating_sub(n),L)`. `0-` is 206 even for the whole nonempty object. |
| Valid range on empty object, `a>=L`, `-0` | 416, `Content-Range: bytes */L`, empty body. Test before subtracting one. |

Send one `Accept-Ranges: bytes`, correct type and exact length. A 206 includes inclusive `Content-Range: bytes start-(end-1)/L`. Normalize a single range before forwarding. On a pure miss validate upstream status and headers before relaying; a server ignoring Range may supply a streamed full 200, never a mislabeled 206.

### Extents and warming

- Store v2 sparse data plus atomic JSON manifest per `(scope,item,media_source,generation)`: length, MIME, strong ETag or Last-Modified, sorted merged `[start,end)` extents. Prefer strong validators. Compare length and validator on **every** fill; observed upstream ignored bogus `If-Range`. Without a trustworthy source identity avoid cross-request stitching. Invalidate on item/source refresh. Never read holes or mutate previously published bytes. Flush data before publishing extents via unique temp + rename, at 1 MiB checkpoints. Readers pin one generation.
- Walk the requested interval in order. Stream covered bytes from disk, then fetch only the gap up to the next extent. Start a gap request with ≤4 MiB left locally to hide latency. Require 206, exact start/end/total, matching validator and bounded byte count. If upstream returns 200, changes identity or truncates, stop the fill; invalidate mismatches. Before headers retry a clean request; after headers terminate with a body error rather than concatenate versions. Backpressure through a bounded channel, cancel reads when the consumer closes. Never collect a movie with `.bytes()`.
- `mkv.rs`: parse EBML variable integers and Segment-relative SeekHead offsets with checked bounds, skipping attachments by length. Locate first Cluster, Cues and video track; respect TimestampScale and unknown-size elements. Plan head through `max(configured_head,first_cluster+8 MiB)`, Cues to EOF if ≤16 MiB else bounded Cues element, then for resume >10 s use the preceding video CuePoint from −64 KiB to +16 MiB. Merge overlaps and clamp to EOF. For MP4 locate `moov` by box lengths. On invalid parsing fall back to bounded head/tail. Stream `0-` only after validating 206, stop at planned extent. Do not wait for the whole warm job before serving playback.
- `~/.cache/runefin/prewarm`: **2 GiB aggregate, 96 MiB per item including all extents**. Reserve before writes under one accounting lock, including transient files, metadata and online subtitles. Prioritize first cluster, Cues, then resume within the reservation. Count allocated blocks for sparse files, retain charges for pinned readers until release. Evict cold unpinned generations by last access; if no space, skip warming. Reconcile at startup, remove legacy heads/tails and abandoned temps, retry GC after release. Do not count user-owned offline downloads as evictable.
- One flight per source; top two resume/next candidates after sync, hover queue of four dropping oldest. Cancel unrelated prewarms on play. At an in-flight boundary allow a short bounded wait only if cheaper than a direct fetch. No 60 s total timeout: a 36.9 MB sample took 62.7 s.

Three-run mpv null-output, software-decode diagnostics below include process start. The proposed path was simulated **in memory**, not measured in the app:

| Header / position | Current | Head + Cues splice | With resume extent |
|---|---:|---:|---:|
| 28.5 MB / start | 22–36 s | 1.2–2.7 s | n/a |
| 28.5 MB / 600 s | 27–35 s | 4.6–9.9 s | 2.0–5.0 s |
| 6.4 MB / start | 7–25 s | 1.2–1.8 s | n/a |
| 6.4 MB / 600 s | 9–10 s | 3.5–3.9 s | 1.4–2.5 s |

Repeat with cold, partial and fully warmed disk, measuring click → first presented frame as well as mpv startup. A cold click still owes the 27 MB font transfer.

## 4. Offline manager and subtitles

### Jobs

Move worker ownership out of `proxy.rs`. Extend `downloads` with `season_id`, stable `seq`, `generation`, `attempts`, `next_attempt_ms`, `source_id`, `etag`, `last_modified`, `streams_json` and optional warning. Backfill deterministic sequence and validate completed legacy paths. Store opaque server IDs as encoded path components under managed roots, never accept filesystem paths from requests.

- `POST /downloads/batch {"season_id":"…","unwatched_only":false}` selects episodes by `season_id` ordered by episode number then ID, **not** nullable season number. Insert in one transaction and return jobs. Keep single-item POST; Season expands via batch, Series returns 400 asking for a season. Stable `seq` prevents list selection jumping on progress. Add `POST /downloads/{id}/pause` and `/resume` (also retry), retain DELETE. Expose equivalent app actions and CLI commands.
- DB states `queued → downloading → completed | paused | failed | queued`. One dispatcher claims due rows conditionally and registers a stop signal and join handle per ID. Repeated enqueue returns the existing active or intact completed job. All worker updates require ID, generation and `status='downloading'`; zero rows stops the worker. Never upsert from a worker. Pause signals and joins, preserving partial bytes. DELETE marks canceling, blocks new claims, signals and joins, removes final/part/sidecars then deletes the matching row. Recover interrupted cancellation before dispatch. Emit existing download events after commits.
- Startup requeues interrupted downloads after checking partials, completes verified pending renames, and marks missing completed files for repair. Snapshot actual media source and streams on claim. Resume from durable part length, compare up to 4 MiB overlap **before** appending. Require matching source, total, validator and `Content-Range`; on mismatch or absent validator start fresh. A 200 starts at zero. A 416 finishes only with independently verified full length and matching identity, otherwise restart. Race each read with cancellation and idle timeout. Verify final length, sync file, atomically rename, sync parent and commit completed. Use generation-specific staging to prevent stale publication.
- Retry disconnects and stalls at 2–60 s jittered backoff, wake on connectivity recovery. Respect `Retry-After`; cap 408/429/5xx at eight consecutive no-progress attempts. Fail auth, missing source and disk-full visibly without busy-looping. Redact errors before persistence. Offline playback must not block on `/segments` or server resolution.

### One subtitle route and one track map

Use **`GET /proxy/subtitle/{item_id}/{index}`** everywhere. Check the selected source's stream snapshot for an external Subtitle with that exact Jellyfin index. Reject embedded/unknown with 404. Derive format from codec (`subrip→srt`, `ass`, `ssa`, `webvtt→vtt`), not caller input. Fetch `/Videos/{item}/{source}/Subtitles/{index}/Stream.{ext}` with header auth. Do not assume source equals item for alternate versions.

Serve verified offline sidecar, then online cache (1 h freshness, stale only for the same source on transient error), then bounded single-flight upstream. Cap each at 16 MiB, preserve ASS text/style, write atomically. Persist offline sidecars under `offline/subs/{item}/{generation}/`; a permanent missing sub records a warning without discarding the video. Retry transient failures separately. Delete sidecars with the job.

`runefin-player/src/lib.rs`: add external descriptors to `LoadRequest`. On `FILE_LOADED`, map embedded tracks from actual `track-list`, then `sub-add` external URLs and capture each newly assigned mpv ID. Do not block first video frame on every external fetch. Apply selected tracks once mapped. Keep bidirectional maps per load, clearing on switch. In app `state.rs`, `overlays.rs`, `views/player.rs` replace ordinal arithmetic and reverse-map reports to Jellyfin indexes. A failed add must not shift other mappings. Verify CLI `set_sub` semantics before changing it. The audit found 410 items with external subs and 255 mixed; a real mixed file placed Jellyfin index 0 at mpv sid 4.

## 5. Exact artwork and first paint

Move `sync.rs::ensure_artwork` into `artwork.rs`. Keep `GET /items/{id}/artwork/{kind}?w=…` compatible, add optional `h`, validate dimensions 16–4096. Use `fillWidth`/`fillHeight` for boxes, `maxWidth` for legacy requests. Request device pixels, never promise new detail from a smaller source.

1. `runefin-core/src/jellyfin.rs`: distinguish actual upstream 404 from auth, timeout, empty body, decode or storage failure. Resolve **Backdrop → Thumb → Primary → series ID Primary**, starting at the requested kind. Logo stands alone. Probe missing tags; never send parent backdrop tags with an episode ID. Use series tag only with a distinct series ID. Request the series backdrop directly for a series-style episode hero. Advance only on 404. Exhaustion → 404, unavailable upstream → 502, local I/O → 500.
2. Key by scope, requested ID/kind, physical width and height, and a stable revision covering all ordered candidate IDs and tags. Include revision in app image keys or invalidate on change. Revalidate tagless fallbacks with a TTL. Bound old revisions and resize variants with a separate artwork LRU. Validate image bytes and serve actual MIME.
3. On miss join a shared result keyed by the exact request. The detached owner rechecks disk, acquires a permit, fetches once, writes a unique temp and renames. Remove the flight on success, error or cancellation; never hold the map lock across await. One viewer disconnect must not cancel other waiters. App `FetchArtwork` must send failure too, clear `artwork_inflight` on every outcome and retry transient failures after 30 s or missing art after 10 min. Reset on tag change.
4. In core models share `ArtworkProfile {hero,wide,poster,movie}` physical pairs and card selection logic. `runefin-app/src/main.rs` records root layout and display scale; `state.rs` debounces changes 200 ms and uses `ceil(logical × scale)` on each axis. Hold first requests until layout, render nearest loaded size during resize, request exact replacement. Share grid geometry with `views/library.rs`. Wide 264×148.5 at 1.6 → **423×238**; poster 164×246; hero content width ×400; movie grid computed width ×1.5 height. Also size peek, detail and episode art from their actual boxes.
5. `POST /artwork/profile` validates and stores changed profiles in `meta`. Wake one coalescing worker at startup from persisted catalog/profile, on profile change and after successful sync. Warm hero, visible resume and next rails, recent posters, then remaining Home and non-YouTube Movies in display order. Deduplicate and stop speculative passes after three consecutive availability failures. Serve cached images without server lookup. A first-ever layout or cold catalog cannot paint instantly. Gate warm startup on **100% local hits for available first-viewport art**, and separately measure app decode/upload and missing-source placeholders.

## Release gates

Use a loopback fake Jellyfin with controllable WS/HTTP timing, temp directories and a file-backed legacy DB. Run `cargo test -p runefind` then `./check` (workspace formatting, clippy with warnings denied, tests). No tests should depend on a live account.

| Suite | Required failure evidence |
|---|---|
| Ownership and storage | Second process leaves socket/jobs untouched. Upgrade twice, WAL verified on disk, FTS deliberately misaligned then repaired. Repeat upsert, rename and removal. Assert constant query counts with 0/1/176 episodes and populated downloads; delete after local progress clears overlays. Compare query plans and p50/p95 under a concurrent sync. |
| Sync | Fake TV play, pause, seek back, stop, duplicate frames, different user, lost socket, SSE lag, reconnect and library removal during slow sync. Prove no stale resurrection. New local intent during push, restart offline, late acknowledgement and remote-newer conflict. Measure through actual app invalidation, not just broadcast. |
| Proxy | Table-test ranges including overflow and repeated fields, HEAD no GET, byte-compare head/gap/tail, changed validators, wrong 206, upstream 200, stalled body and client seek. Synthetic 27 MB attachments with Cues 4 MiB from EOF. Ten duplicate hovers produce one job. Saturate cap with active readers and simulate crash before manifest rename. |
| Downloads | Duplicate season, null season number, pause/restart, cancel mid-write then re-add, resume after drop with byte comparison, 200/416, disk full, secret-free failures. Play offline with network disabled, missing external track and mixed embedded/external selection. |
| Artwork | 32 identical misses → one flight. Verify exact candidate IDs/tags and 404 order; 401/500 never fall back. Disconnect leader, retry failure, change revision, switch DPR, request 2176×640. Second warm pass must make zero upstream requests for unchanged fresh art. |

**Unproven before rollout:** real TV/phone and user-token delivery, live UserData write/read-back without unrelated mutations, alternate source handling, Rust disk-splice TTFF and rendered first paint. Validate on a disposable test user and the deployed Jellyfin version. Keep fallback polling, disable speculative work independently on regression, and preserve outbox, downloads and old-schema backup across rollback.
