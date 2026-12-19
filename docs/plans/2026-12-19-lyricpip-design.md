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
  condensed type, with song progress along the bottom. Cover, name and controls slide up in a drawer on hover, and
  while there is a notice or tap-to-sync instructions to read.

## Data flow
Nothing polls while Spotify is closed, the popup is hidden, or the song is paused.

1. `mac.rs` passes on what macOS announces: Spotify launching and quitting (`NSWorkspace`), track and
   play/pause changes (Spotify's `PlaybackStateChanged` notification), and the mouse (a tracking area,
   since a window without focus gets no hover events).
2. `watcher.rs`, one thread, owns what's playing. On a change it reads the track with `osascript`, sends
   the page the status first, then starts the lyrics and liked lookups. Playback commands run here too,
   so they stay in order. While a song plays in a visible popup it also asks Spotify for just the
   position once a second, with a direct Apple event, to catch seeks.
3. Lyrics come from LRCLIB `/api/get`, then `/api/search` with a cleaned title. Times are used only from
   a recording within 3s of the same length. Failed lookups retry with backoff while the song is on.
4. `likes.rs`, one thread, runs Liked Songs requests in order; the page ignores answers to older clicks.
5. The page keeps its own clock and sets one timer for the next line or progress step. If macOS ends the
   page's process, it is reloaded and the latest state replayed.

## Timing fixes
- `[` / `]` shift a song's lyrics 0.5s earlier / later.
- `T` (or the button on untimed lyrics) starts tap-to-sync without restarting the song. Space marks the
  big line, or click whichever line is being sung; two or more are enough. Done/Enter saves, Delete
  undoes, Esc cancels. Lines that weren't set are estimated from line length and the pace of those that
  were, and marked `guess` so a later session can refine them. Retiming an already timed song shifts
  the lines after the last one set.
- Both are stored per track id in `~/Library/Application Support/lyricpip/songs.json`.

## Fallbacks
Synced → plain (scrollable, no highlight) → "instrumental" → "no lyrics found".
Spotify not running / stopped → idle message.

## Controls
Header buttons: previous / play-pause / next (via `osascript`) · ⌥⌘L toggle · drag anywhere to move · click a timed line to jump there · `[` `]` nudge · T tap to sync · X button or Esc hide · Q quit.

## Liked Songs
The heart uses the Web API (`/me/library`), the only part that needs a Spotify app. The first click
signs in through the browser with PKCE; the redirect is `http://127.0.0.1:<any port><redirect_path>`, so
the app's dashboard needs a loopback redirect URI with that path (`/callback` unless configured). The client ID,
path and refresh token live in
`~/Library/Application Support/lyricpip/spotify.json` (mode 600), never in the repo.

## Starting with Spotify
`scripts/install.sh` installs the binary and a LaunchAgent that runs `lyricpip --background` at login.
It stays hidden until a Spotify process appears, then shows; it hides when Spotify quits. In this mode
Q hides instead of quitting. A lock file prevents two copies running at once.

## Testing
Unit tests for LRC parsing, osascript output parsing and title cleaning. Window/hotkey verified manually.
