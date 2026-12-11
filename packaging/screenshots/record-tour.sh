#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# Records a tour of Postnova on the demo profile (fictional mail, calendar
# and contacts; never real mail) and makes the README's GIF. Nothing to
# click: the app plays the tour itself (`SCENES` in src/screenshots.rs) and
# saves its window about 8 times a second.
#
#     packaging/screenshots/record-tour.sh [output.gif]
#
# Needs Docker, and ffmpeg: the system's, or the one in the GPU Screen
# Recorder Flatpak (com.dec05eba.gpu_screen_recorder). The demo runs
# beside a Postnova that is already open; its window shows for about 40
# seconds. Environment: WIDTH (of the GIF, 900) and FPS (12).
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
gif=$(realpath -m "${1:-$repo/resources/demo.gif}")
if command -v ffmpeg >/dev/null; then
  ffmpeg=(ffmpeg)
  work=$(mktemp -d)
else
  # With the real data folder: the demo profile's below would hide apps
  # installed for the user.
  ffmpeg=(env XDG_DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
    flatpak run --command=ffmpeg com.dec05eba.gpu_screen_recorder)
  # The Flatpak sees the home folder but not /tmp.
  work=$(mktemp -d "$HOME/.postnova-tour-XXXXXX")
fi

running() { docker ps --format '{{.Names}}' | grep -qx "$1"; }
# Docker takes connections before the server inside answers: wait for its
# IMAP greeting.
wait_imap() {
  for _ in $(seq 60); do
    python3 -c "import imaplib; imaplib.IMAP4('127.0.0.1', $1).logout()" 2>/dev/null && return
    sleep 1
  done
  echo "no IMAP server answers on port $1" >&2
  exit 1
}

echo "== Demo mail, calendar and contacts"
if ! running pn-demo-greenmail; then
  docker run -d --rm --name pn-demo-greenmail -p 3025:3025 -p 3143:3143 \
    -e GREENMAIL_OPTS='-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users=alex:demo@example.com -Dgreenmail.users.login=email' \
    greenmail/standalone:2.1.2 >/dev/null
  wait_imap 3143
  python3 "$repo/packaging/screenshots/seed_demo.py"
fi
if ! running pn-demo-stalwart; then
  NAME=pn-demo-stalwart IMAP_PORT=3144 SMTP_PORT=3026 HTTP_PORT=18081 SIEVE_PORT=34191 \
    USERS=alex PASSWORD=demo DOMAIN=example.com "$repo/scripts/stalwart-test-server.sh"
  python3 "$repo/packaging/screenshots/seed_dav.py"
fi

echo "== Building Postnova"
(cd "$repo" && cargo build -q && cargo build -q -p mail-core --example demo_account)

# A separate profile with its own keyring name, taken away at the end.
export XDG_DATA_HOME=$work/profile/data XDG_CONFIG_HOME=$work/profile/config \
  XDG_CACHE_HOME=$work/profile/cache XDG_STATE_HOME=$work/profile/state \
  POSTNOVA_KEYRING_SERVICE=io.github.satyakommula96.Postnova.Demo
cleanup() {
  "$repo/target/debug/examples/demo_account" --remove >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT
"$repo/target/debug/examples/demo_account"

echo "== Recording (the demo window plays the tour and closes)"
POSTNOVA_RECORD=$work/frames timeout 300 "$repo/target/debug/cosmic-ext-postnova" >/dev/null 2>&1 || true
frames=$(find "$work/frames" -name 'frame-*.png' 2>/dev/null | wc -l)
if ((frames < 10)); then
  echo "Only $frames frames were saved." >&2
  exit 1
fi

echo "== Making the GIF from $frames frames"
# Each frame lasts until the next one was taken (the ms in its name).
(
  cd "$work/frames"
  echo "ffconcat version 1.0"
  previous=""
  for frame in $(ls frame-*.png | sort); do
    ms=${frame##*-}
    ms=$((10#${ms%.png}))
    if [[ -n $previous ]]; then
      echo "file '$previous'"
      echo "duration $(printf '%d.%03d' $(((ms - previous_ms) / 1000)) $(((ms - previous_ms) % 1000)))"
    fi
    previous=$frame
    previous_ms=$ms
  done
  # The last frame held a moment, and named again: ffmpeg ignores the last
  # duration otherwise.
  echo "file '$previous'"
  echo "duration 1.000"
  echo "file '$previous'"
) >"$work/frames/list.txt"
"${ffmpeg[@]}" -v error -y -f concat -safe 0 -i "$work/frames/list.txt" -vf \
  "fps=${FPS:-12},scale=${WIDTH:-900}:-1:flags=lanczos,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle" \
  "$work/tour.gif"
mv "$work/tour.gif" "$gif"
echo "GIF: $gif ($(du -h "$gif" | cut -f1))"
