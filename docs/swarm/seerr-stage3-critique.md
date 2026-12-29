# Discover & Requests: Stage 3 audit

`b7eb337` · headless `runefin-app` (`c0fd48a5b3cc`) · live loopback daemon, Seerr 3.4.1. Evidence paths below are relative to [seerr-renders/](seerr-renders/), local and ignored. Keep account and library details private. No live submission or cancellation.

**Verdict: 774/1000, below the 930-per-category bar.** Three independent auditors plus my replays. I opened all 84 PNGs with `read`, including four orchestration captures. Scores are equally weighted judgments of the end-to-end tasks, not screenshot aesthetics alone.

| Area | /1000 | Round 2 acceptance gate |
|---|---:|---|
| Discover shelves & search | 680 | Full titles resolve; exact match and year visible before first activation at all three widths. |
| Peek dossier | 750 | Every advertised Peek opens; one hot ring, one Esc back to the same query and result. |
| Request / season picker | 865 | Focused controls cannot inadvertently submit; explain profiles, toggling and hidden rows. |
| Requests tab | 825 | Mine reaches every owned request, with useful titles and art down to the last row. |
| Cross-app bridges & CLI | 750 | Akira on the first palette screen, arrow-accessible season action, multiword CLI parity. |

## Shelf geometry and navigation

`a-discover-{dark,light}-1440x900.png`: the 164×246 posters preserve 2:3, the edge fade signals more content and the small 18 px status marks stay legible over both Dune and Avengers. Keep the sparse badges and warm selected outline. Four of the seven visible Trending titles recur immediately in Popular Movies; diversify the first screen if the feed permits. The selected sidebar row has 10 px to its left and about 2 px to its right. Discover under Screening gives no clue from Home that requests live there (`c-01-home`). Add a descriptive hover label or “Discover & Requests”.

`a-shelf-*`: five `l`s reach x=1160 **without scrolling**. Seven cause a 280 pt scroll; the eighth card ends at x=1404, 28 pt before the viewport edge. Both return runs put art at x=260 minus viewport x=232 = **28 pt**, ring x=256. Default, `h5` and `h7` SHA-256 prefixes all `c2f97dfaaaac`. Zero duplicate/unkeyed sibling warnings on these runs. Separate issue: both shelf Peek trees report 6.5 pt unbreakable overflow on an offscreen Hornblower fallback. `compact/log` also contains scroll-commit performance diagnostics.

`a-discover-dark-900x700.png`: the fourth Trending poster bleeds 28 px past the clip; its Processing badge loses 20 px, leaving “Proce…”. Let art bleed, but avoid half-visible labels. At 760 the fifth poster loses only 8 px, which looks like a sizing mistake. Discover stays readable in the top rail; Downloads and SyncPlay become bare icons. The layout tree puts Downloads at x=530–639 over SyncPlay x=565–599 and part of Admin x=601–680. Verify actual pointer targets before calling this a misclick. Restore the missing movement hint in the compact footer.

`a-search-*` → `a-peek-{dark,light}-1440x900.png` confirms the phantom Peek in both themes; `orch-sheet-movie/frame_0000.png` confirms Enter opens Ran. Search shifts the gutter from 28 to 24 pt. Remote captions start at y=854 with a clip at 859; the years start at 873. After Down then V (`a-peek-akira-*`), the metadata still ends 2 px below the clip. The light sheet shares the page fill and relies on a faint rim. Strengthen separation slightly. In `a-peek-shelf-*` the fifth similar poster gets only 6 px; show a useful preview or fit four cleanly.

## Blocker: ordinary multiword searches fail

`five/frame_0075.png`: typing **Bates Motel** leads to “Could not search Seerr” and Retry. `GET /seerr/search?q=Bates%20Motel&page=1`, lowercase `bates%20motel`, `breaking%20bad` and `breaking+bad` returned 502 with `Seerr returned HTTP 400`. `bates` immediately found Bates Motel (46786); `fringe` found Fringe (1705). This is reproducible beyond the GUI. Check the outgoing request target at `seerr/auth.rs::send` against the deployed contract. The mock's `decode_form` normalizes plus to space before assertions, so it cannot establish wire parity. The precise upstream cause remains unproven. Gate the fix on both full titles in Discover and the CLI.

## The first 30 seconds

1. At 760×520, `g r`, `/`, `akira`, Enter lands on **Ran**. The rest of the visible row is *5 Centimeters per Second* and *Naruto Shippuden*. There is no indication an exact movie match exists below. In `compact/frame_0120.png` the footer starts at y=479, before even the first row's titles or years. Enter says “open”. A second Enter here is not a request for Akira. Put exact title matches before incidental local matches, explain why the others matched, and show the remote hit count or a jump target.
2. **Focus disappears.** `v` on that first result removes the amber ring and Enter hint, turns on the Peek chip, and says “hide peek” without drawing a dossier (`compact/frame_0180.png`, 2.8 seconds later). Esc clears the search and leaves Trending with no active ring and the same phantom Peek (`0240`). `state.rs::discover_selected_subject` needs a corresponding Seerr hit for local items; `toggle_discover_peek` takes focus even without one. Resolve the subject first, use local details as fallback, and keep focus on the card when unavailable. Hide the Peek hint on the otherwise clear empty state (`0360`).
3. “Missing only” gets to the right film (`remote/frame_0120.png`), but two Akira posters lack visible years, and the third card is a mostly blank title fallback. `v` finally shows 1988. **Esc appears broken:** `remote/frame_0180.png` and `0240` are byte-identical (SHA-256 prefix `204f74b03085`) across Esc. A second Esc lands on Trending instead of those results (`0300`). The first cleared a hidden query. Make Esc match the visible Back button: unwind similar titles, then return to the same selected search hit and scroll position before clearing the query. Update the existing search-first test.
4. In that compact dossier the centered 346 px panel leaves about 200 px unused on either side. Artwork fades to paper by y=310; genres end at y=402 and the fixed action starts at y=407. The button stays legible and reachable, but there is no visible synopsis or cue to scroll. Use a wider two-column treatment here or shrink the still. `move_discover_peek` clamps movement to actions; give keyboard users an explicit path to the text and similar titles.

The desktop path reproduces both problems (`c-03-search-akira`, `c-06-breakingbad-space-error`, `c-07-breaking-results`; each `c-` directory contains `frame_0000.png`). Typing only “breaking” selects The Odyssey. A single local match eats a full row while five slots sit blank. Down reveals the remote years in `c-11-akira-selected-results` and `c-12-breaking-selected-results`; do that automatically for the best hit. Four transient title-only placeholders in `c-07` become art in `c-12`; distinguish loading from the persistent Akira Khan fallback, which repeats the same label twice.

## Peek and keyboard reach

`c-04-akira-peek` shows the strongest desktop composition: x=1076–1422 panel, restrained amber glow on the one primary action, quiet source locator, readable credits and four similar posters. The reflow from six columns to four drops the source card's year into the footer fade at y≈853. Re-reveal the whole selected card after docking, including metadata. The still is inset about 40 px on both sides and its top corners end abruptly against the panel. Feather the side edges or fill the width.

At 900×700 the Akira dossier has enough room for readable synopsis and aligned credits, but the “similar titles” label sits alone at y=566. `keys/frame_0135.png` and `0180` are identical after three `j` presses despite the “H J K L move” hint. **PageDown works** (`0225`): the dossier moves 128 px and reveals four 66×99 posters with no captions. Keep the pinned action and add a visible PageDown hint, titles on focus, and a way to move onto that row with the advertised controls. An unfamiliar foreign-language poster alone is a poor link label.

`keys/frame_0270.png` shows “Previous / next season, Discover or Admin t…” in the shortcuts sheet. Shorten to “Switch season or tab”. It describes Space as play/pause even though Discover may open a request sheet (`main.rs::play_or_pause`). D/Q are listed generically but disabled here. Give Discover one context-specific help line. The `/` transition also briefly draws the placeholder twice, most visibly under the slash keycap (`keys/frame_0045.png`, `remote/frame_0060.png`); this is a transition frame, not persistent corruption.

## Five-season request rehearsal

`five/frame_0150.png` → `0225` → `0300`: at 760×520 light, Fringe opens a 560×466 sheet at (100,27). The poster, Standard default, Cinema, footer and action all fit. The three-row viewport reveals seasons 3–5 after five `j`s. Unchecking season 5 updates “4 of 5 selected”, “Select all missing” and “Request 4 Seasons” together. Only seasons 1–5 appear. Keep that agreement.

**Accidental submission risk:** the sheet preselects all five; a focused checkbox and a focused quality profile both treat Enter as submit (`overlays.rs::sheet_key_event`, source review only). “Enter request” is honest but tiny, and Space to toggle is undisclosed. Make Enter operate the focused control, reserve submission for the primary button or an explicit chord, and add “Space toggle”. The viewport ends in a blank 48 px band above the footer with no obvious scroll cue. Show a scrollbar or the next row edge. Align the centered “Quality profile” caption to its left-aligned controls, and explain what Standard vs Cinema changes. Both the modal and the dimmed background say “Enter request” at different stages; label the first “Review request…”.

`b-movie-sheet-*` confirms Akira fits both widths without clipping. The same 62 px void separates profile pills and footer at both sizes. Collapse the unused message area. Prefer “Request movie” and “Request 13 seasons” to title case. `c-08`, `c-09` and `c-13` show all five Breaking Bad rows, a clear focus outline and the correct four-season draft after Space.

`b-tv-sheet-*` shows Naruto Shippūden at the top, middle and end at both sizes. S1–2 partial and S6–10 processing are locked, leaving S3–5 and S11–20 selected. “13 of 13 selected” is ambiguous beside Season 20: say “13 missing selected · 20 total”. Explain why partial seasons cannot be completed here. S19 omits its unknown year cleanly. The final row and fixed footer fit even at 760; mid-scroll the fade dims the bottom focus edge. No Season 0 in live results; the mock separately verifies exclusion.

## Requests

`inspect/frame_0060.png` shows three complete rows, aligned 48×72 thumbnails, requester chips and ages, and distinct Open/Play actions. Preserve that density. The selected row's border is quieter than the catalogue ring. “Requests 4” reads like a total until “50 loaded · 4 active” explains it; say “4 active” at the tab. Completed/Available doubles the reading work on finished items, whereas Approved/Processing usefully distinguishes the two states. Keep both for differing states and let a single green Available carry completed rows.

`v` on The Polar Express opens Play and Open in Library (`inspect/frame_0120.png`). Esc restores the exact list pixels (`0060` and `0180`, SHA-256 prefix `3a5ef9fbcc9b`). The compact footer doesn't advertise V or Esc here, despite blank space between “tabs” and “all keys”. Add the contextual back hint, and align “inspect” and “Peek” terminology.

**History is incomplete.** `c-10-requests-tab` says “50 loaded · 4 active”. A read-only `take=100` snapshot contained 61 requests, 41 mine; only 31 of those were in the first 50. `state.rs::load_seerr_requests` takes 50, then filters in memory. Mine silently loses ten requests. All four active rows and the one removable row were in the loaded slice. Add pagination and make counts and filters cover the full history. Naruto's two visible entries are separate requests (S10 versus S6–S9), not duplicates; make the season ranges easier to scan. At desktop width the gap between title and status exceeds 600 px on short titles. Add a subtle row guide or pull statuses closer.

`b-requests-*`: five rows fit cleanly at 900. Light selection depends heavily on the thin outline (`#ece2d7` on `#f4f1ea`). Open shifts 49 px when Play is absent. Reserve consistent action columns. The eligible partial row shows a distinct red Cancel below Open; it was not pressed. Mine keeps the global summary unchanged. Five of seven visible Mine thumbnails and **all seven** in the 1440 bottom capture are empty outlines; “TV #94664” and “Movie #954” are poor substitutes for titles. Verify enrichment after scrolling, add a meaningful fallback and soften the 6 px row remnant beneath the toolbar. The final row itself fits at both widths.

## Bridges

* `b-cmdk-akira-{local,remote}-*`: no Seerr result on the first screen. Akira (1988) [Request] takes **25 Down presses**, behind 19 local open rows and six play actions. Rank exact titles above credits; collapse secondary actions and reserve an explicitly grouped remote slot. “32 results” includes a theme command.
* `b-local-series-detail-*`: Request more seasons is visible, but H/L stops at Identify. Nine Tabs from the palette-opened detail reach the button. The focused capture shows **two amber rings** (Play and Request more seasons) and the footer still says “Enter play”. Drive navigation, highlight and hints from one list of visible actions.
* `b-settings-ecosystem-*`: green “Connected via Jellyfin Enhanced · v3.4.1” fits. Open Discover is more visually prominent than the status. A previous setting's description peeks under the sticky header. Lower the secondary action contrast and align the scroll stop to a section.

## CLI and defensive checks

All six requested commands exited 0 against loopback. `runefin` prefix omitted:

| Command | Observed |
|---|---|
| `seerr status --json` | Active, linked, Jellyfin Enhanced, 3.4.1 |
| `discover --json` | Five shelves of 20 |
| `seerr search akira --json` | 11 results, 1988 movie 149 first |
| `seerr show movie 149` | 124 minutes, two profiles, 20 similar. “Unknown” conflicts with the sheet's “Not requested” (`c-05-akira-sheet`); name which status is unknown. |
| `seerr requests --take 5 --json` | Five rows, newest first, matching the first five on screen |
| `search akira --seerr --json` | 19 local, 11 remote, no remote error |

`seerr search "breaking bad" --json` exited 1; the combined search exited 0 with empty lists and `seerr_error`. Consumers must inspect that field. Avoid presenting an upstream rejection as zero matches.

The CLI auditor found no exposed API keys in sampled `/config`, status, shelves, search, movie/TV details, requests, profiles, headers, CLI output or the last 50 service journal lines. This is a bounded sample. A valid poster returned 200 JPEG; 24 malformed image requests using nonexistent sentinels returned 400, including encoded traversal. The exact sensitive-file path was not sent. `seerr_art.rs::parse_path` rejects `%` and `..` before filename processing. This verifies input rejection, not comprehensive SSRF resistance. The auditor compared 61 request IDs before and after; unchanged.

## Verification boundary

The requested `t` theme test persisted `dark_mode=false` in the local Runefin configuration. This preference is shared across runs. Use isolated preferences and a read-only daemon adapter for future theme captures. No remote account or request changes were attempted.

The compact replays each include `flow.json` and `log`. Run `./target/debug/runefin-app --out <directory> --realtime --size 760x520 --scale 1 --fps 20 --every 60 --frames 361 --script docs/swarm/seerr-renders/compact/flow.json`; `remote` uses 301 frames. `cargo test --offline -p runefin-app seerr` passed 16 tests; the `discover` filter passed 23; `cargo test --offline -p runefind --test api_tests seerr_` passed 12. These isolated tests cover profile choice, mixed season states, specials exclusion, 12-season focus reveal, duplicate submission and cancellation, and ownership checks. They do not prove live writes. The existing one-ring test seeds a valid remote subject, missing the local-only failure above. Add a case with a local person/credit match and no corresponding remote ID.
