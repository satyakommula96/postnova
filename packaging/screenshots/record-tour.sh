#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# Records a short tour of Postnova on the demo profile (fictional mail,
# calendar and contacts; never real mail) and makes the README's GIF.
#
#     packaging/screenshots/record-tour.sh [output.gif]
#
# Needs Docker and the GPU Screen Recorder Flatpak
# (com.dec05eba.gpu_screen_recorder), whose ffmpeg also makes the GIF.
# The demo runs beside a Postnova that is already open.
# Environment: TRIM_START and TRIM_END (seconds cut from the start and
# end of the recording), WIDTH (of the GIF, 900) and FPS (12).
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
gif=$(realpath -m "${1:-$repo/resources/demo.gif}")
videos=$(xdg-user-dir VIDEOS 2>/dev/null || echo "$HOME/Videos")
mkdir -p "$videos"
video=$videos/postnova-tour-$(date +%Y%m%d-%H%M%S).mp4
recorder=(flatpak run --command=gpu-screen-recorder com.dec05eba.gpu_screen_recorder)
ffmpeg=(flatpak run --command=ffmpeg com.dec05eba.gpu_screen_recorder)
ffprobe=(flatpak run --command=ffprobe com.dec05eba.gpu_screen_recorder)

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
profile=$(mktemp -d)
export XDG_DATA_HOME=$profile/data XDG_CONFIG_HOME=$profile/config \
  XDG_CACHE_HOME=$profile/cache XDG_STATE_HOME=$profile/state \
  POSTNOVA_KEYRING_SERVICE=io.github.satyakommula96.Postnova.Demo
app=""
recording=""
cleanup() {
  [[ -n $recording ]] && kill -INT "$recording" 2>/dev/null || true
  [[ -n $app ]] && kill "$app" 2>/dev/null || true
  "$repo/target/debug/examples/demo_account" --remove >/dev/null 2>&1 || true
  rm -rf "$profile"
}
trap cleanup EXIT
"$repo/target/debug/examples/demo_account"

"$repo/target/debug/cosmic-ext-postnova" >/dev/null 2>&1 &
app=$!
sleep 6

cat <<'EOF'

== Ready. The demo Postnova window is open (account alex@example.com).
A tour of about 30 to 40 seconds, for example:
  1. Inbox: open "Re: Q1 roadmap review" and scroll; Reply stays at the top.
  2. Settings (gear) > Chat-style conversations on, back to Mail: the same
     conversation as chat bubbles, with a reply box at the bottom. Turn it
     off again afterwards if you like.
  3. Open "Issue 42" (a rich newsletter), then the "Design review" invitation.
  4. Search: from:jonas
  5. ☰ hides and shows the folders.
  6. Calendar: Month, Week, Day, then Today.
  7. Contacts: type "lumen" in the search.
  8. New message: start typing "pri" in To and pick Priya.

EOF
read -rp "Press Enter to start recording, then pick the demo Postnova window in the dialog. "
"${recorder[@]}" -w portal -f 30 -o "$video" >/dev/null 2>&1 &
recording=$!
sleep 1
read -rp "Recording. Press Enter to stop. "
kill -INT "$recording"
wait "$recording" || true
recording=""
echo "Video: $video"

echo "== Making the GIF"
length=$("${ffprobe[@]}" -v error -show_entries format=duration -of csv=p=0 "$video")
start=${TRIM_START:-0}
end=$(python3 -c "print(max(0.5, $length - ${TRIM_END:-0} - $start))")
# Videos (where the recording is) is shared with the recorder's sandbox;
# the GIF is made there too and then moved into place.
tmp_gif=$videos/.postnova-tour-$$.gif
"${ffmpeg[@]}" -v error -y -ss "$start" -t "$end" -i "$video" -vf \
  "fps=${FPS:-12},scale=${WIDTH:-900}:-1:flags=lanczos,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle" \
  "$tmp_gif"
mv "$tmp_gif" "$gif"
echo "GIF: $gif ($(du -h "$gif" | cut -f1))"
