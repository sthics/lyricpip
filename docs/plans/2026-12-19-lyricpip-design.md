# lyricpip — design

Floating, always-on-top "picture-in-picture" lyrics window for whatever Spotify is playing (macOS).

## Decisions
- **Now playing:** `osascript` against the Spotify desktop app (track id, title, artist, album,
  duration, position, state). No OAuth, no Spotify API credentials.
- **Lyrics source:** [LRCLIB](https://lrclib.net) — free, no key, returns *synced* LRC lyrics
  (per-line timestamps) and plain lyrics. Genius was rejected: no timestamps, no lyrics API (scraping).
- **UI:** `tao` window (frameless, transparent, always-on-top, visible on all Spaces, no Dock icon)
  hosting a `wry` webview. Global hotkey ⌥⌘L (`global-hotkey`) toggles visibility.

- **Look:** background and text colours are sampled from the album cover; the current line is large
  condensed type, with cover, controls and song progress along the bottom.

## Data flow
1. Poller thread calls `osascript` every 1s → `NowPlaying` → event loop → `window.lp.np(json)`.
2. On track-id change, a fetch thread queries LRCLIB `/api/get` (exact match incl. duration),
   falling back to `/api/search` with a cleaned title → `window.lp.lyrics(json)` tagged with track id
   (stale responses are dropped in JS).
3. JS interpolates playback position between polls with `requestAnimationFrame`, highlights the
   active line and smooth-scrolls it to centre. Seek/pause are picked up on the next poll.

## Timing fixes
- `[` / `]` shift a song's lyrics 0.5s earlier / later.
- `T` (or the button on untimed lyrics) starts tap-to-sync: the song restarts, Space marks each line,
  Delete undoes, Esc cancels, rewinding takes back later taps. Saved when the last line is tapped.
- Both are stored per track id in `~/Library/Application Support/lyricpip/songs.json`.

## Fallbacks
Synced → plain (scrollable, no highlight) → "instrumental" → "no lyrics found".
Spotify not running / stopped → idle message.

## Controls
Header buttons: previous / play-pause / next (via `osascript`) · ⌥⌘L toggle · drag anywhere to move · click a timed line to jump there · `[` `]` nudge · T tap to sync · X button or Esc hide · Q quit.

## Testing
Unit tests for LRC parsing, osascript output parsing and title cleaning. Window/hotkey verified manually.
