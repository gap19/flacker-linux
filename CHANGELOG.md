# Changelog

All notable changes to FLACker for Linux are documented here. Versions follow [Semantic Versioning](https://semver.org/).

## 1.1.2 — 2026-12-21

High-refresh-rate (144–300 Hz) fluidity and transition overhaul.

- **Zero per-frame Stage blur:** artwork workers now pre-blur a compact 128 px RGBA backdrop off the main thread (3 separable 7-tap box blur passes), and `Stage` blits it directly with `append_texture` instead of executing a `GskBlurNode` pass on every animation frame.
- **Zero-copy textures and $O(1)$ artwork cache:** `ArtCache` uploads decoded covers via `gdk::MemoryTexture`, tracks LRU order with a `BTreeMap` (warm entries always evict before visible ones) and replaces linear deque scans with $O(1)$ `HashMap` lookups and `by_track` fallback seeding. Texture uploads are deferred while a cover transition is active and drained immediately via `wake::rearm()` on completion.
- **Cached shadows and lifted pose continuity:** `Sleeve` uses a constant 22 px shadow blur radius and `CoverMotion` renders its outset shadow in canonical 320 px coordinates for high GSK 9-slice cache hit rates. Clicking a hovered or tilted cover preserves its lifted scale, vertical offset and rotation angle on frame 0 without snapping.
- **VSync `FrameClock` pacing (144–300 Hz):** `Motion`, `SlideRow`, `Sleeve::pose`, `scene::reveal`, `remember_scroll` and `meter_widget` are driven by `gdk::FrameClock::frame_time()` with `dt` clamping, eliminating post-layout jumps and raw frame-count timing drift across refresh rates. The cover glide uses a $C^2$-smooth 210 ms curve with immediate frame-1 progress, and now glides between `Now playing` and `Album` as well.
- **Responsive hover styling:** tightened button and card CSS hover transitions to 90–100 ms `ease-out`.

## 1.1.1 — 2026-12-21

Album cover transition and visual polish fix.

- **Seamless album cover transition:** pinned the outgoing artwork on frame 0 via `Motion::stage`, hid the destination picture immediately while `Sleeve` skips empty shadow/border/gloss, replaced the delayed `EaseInOutCubic` flight with a responsive 240 ms `EaseOutCubic` glide, tracked live destination bounds and paintable upgrades mid-flight, drew matching shadow and hairline border on the flying cover, and routed returns cleanly between the playing feature strip and the album grid.
- **Instant album stage and faster blur:** freshly opened album covers seed immediately from the cached thumbnail while the 720 px hero decodes in the background (eliminating the black Stage flash), Stage skips mid-flight backdrop rebuilds while the hero is hidden, and Stage blurs at 1/4 resolution for lighter rendering.
- **Smooth UI polish:** zero-allocation exponential smoothing for Sleeve hover tilt, smoother repertoire reveal (starting at `0.18` opacity instead of flashing from `1.0` to `0.0`), search-from-album view reset fix, and always-high-contrast stereo meter colors inside the dark glass listening panel on Light theme.

## 1.1.0 — 2026-12-21

Performance, lightness, design and workflow update.

- **Instant startup and lighter boot:** loads the cached SQLite library snapshot immediately while verifying folders in the background, and validates bundled fonts in $O(1)$ without re-reading or hashing them on every launch. Removed the unused italic font file (~234 KiB smaller binary and packages).
- **Event-driven loop (zero idle polling):** GStreamer bus messages, artwork workers and lyrics loading now wake the main loop directly; eliminated the 15 ms artwork pump and permanent gallery polling timer, and paused the periodic UI tick completely when playback is stopped or paused.
- **Faster artwork pipeline:** two prioritized worker threads (visible requests always preempt background warming), direct in-memory decode on cache miss (no double PNG encode/decode), fast PNG compression, shared disk caches for external folder covers, content-hash texture deduplication (skipping self-crossfades within an album), $O(1)$ cache lookups and skipping FLAC reads when no cover/lyrics tag exists.
- **Smoother browsing and memory savings:** precomputed lowercase album search/sort keys, cached genre/year filter catalog, debounced search, zero-allocation virtualized `IndexModel` for track and queue lists, $O(1)$ row tracking, in-place queue updates on Now playing, and non-blocking coalesced background persistence during playback.
- **Saved playlists manager:** browse, play, append and delete playlists stored in FLACker's data folder from the main menu (`Ctrl+Shift+P`) or the Queue tab.
- **Consistent filters and interface polish:** Artists view respects active filters with quick clear controls; album grid and dock hover states, subtle sleeve border framing, dock mute button with scroll-wheel volume and `M` shortcut, `Ctrl+,` / `Ctrl+R` / `F5` GNOME shortcuts, ballistic peak-hold stereo meter, clamped lyrics with Shuffle/Repeat in Focus Mode, and a structured editorial Edition details sheet with clipboard copy.
- **MPRIS fix:** `CanGoNext` and `CanGoPrevious` now account for shuffle cycles, play-next priority and playback history.

## 1.0.0 — 2026-10-01

First public release.

- Native GNOME player for local FLAC libraries: albums, artists, tracks and favorites with search, filters, sorting and whole-album shuffle.
- Gapless playback up to 24-bit/192 kHz with repeat, shuffle and ReplayGain (track or album, peak-protected).
- Album order from `playlist.m3u8`, separate editions, multi-disc folders.
- Artwork and booklet viewer, static lyrics from tags and sidecar files, edition sheet and Focus Mode.
- Queue editing without audio interruptions, local M3U8 playlists, MPRIS media controls, optional meter and history.
- The playing track is highlighted in every track list (album pages, Tracks, Favorites, search results) and follows track changes live.
- Missing, unreadable or damaged files are skipped with a notice instead of stopping playback; unmounted drives keep their known albums.
- Seeks within a track stay in the running pipeline (no audible restart or Playing/Paused flicker), Now playing updates in place on track changes, and commands are handled immediately while the timer slows down when nothing moves on screen.
- Sharp artwork on HiDPI displays; compact navigation menu on narrow windows; symlinked library folders, Latin-1 `.m3u` playlists, ID3-prefixed FLAC files and covers stored as a non-front embedded picture.
- Read-only library access, no network services.
- Fedora RPM and Debian/Ubuntu DEB packages.
- Data from pre-1.0 "Astracks" builds is migrated automatically; the RPM replaces the old `astracks` package.
