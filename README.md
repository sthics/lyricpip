# lyricpip

A small floating window that shows the lyrics of whatever Spotify is playing, in time with the music. For macOS.

<p>
  <img src="docs/images/lyrics.png" width="400" alt="The popup showing lyrics, with the current line large and the rest small">
  <img src="docs/images/controls.png" width="400" alt="The popup on hover, with the song's name, a heart and playback buttons along the bottom">
</p>

<sub>The songs, lyrics and covers in these pictures are made up.</sub>

- Follows the song line by line, and stays on top of your other windows
- Takes its colours from the album cover
- Opens and closes with Spotify
- Click a line to jump to it
- Play, pause, skip, and add to Liked Songs without leaving what you're doing
- Fix lyrics that are early or late, or time untimed ones yourself by tapping along to a few lines
- Sleeps while Spotify is closed, the popup is hidden or the song is paused

## Install

You need macOS, the Spotify desktop app and a current stable [Rust](https://rustup.rs). It has only been tried on macOS 15 with Apple silicon.

```sh
git clone https://github.com/sthics/lyricpip.git
cd lyricpip
./scripts/install.sh
```

This builds lyricpip, starts it, and has it start at login. It stays hidden until Spotify opens. The first time, macOS asks whether lyricpip may control Spotify. It needs that to see what's playing.

To update, run `git pull` and then the script again. To remove it, run `./scripts/install.sh --uninstall`.

## Use

| | |
|---|---|
| Show or hide | <kbd>⌥</kbd><kbd>⌘</kbd><kbd>L</kbd> from any app |
| Song name and controls | Point at the popup |
| Jump to a line | Click it |
| Move the window | Drag it |
| Show lyrics earlier or later | <kbd>[</kbd> or <kbd>]</kbd>, half a second at a time |
| Time the lyrics yourself | <kbd>T</kbd> |
| Hide | <kbd>Esc</kbd>, <kbd>Q</kbd> or the X |

For the single keys, click the popup first so it has the keyboard.

### Timing lyrics yourself

Some songs only have untimed lyrics. Choose **Tap to sync them**, then click each line as you hear it start, or press <kbd>Space</kbd> when the large one starts. Two lines are enough, and a few spread across the song work better. Press **Done** and the rest is estimated. If it drifts later, press <kbd>T</kbd> and set another line.

## Liked Songs

Lyrics and playback work without any account setup. The heart uses Spotify's Web API, so it needs a Spotify app of your own. Spotify requires the app's owner to have Premium.

1. Create an app in the [Spotify dashboard](https://developer.spotify.com/dashboard) with the Web API enabled, and add `http://127.0.0.1:8080/callback` as a redirect URI.
2. Put its client ID in `~/Library/Application Support/lyricpip/spotify.json`. You don't need the client secret.

   ```json
   { "client_id": "your client ID" }
   ```

3. Run `~/.cargo/bin/lyricpip --sign-in` and approve it in your browser.

Spotify ends sign-ins after six months, so you'll need to do the last step again then.

## What leaves your Mac

- The title, artist, album and length of each song go to [LRCLIB](https://lrclib.net) to find its lyrics.
- Album covers come from Spotify's image servers.
- If you set up the heart, Spotify is asked whether each song is liked.

Your sign-in and song timings stay in `~/Library/Application Support/lyricpip`.

## How it works

It's written in Rust, with the window drawn by a web view ([tao](https://github.com/tauri-apps/tao) and [wry](https://github.com/tauri-apps/wry)). The [design notes](docs/plans/2026-12-19-lyricpip-design.md) have the details.

```sh
cargo test                 # no network or Spotify needed
cargo test -- --ignored    # also checks against your own Spotify; only reads
```

Lyrics come from LRCLIB's volunteers. lyricpip isn't affiliated with Spotify.

## License

[MIT](LICENSE)
