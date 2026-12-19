#!/bin/sh
# Installs lyricpip and starts it at login, hidden until Spotify opens. Run again to update.
# To undo: scripts/install.sh --uninstall
set -eu
label=com.sthics.lyricpip
plist="$HOME/Library/LaunchAgents/$label.plist"
domain="gui/$(id -u)"

stop() {
  launchctl bootout "$domain/$label" 2>/dev/null || true
  # Only this user's copy: someone else on this Mac may be running their own.
  pkill -U "$(id -u)" -x lyricpip 2>/dev/null || true
  tries=0
  while pgrep -U "$(id -u)" -x lyricpip >/dev/null; do
    tries=$((tries + 1))
    if [ "$tries" -gt 50 ]; then echo "lyricpip won't quit. Quit it yourself and try again." >&2; exit 1; fi
    sleep 0.1
  done
}

if [ "${1:-}" = "--uninstall" ]; then
  stop
  rm -f "$plist"
  cargo uninstall lyricpip
  data="$HOME/Library/Application Support/lyricpip"
  rm -f "$data/spotify.json" "$data/spotify.json.tmp"
  echo "Removed, along with the Spotify sign-in. Your song timings are still in $data/songs.json"
  exit
fi

cd "$(dirname "$0")/.."
cargo install --quiet --locked --path .
bin="${CARGO_HOME:-$HOME/.cargo}/bin/lyricpip"
stop
mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs"
cat > "$plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$label</string>
  <key>ProgramArguments</key><array><string>$bin</string><string>--background</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>Crashed</key><true/></dict>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardErrorPath</key><string>$HOME/Library/Logs/lyricpip.log</string>
</dict></plist>
PLIST
launchctl bootstrap "$domain" "$plist"
echo "Installed. lyricpip now opens with Spotify."
