# Stage 3B: Live playback and CLI verification

**Playback passed at the proxy and libmpv boundary.** Nichijou E2 retained the saved 4/2 choice, and libmpv reported nonempty text for that external subtitle as sid 4. No exposed credentials were detected. The main gaps are ambiguous resume preferences on Lovely Runner, missing UI attachment state in `status`, and latency under concurrent reads. The desktop UI itself was not exercised by this probe.

2026-12-24, `http://127.0.0.1:7878`, tetrapod. Checkout at start: `42eb026`. PID 3651530 ran `~/.local/bin/runefind`; both it and the installed CLI matched their `target/release` binaries byte for byte. No Jellyfin writes, progress reporting, key changes or service restarts were requested. Normal daemon reads can populate local caches.

## Test contract

Judge one decision against the **same file's** Jellyfin stream indexes, then verify the actual mpv selection separately. A valid saved item or series override wins. Otherwise, on resume past 10 seconds, the daemon refreshes defaults via Jellyfin GET before consulting cached inference. A valid remembered choice (including subtitle `-1`, off) takes priority over a fresh language ranking. The fallback target is original audio with full English translation when needed. These rules come from `crates/runefind/src/api.rs` (`get_track_decision`, `rebind_override`) and `crates/runefin-core/src/decider.rs` (`server_audio`, `server_subtitle`). A default alone does not establish who picked it.

## Track decisions and sidecars

GET `/tracks/{id}/decide` returned 200 on first and repeat reads for the nine rows below. Every chosen index existed and had the correct type. The first seven were the entire Continue Watching rail; positions were unchanged across the track probe. Defaults are those reported through runefind, not independent proof of a user's prior actions. Pairs are audio/subtitle.

| Item and ID | Default → decision | Assessment |
|---|---|---|
| Nichijou E2 `b7a18de684092e4a1e0d5a56a6540b42` | 4/0 → 4/2 | Pass. Japanese PCM, external English SRT. Series `user_override` also resolved to 4/2 on E1, E3 and E4. |
| Kung Fu Hustle `2822ef877d17fbc8009b14525de28d08` | 2/0 → 2/0 | Chinese-tagged audio, external English ASS. |
| Mr. Robot S1E1 `864d5d5ef2efa5031a1ee7bf1e3f94ad` | 2/0 → 2/0 | Untagged audio, external English SRT. Matches resume defaults; audio language unverified. |
| Lovely Runner E1 `47a7919da72438526c748a221576b247` | 1/4 → 1/4 | Questionable: French dub and French subtitles. |
| Linda Linda Linda `341cdc85c992d2448a95b85043d41a9c` | 1/none → 1/3 | Japanese, English SRT. |
| How to Train Your Dragon 2 `5d56db27f03538c664658561e16ef9f2` | 2/none → 2/off | English, subs off. |
| The Dangers in My Heart `a61b7a41a3199365654aecbdd40e19fd` | 1/3 → 1/3 | Japanese, English ASS. |
| Evangelion E1 `0202ad2dae5c9edd6e4bdfe83ae074cf` | 1/4 → 2/5 | Japanese 5.1 and full English ASS, avoiding the dub and songs-only track. |
| Blade Runner 2049 `9be3f12646baf02e46c05e989041806d` | 2/0 → 2/off | Watched, English, subs off. |

**Lovely Runner:** Both French and Korean audio carry default flags. Unstarted E2–E8 share E1's 1/4 defaults, yet E2 (`17ebe11fbd4859870c36231141eb6559`) selects Korean 2/off, with no English subtitles available. The resume rule explains E1. Calling it “remembered by Jellyfin” implies evidence of intent that the defaults do not provide. Label it a server default and offer the original-language alternative. Silently overriding it risks losing a genuine French preference. The track probe populated nine local heuristic cache rows; it observed no paid-model result.

**External text: 6/6 pass.** GET `/proxy/subtitle/{id}/{idx}` returned 200, matching MIME type, `nosniff` and real cues: Nichijou 0/1/2 (505 each), Kung Fu Hustle 0 (608), Mr. Robot 0 (957), Blade Runner 0 (1,104). No token, URL, server path or tailnet address patterns in headers or bodies. Embedded, audio, missing, negative and invalid path inputs returned empty 404s. Cue counts do not establish translation quality or sync.

## Stream and real libmpv

Two ~1.1 GB MKVs: `bdcf58d1…` without prewarm files and `b7a18de6…` prewarmed. GET and HEAD only; `/playback` stayed inactive.

| Probe | Observation |
|---|---|
| First byte, 64 KiB head, unaligned middle, suffix, open end, past-EOF clamp | Both files: 206, exact `Content-Range`, length and body size. Overlaps and split reads across both cache boundaries matched whole reads. |
| Start at EOF, `bytes=-0` | 416 and `bytes */total`. |
| No range, multi-range, `If-Range` | 200, full length. First byte generally 0–5 ms cached, 255–270 ms upstream, worst 1.4 s. |
| libmpv 0.41.0, null audio/video outputs | Seekable after 0.90 s uncached and 0.05 s prewarmed. Async `sub-add auto` took ~0.33 s each and preserved `sid=no`. |
| `track-list` | Embedded ASS sid 1; external Jellyfin 0/1/2 became sids 2/3/4 with matching proxy URLs. Both files' three sidecars returned 200 (525 or 505 cues each). |
| Switches | `sid` agreed with `selected` on all four subs at three seek points; nonempty `sub-text` near each. Primary 1 and secondary 4 worked together. No switch latency distribution measured. |
| Invalid choices | 404 add returned −12 with no new track. Duplicate slot selection was ignored; sid 99 cleared both subs despite success return. Verify observed selection, not return code alone. |

This tests raw libmpv, not the app's track controller. Byte checks establish self-consistency, not equality to an independent source copy. Offline, WebVTT and alternate-source cases lacked fixtures.

## CLI

Both modes ran for every row. All successful `--json` results parsed; failures left stdout empty and emitted JSON on stderr. Thirteen of fourteen requested invocations behaved as expected, including the idle error.

| Invocation | Exit | Evidence |
|---|---:|---|
| `status` | 0 | Running, Jellyfin configured, idle. No `ui_connected`. |
| `home` | 0 | 7 continuing, 4 next up, 20 recent, queue empty. |
| `list movies`, `list shows`, `list youtube` | 0 | 72, 36 and 28 respectively. |
| `search kung` | 0 | 3 local hits; JSON object with `local` and `seerr`. |
| `show ddf79a14e54868bd5f60c7be015519c0` | 0 | Kung Fu Panda 2, null decision before lookup. |
| `tracks decide` with that ID | 0 | Heuristic 1/off, confidence 0.85. |
| `tracks list` | 1 | “nothing is playing in runefin”; active-app listing unproven. |
| `sessions`, `stats` | 0 | 7 sessions; 109 items, idle. Stats reports one YouTube entry vs 28 episodes in list; likely different units. |
| `admin overview`, `admin api-keys` | 0 | Jellyfin 12.0.0, 8 users, 1 transcode, no section errors, 3 masked keys. |
| `room-filter --users tetraslam` | 2 | Unsupported flag. `room-filter --unwatched-by tetraslam` succeeded in both modes, 60 items in 1.3–1.9 s. |

`status` checks `ui_connected` in `/health` and `/playback` (`runefin-cli/src/main.rs:531`), but neither supplies it. Live command pings reached 1–2 subscribers, including a one-frame render job. This is delivery, not proof of a visible window. No live disconnected interval was verified. The isolated `commands_report_whether_a_desktop_app_is_listening` test passed for no subscriber, CLI-only, attached UI and detached UI. Expose the same subscriber state to `status`.

Fifteen input/error cases ran in both modes. Bad IDs, library, sort, limits, blank query, unknown user, runtimes, unknown command and dead daemon failed with exit 1 or 2. Literal `*(` search returned success. Human argument errors duplicate `error:`; unknown-user output drops the daemon explanation and shows only 400. The audit also confirmed `--daemon` accepts remote hosts via two unauthenticated GETs to example.com with no personal data.

## Credential checks

No plaintext credentials detected in the sampled surfaces. All CLI outputs passed pattern checks. GET `/config`, `/admin/overview` and `/admin/api-keys` returned 200. Four config secrets were null; both admin responses masked all three keys except their final four characters. The offline `stored_keys_are_masked_in_every_response` integration test passed with populated synthetic secrets. No reveal request was made.

The actual SQLite file is `~/.local/share/runefin/runefind.db`, not `runefin.db`. Read-only inspection covered all tables (1,168 items), DB/WAL bytes and the latest 80 user-service journal lines. No credential query parameters, URL userinfo, bearer tokens, JWTs, `sk-` keys or `op://` references found. One suffix collision was a person ID; journal hex strings were item IDs. No exact comparison to real secrets or historical log audit. DB, WAL and SHM are 0644 behind a 0700 home directory. Loopback metadata endpoints answered without authentication; masking does not restrict local readers.

## Performance

Warm loopback keep-alive, full bodies, 200 sequential requests per route. Times in milliseconds. `/status` returned 404; the CLI uses `/health` plus `/playback`.

| GET | Body | p50 | p95 | p99 | 8-client p95 |
|---|---:|---:|---:|---:|---:|
| `/health` | 112 B | 0.05 | 0.09 | 0.26 | — |
| `/home` | 224 KB | 2.98 | 8.77 | 9.46 | 31.7 |
| `/libraries/{id}/items` movies | 550 KB | 2.00 | 2.68 | 5.42 | 15.1 |
| Shows | 108 KB | 0.47 | 0.83 | 1.25 | 4.6 |
| YouTube | 83 KB | 0.29 | 0.51 | 0.61 | 3.9 |
| `/search?q=robot` (40 hits) | 347 KB | 2.98 | 4.03 | 10.36 | 19.7 |
| `/items/{id}` movie | 38 KB | 0.35 | 0.65 | 0.80 | 4.2 |
| Series (176 episodes) | 990 KB | 3.52 | 4.62 | 9.80 | 37.5 |
| `/items/{id}/artwork/Primary` cached | 49 KB | 0.13 | 0.50 | 0.82 | 2.0 |
| `/tracks/{id}/decide` cached | 1.6 KB | 0.07 | 0.38 | 0.63 | 3.8 |

Single-client warm p95 passed 10 ms. Four routes missed it at eight clients. Separately, repeated resumed decisions without overrides took 280–320 ms because `refresh_server_defaults` waits on Jellyfin before cache lookup (2 s timeout). Cold artwork and model latency were not benchmarked.

No per-row query loop found in inspected list, home or detail paths. `db.rs` uses joined selects and fixed query counts; `next_up` has a correlated subquery per active series. Four plans used indexes or FTS plus temporary sorts. No live SQL trace. Profile lock time before changing the single DB mutex held through row decoding.

RSS rose from 229 MB at one minute to 254 MB before load, 307 MB after it and 563 MB around 4.5 minutes, stable for the last 20 seconds. CPU ranged from 0.1% to 10.9% of one core in 10 s samples. Concurrent prewarming, proxy probes and sync preclude a true idle measurement or leak diagnosis. Repeat with isolated clients before attributing growth. The preceding 30 minutes of service logs included 444 “Address already in use” lines; the sampled PID remained stable.

## Missing media and isolated checks

Malformed `stage3missing` and 32 zeroes gave identical results: subtitle and decision 404, stream and artwork 502. A well-formed absent ID (`43db1e7e20ae414e8334ba52a0dbc485`) correctly gave empty 404s for stream and artwork. Map invalid IDs to 400 rather than reporting gateway failure; the stream handler currently maps upstream rejection to 502.

Offline regression checks passed: all 15 `runefin-core` decider tests and four `runefind` API tests covering stored-key masking, upstream error redaction, subtitle allowlisting and UI listener lifecycle. These used isolated fixtures, not tetrapod.
