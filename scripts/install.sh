#!/bin/sh
# Installs lyricpip and starts it at login, hidden until Spotify opens. Run again to update.
# To undo: scripts/install.sh --uninstall
set -eu
label=com.sthics.lyricpip
plist="$HOME/Library/LaunchAgents/$label.plist"
domain="gui/$(id -u)"

stop() {
  launchctl bootout "$domain/$label" 2>/dev/null || true
  pkill -x lyricpip 2>/dev/null || true
  while pgrep -x lyricpip >/dev/null; do sleep 0.1; done
}

if [ "${1:-}" = "--uninstall" ]; then
  stop
  rm -f "$plist"
  cargo uninstall lyricpip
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
