# brief

## the product
a native rust + rune desktop client and local daemon (`runefind`) + agent-first cli (`runefin`) for shresht's jellyfin server (`tetrapod`: 71 movies, 35 shows mostly anime and dramas, 1 youtube archive channel). built to permanently replace the jellyfin web pwa for daily watching, offline travel, anime/hdr direct play, syncplay with friends, and server admin.

## the feeling
quiet, archival, cinema-grade. browsing should feel like pulling a 35mm print from a private cinematheque vault, and hitting play should drop the room lights in under 150ms without a browser tab, spinner, or track menu ever getting between you and the frame.

## direction
**screening room archive** (a bespoke `ThemeDraft` blending **editorial grandeur** + **museum archive** + restrained **lens** optical warmth).
- why it fits: video and poster artwork carry their own vivid colour; surrounding them with neutral projector-room charcoal-black (`#0b0b0c` / `#121214` / `#19191c`) preserves accurate colour perception without drifting into generic indigo/violet dark devtool chrome. serif display titles and ruled archival metadata registers treat a 107-title personal library as a curated collection rather than an algorithmic streaming feed.
- references and the principle taken from each:
  - **editorial grandeur (palladium / stripe press)**: treat films and shows as serious cultural artifacts; display titles get serif weight and generous breathing room.
  - **museum archive**: separate the dominant visual plate (poster / still / live frame) from evidentiary catalog facts (year, runtime, codec, hdr, audio/sub decision, studio) in clean ruled registers instead of pill clutter.
  - **lens (kyoto animation)**: keep one clear focal plane, soft optical separation between backdrop and foreground controls, and a single warm tungsten projection accent (`#e5a95e`) reserved strictly for what is live, playing, or in progress.
  - **post / rune-ui**: keyboard-first speed, zero layout shift, first paint from local cache, and full agent/cli parity through a local daemon.

## primary sources
studied before writing ui code:
- `~/Programming/rune-ui` live 1:1 renders of `editorial-grandeur`, `museum-archive`, and `lens` (dark) at 2560×1600.
- `~/Programming/post/BRIEF.md`: restraint of colour meaning one thing, quiet metadata, serif headlines on dark charcoal surfaces.
- `anomalyco/flicks` desktop app: hero backdrop proportion, horizontal shelves, in-window playback layout.
- real `tetrapod` media streams (`Neon Genesis Evangelion` 10-bit HEVC + ASS/PGS, `Arrival`, `yuyuslivestreamdiary` Pinchflat): informed the catalog register fields and 16:9 YouTube layout.

## identity
- **palette (dark default — screening room)**:
  - window ground `#0b0b0c`, sidebar `#101012`, panel `#141416`, card/plate `#1a1a1d`, control `#222226`.
  - inks: warm archival ivory `#eeeae2`, secondary `#9e9a91`, faint `#696660`.
  - accent: warm tungsten amber `#e5a95e` — means *live, playing, in-progress, or actively selected* and nothing else.
  - status: honest semantic green (direct play / synced), amber (buffering / downloading), crimson (transcoding alert / error).
- **palette (light — cinema program paper)**:
  - window `#ece8df`, sidebar `#e6e1d7`, panel `#f4f1ea`, card `#faf8f3`, control `#ffffff`; ink `#171614`; accent burnt amber `#b05a1e`.
- **type**: `Source Serif 4` for film/show headlines and display titles; `Inter` for ui labels, navigation, and episode rows; `CommitMono` (tabular figures) for timecodes, codec/bitrate telemetry, keycaps, and catalog numbers.
- **shape**: crisp architectural corners (`xs: 2, sm: 4, md: 6, lg: 8, xl: 10`), hairline 1px borders (`SurfaceStyle::Hairline` / `StudioLight` for floating player HUD), posters locked to exact 2:3 (or 16:9 for episodes and YouTube) with reserved dimensions so nothing ever shifts.
- **texture**: subtle analytic film grain (`Texture::Grain`, 0.025) on the window ground only; never over video, posters, or body prose.
- **motion**: crisp studio/editorial springs from `rune-ui` (`MotionProfile::Crisp`), player HUD auto-fade after 2.5s idle, instant selection cut across dense episode lists, reduced motion respected everywhere.
- **voice**: lowercase, concise, plain (`continue watching`, `24m left`, `direct play · hevc 10-bit · vaapi`, `jpn 5.1 · eng ass`, `synced 3s ago`).

## hierarchy
- **home**: active continue-watching backdrop hero leads (title, episode, time left, play/resume action, quiet codec/track register), followed by `continue watching`, `next up`, `tonight's queue`, `recently added`, and library shelves.
- **library**: poster plates dominate (title + year quiet underneath; progress bar only when partially watched; offline dot only when cached). youtube uses 16:9 thumbnails + channel/date.
- **detail**: full-width atmospheric still + poster, serif headline, ruled catalog register, clickable director/studio/cast credits, then season tabs and scannable episode rows.
- **player**: pure video fills 100% of the window (`El::native_surface` zero-copy DMA-BUF). HUD appears on hover/key and disappears completely during playback. collapsing to corner PiP keeps video alive while browsing.
- **admin**: split into `daily ops` (active streams with loud transcode flags, scan, identify/fix-match, health/logs) and `full dashboard` (searchable `SettingsShell` covering users, api keys, scheduled tasks, libraries, plugins, logs).

## not parc
closest existing project: `post` (dark charcoal tweed + serif headlines in rune).
1. neutral projector-room obsidian with warm tungsten amber live accent instead of `post`'s eight per-account identity inks and printed envelope linings.
2. visual plate & poster-led spatial browsing + full-bleed zero-copy video surface instead of a three-pane correspondence inbox.
3. archival catalog register strips (codec, HDR, audio/sub decision, runtime) and a two-tier server admin console instead of threaded prose letters.
