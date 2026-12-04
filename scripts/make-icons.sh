#!/usr/bin/env bash
# Renders the app icon from assets/icon.svg into the files the builds use, which are
# committed so that builds need no SVG renderer:
#
#   assets/icon-mac.png      1024px on Apple's icon grid (a rounded square with margin and
#                            shadow); package-mac.sh turns it into the bundle's .icns
#   assets/icon-square.png   256px, the rounded square alone: the window icon on Windows
#   assets/icon.ico          16 to 256px, built into the Windows .exe
#
# Run it after changing icon.svg. It renders with Google Chrome (set CHROME to another
# Chromium-based browser) and resizes with sips, so it runs on a Mac.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root/assets"
chrome="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# The square version: no shadow, and the view cropped to the rounded square.
sed -e 's/ filter="url(#shadow)"//' -e 's/viewBox="0 0 1024 1024"/viewBox="100 100 824 824"/' \
  icon.svg > "$work/square.svg"

render() { # svg, png: draws the SVG at 1024x1024 on a transparent background
  printf '<html><body style="margin:0"><img src="%s" width="1024" height="1024"></body></html>' \
    "file://$1" > "$work/page.html"
  "$chrome" --headless --disable-gpu --hide-scrollbars --force-device-scale-factor=1 \
    --default-background-color=00000000 --window-size=1024,1024 \
    --screenshot="$2" "file://$work/page.html" 2>/dev/null
  [ -s "$2" ] || { echo "Chrome didn't render $1" >&2; exit 1; }
}

render "$root/assets/icon.svg" icon-mac.png
render "$work/square.svg" "$work/square-1024.png"
sips -z 256 256 "$work/square-1024.png" --out icon-square.png >/dev/null

sizes=(16 24 32 48 64 128 256)
for size in "${sizes[@]}"; do
  sips -z "$size" "$size" "$work/square-1024.png" --out "$work/ico-$size.png" >/dev/null
done

# An .ico is a small header and directory followed by the images; Windows Vista and later
# accept PNG images inside it at every size.
python3 -I - "$work" icon.ico "${sizes[@]}" <<'PY'
import struct, sys
from pathlib import Path

work, target, sizes = Path(sys.argv[1]), sys.argv[2], [int(s) for s in sys.argv[3:]]
images = [(work / f"ico-{s}.png").read_bytes() for s in sizes]
out = struct.pack("<HHH", 0, 1, len(images))
offset = 6 + 16 * len(images)
for size, data in zip(sizes, images):
    side = 0 if size >= 256 else size  # 0 means 256
    out += struct.pack("<BBBBHHII", side, side, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
Path(target).write_bytes(out + b"".join(images))
PY

ls -l icon-mac.png icon-square.png icon.ico
