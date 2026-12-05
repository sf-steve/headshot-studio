#!/usr/bin/env bash
# Downloads the models for milestone 19's face restoration spike into models/restore/
# (about 1.3 GB). ONNX exports re-hosted by facefusion-assets; checksums are pinned.
#
# The face finder (YuNet) comes with scripts/fetch-model.sh.
#
# Licences differ (PLAN.md, milestone 19): Real-ESRGAN (BSD) is clear
# for commercial use; CodeFormer is non-commercial only; GPEN has no licence; GFPGAN and
# RestoreFormer++ have Apache code but weights with no stated terms. For evaluation only.
set -euo pipefail

base="https://github.com/facefusion/facefusion-assets/releases/download"
dir="$(cd "$(dirname "$0")/.." && pwd)/models/restore"
mkdir -p "$dir"

while read -r release file sha256; do
  target="$dir/$file"
  if [[ -f "$target" ]] && echo "$sha256  $target" | shasum -a 256 -c --status; then
    echo "have $file"
    continue
  fi
  echo "fetching $file"
  curl -fL --progress-bar -o "$target.part" "$base/$release/$file"
  echo "$sha256  $target.part" | shasum -a 256 -c --status || {
    echo "checksum mismatch for $file" >&2
    rm -f "$target.part"
    exit 1
  }
  mv "$target.part" "$target"
done <<'LIST'
models-3.0.0 gfpgan_1.4.onnx accc4757b26bdb89b32b4d3500d4f79c9dff97c1dd7c7104bf9dcb95e3311385
models-3.0.0 codeformer.onnx 21710e7ab61c82683576c428e9c1b6fe1ed419586b7b39e394c3449c294b550f
models-3.0.0 gpen_bfr_512.onnx d5f066b9068a8b74217f9712e28e875a6144629b108a6f7355acbdb3a2832c54
models-3.0.0 restoreformer_plus_plus.onnx 164818b70d1745da4108a45c9263b05452236d14ac0ffab2202af0ac4a438195
models-3.0.0 real_esrgan_x4_fp16.onnx 223c117884ed92526ba1f89fbc09c663f15786c1049802c1a0ac8895b09a9cbc
LIST
