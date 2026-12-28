#!/usr/bin/env bash
# Files sample videos and pictures with the container image and checks that each was
# looked at. Needs docker and a full ffmpeg.
set -euo pipefail
image=${1:-gotcha}
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
chmod 755 "$dir"

make() { ffmpeg -nostdin -v error -y -f lavfi -i testsrc2=size=360x640:rate=15:duration=3 "$@"; }
tone=(-f lavfi -i sine=frequency=440:duration=3)
make "${tone[@]}" -c:v libx264 -pix_fmt yuv420p -c:a aac "$dir/h264.mp4"
make "${tone[@]}" -c:v libx265 -x265-params log-level=none -tag:v hvc1 -pix_fmt yuv420p -c:a aac "$dir/hevc.mp4"
make "${tone[@]}" -c:v libvpx-vp9 -deadline realtime -cpu-used 8 -c:a libopus "$dir/vp9.webm"
make "${tone[@]}" -c:v libaom-av1 -usage realtime -cpu-used 8 -c:a aac "$dir/av1.mp4"
make -c:v libx264 -pix_fmt yuv420p "$dir/silent.mp4"
for kind in jpg png webp; do make -frames:v 1 "$dir/picture.$kind"; done

run() { docker run --rm --network none --read-only --tmpfs /tmp --tmpfs /data:uid=10001,mode=700 --cap-drop ALL "$@"; }
for file in "$dir"/*; do
  name=$(basename "$file")
  run -v "$file:/in/$name:ro" -e LLM_PROVIDER=heuristic -e GEOCODER=false "$image" \
    sh -c "reel-bot add '/in/$name' --caption 'momos in delhi' 2>&1 && test -s /data/thumbs/1.jpg" > "$dir.log" \
    && ! grep -q WARN "$dir.log" || { echo "$name failed"; cat "$dir.log"; exit 1; }
  echo "$name ok"
done
rm -f "$dir.log"

# It is asked for by name, so a change in yt-dlp would show here and not at the first link.
said=$(run "$image" yt-dlp --ignore-config --use-extractors instagram -- https://www.instagram.com/reel/abc/ 2>&1 || true)
grep -q '\[Instagram\]' <<< "$said" || { echo "yt-dlp does not know Instagram: $said"; exit 1; }
echo "yt-dlp ok"
