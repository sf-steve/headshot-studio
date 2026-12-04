#!/usr/bin/env bash
# Downloads a BiRefNet ONNX export (MIT licence) into models/.
#
#   scripts/fetch-model.sh            # portrait-tuned full model (default, ~973 MB)
#   scripts/fetch-model.sh lite       # smaller, faster lite model (~224 MB)
#
# Revisions and checksums are pinned so a changed upstream file is caught.
set -euo pipefail

variant="${1:-portrait}"
case "$variant" in
  lite)
    repo="onnx-community/BiRefNet_lite-ONNX"
    rev="de15b22ba131738a16dff04aab8bdf8dc32e3ac1"
    sha256="5600024376f572a557870a5eb0afb1e5961636bef4e1e22132025467d0f03333"
    ;;
  portrait)
    repo="onnx-community/BiRefNet-portrait-ONNX"
    rev="dd7167f6a8b54ff7efc29a4c988938d79866464f"
    sha256="1ba1c8ff5a7bbfadc8d8d13fb11d7be793f91f23d9d466549e37a854f6668f99"
    ;;
  *)
    echo "Unknown variant '$variant'. Use: lite | portrait" >&2
    exit 1
    ;;
esac

root="$(cd "$(dirname "$0")/.." && pwd)"
dest="$root/models/birefnet-$variant.onnx"
mkdir -p "$root/models"

verify() { [ "$(shasum -a 256 "$1" | cut -d' ' -f1)" = "$sha256" ]; }

if [ -f "$dest" ] && verify "$dest"; then
  echo "Already present: $dest"
  exit 0
fi

url="https://huggingface.co/$repo/resolve/$rev/onnx/model.onnx"
echo "Downloading $repo ($variant) ..."
curl -fL --progress-bar -o "$dest.part" "$url"

if ! verify "$dest.part"; then
  echo "Checksum mismatch for $dest.part" >&2
  exit 1
fi
mv "$dest.part" "$dest"
echo "Saved $dest"
