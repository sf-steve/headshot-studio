#!/usr/bin/env bash
# Downloads a BiRefNet ONNX export (MIT licence) into models/.
#
#   scripts/fetch-model.sh            # 512x512, half precision (default, ~473 MB):
#                                     #   about 2 GB of memory at its peak, ~1s a photo
#   scripts/fetch-model.sh portrait   # portrait-tuned, 1024x1024 (~973 MB): slightly
#                                     #   finer hair, but about 7 GB at its peak
#   scripts/fetch-model.sh lite       # lite, 1024x1024 (~224 MB): more mistakes
#
# If more than one is present, the app uses the first of 512, portrait, lite.
#
# Revisions and checksums are pinned so a changed upstream file is caught.
set -euo pipefail

variant="${1:-512}"
file="model.onnx"
name="birefnet-$variant"
case "$variant" in
  512)
    repo="onnx-community/BiRefNet_512x512-ONNX"
    rev="b0b30aff33d009f6bcd7dacdc3cdcf2f8f42175b"
    sha256="1b254749feb1edf83667a4c9da710cc1962a1980b8d0b2f4432100278c9ac0af"
    file="model_fp16.onnx"
    name="birefnet-512-fp16"
    ;;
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
    echo "Unknown variant '$variant'. Use: 512 | portrait | lite" >&2
    exit 1
    ;;
esac

root="$(cd "$(dirname "$0")/.." && pwd)"
dest="$root/models/$name.onnx"
mkdir -p "$root/models"

# shasum on macOS, sha256sum on Linux and in Git Bash on Windows.
sha256_of() {
  if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}
verify() { [ "$(sha256_of "$1")" = "$sha256" ]; }

if [ -f "$dest" ] && verify "$dest"; then
  echo "Already present: $dest"
  exit 0
fi

url="https://huggingface.co/$repo/resolve/$rev/onnx/$file"
echo "Downloading $repo ($variant) ..."
curl -fL --progress-bar -o "$dest.part" "$url"

if ! verify "$dest.part"; then
  echo "Checksum mismatch for $dest.part" >&2
  exit 1
fi
mv "$dest.part" "$dest"
echo "Saved $dest"
