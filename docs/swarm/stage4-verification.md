# Stage 4 verification · `62c10de`

**717 → 878/1000 (+161). Not ready for sign-off.** At 760×520, subtitles overlap the timeline and keyboard selection can leave the command palette viewport. SyncPlay reports a failed request as an empty room list.

Same five equally weighted categories as [Stage 3A](stage3-visual-critique.md). Four parallel auditors plus independent replays. The capturing auditors opened all 101 PNGs with `read`, including four crops. Headless debug app `edca60b2b564`, `--out --realtime`. Evidence is local and ignored; redact account and device details before sharing.

## Visual re-score

| Category | Stage 3A → 4 (/1000) | Rendered evidence and remaining defects |
|---|---:|---|
| [Home](stage4-renders/home/) | 742 → 905 | Both themes retain 111.5 px of shelf at 1024×639 **and** 640. 10 px corners, rim, light buttons and footer contrast (6.56:1 dark, 6.55:1 light) pass. At 1440, Next up has 74 px of art. At 2080, both props survive. At 760, Admin, Settings and Commands open, but only 56 px of shelf survives and SyncPlay fades mid-icon. |
| [Library](stage4-renders/library/) | 748 → 915 | One hot ring in Peek. No persistent pill on Arrival (1080p) or 3 Body Problem. A parked pointer can still obscure Blade Runner after keyboard navigation. YouTube fits three 257×145 plates with Peek; one has black bars and the rail switches between “1 ch” and “28 vid”. Redundant Director text truncates Shinkai’s roles. |
| [Detail](stage4-renders/library/frieren-detail-1360/) | 735 → 895 | Frieren opens on 01–04, ends 27–28 before credits. Stephen Chow appears once with four roles and clean spacing. Person/Studio fit six sharp 168×252 posters; “1 title” works. Frieren copy touches hair, Blade Runner’s synopsis stops mid-sentence, track labels still use codes, Identify stays inline and the related heading rule is a stub. Person focus still looks wrong. |
| [Operations](stage4-renders/ops/) | 747 → 865 | Loaded logs get 554/354 px at 1440/900. The 47-file picker clips row five, repeats generic labels and mixes local time with UTC logs. Daily Ops agrees with the session on unsupported subtitles. Stop/Delete/Revoke stand out; disabled Copy is gone. Empty Queue/Downloads center Browse but still advertise “Enter play”. |
| [Overlays and Cinema](stage4-renders/ops/) | 612 → 810 | Shortcuts has whole rows at both widths, though the compact fade dims the last one. `nichijou` puts Series first 3/3 and opens it 3/3, also 3/3 with fast Enter. Fast entry focuses E2 instead of Resume. Stats shows live values, Tracks hides Stop and no blocking toast appeared at 4/6/8/14 s. |

Home still repeats the hero, clips register descenders on shelf focus and puts copy over props at 1024. Light hero banding, sidebar counts (3.84:1) and progress (1.47:1) need work. No duplicate Home keys, but `hero-band` logs an unkeyed sibling shift.

**Compact palette blocker:** at [760×520](stage4-renders/home/dark-760-cmd-end/frame_0000.png), Up from the first result selects Shortcuts at y516–552, below the clip at y496. The selected row and footer disappear. Size the list to the available height.

**[Player](stage4-renders/ops/hud-760/frame_0000.png):** lift subtitles above the scrubber at y444 while the HUD is visible. The collision persists in Stats and Tracks. The series line loses contrast where it crosses into bright video. At 1440 the timeline is clear.

**[SyncPlay](stage4-renders/ops/syncplay-900/frame_0000.png):** seven guests load automatically, one already selected, and Find movies ends at y360. `/syncplay` returned 502. Show a retry instead of “No active rooms”.

## Cross-checks outside the visual score

**Stage 3B · live tetrapod and CLI: 880/1000.** Lovely Runner E1 now selects Korean 2/off despite 1/4 defaults. Nichijou E2 keeps 4/2 (external English SRT, 505 cues). Frieren returns 01–28 exactly once, next 01. Arrival is 1920×804. `status` printed `ui: disconnected` with `ui_connected: false` at zero subscribers; headless clients count. `room-filter --users tetraslam` matched `--unwatched-by` (60). Errors now name unknown users and print one `error:` prefix.

- `/proxy/stream/not-a-valid-id` returns 400, but `stage3missing` and 32 zeroes still return **502** on stream and primary artwork. The 400 body is empty on stream, JSON on artwork. Samurai Flamenco still lists two files as S01E01. Frieren, Evangelion and Lain lack season numbers.
- Eight-client p95 still exceeds 10 ms: Home 45.7 ms, robot search 25.4, Movies 13.2, House 19.9 (200 full GETs each, shared machine). Sequential Home/search: 3.5/2.7 ms. Repeated resumed decisions still take 276–281 ms on Lovely Runner and Kung Fu Hustle.

**Stage 3C.** [Peek → `/blade` → Enter → Esc → `g h` → `g m`](stage4-renders/library/flow-peek-blade-1360/) goes 72 → 2 → 72, including rapid input. Slash clears Peek focus; Enter did not launch Play. Clearing resets Arrival to the first movie. [Back](stage4-renders/return/back/) restores Blade Runner 2049 on Harrison Ford’s page, then Queue on Blade Runner. The restored poster has a square blue outline instead of the rounded amber one. [New user → Esc](stage4-renders/return/esc/) returns native focus to `admin-new-user` without a visible ring. [Settings at 900](stage4-renders/return/modal/frame_0240.png) stacks the audio control correctly. Four 800×600 `jjj`/`kkk` runs returned to Resume, with 0/720 post-start CPU frames over budget. That does not rule out intermittent stalls.

[Details → Enter → Esc](stage4-renders/return/activation/) preserved Details focus. [Five rights and five lefts](stage4-renders/return/gutter/) restored a byte-identical shelf with 28 px gutters. [960](stage4-renders/return/960/) fits four columns without a phantom Peek hint; [1040](stage4-renders/return/1040/) shows two plus Peek.

**Unproven:** hardware playback, actual mpv selections for the two decision probes, autoplay, duplicate audio devices, chapter clipping, active rooms and populated queues. Seerr returned 502, so search evidence is local only. Light coverage was limited to Home.
