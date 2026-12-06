#!/usr/bin/env bash
# Builds "Headshot Studio.app" for Apple Silicon Macs, with the GPU library and the models
# inside, and zips it for a release:
#
#   scripts/package-mac.sh        # -> dist/Headshot-Studio-<version>-mac.zip
#
# The app is signed ad hoc (no developer identity): macOS asks the person opening it to
# allow it once, in System Settings > Privacy & Security > Open Anyway. A consistent ad hoc
# signature matters even so: without one, a downloaded app is reported as "damaged".
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
model="models/birefnet-512-fp16.onnx"
face_model="models/face_detection_yunet_2023mar.onnx"
sharpen_model="models/gfpgan_1.4.onnx"
[ -f "$model" ] && [ -f "$face_model" ] || scripts/fetch-model.sh 512
[ -f "$sharpen_model" ] || scripts/fetch-model.sh sharpen

cargo build --release -p headshot-studio

app="dist/Headshot Studio.app"
rm -rf dist
mkdir -p "$app/Contents/MacOS" "$app/Contents/Frameworks" "$app/Contents/Resources/models"
cp target/release/headshot-studio "$app/Contents/MacOS/"
# -L: in target/ the library is a link into ort's download cache; copy the file itself.
cp -L target/release/libwebgpu_dawn.dylib "$app/Contents/Frameworks/"
cp "$model" "$face_model" "$sharpen_model" "$app/Contents/Resources/models/"
cp LICENSE "$app/Contents/Resources/"

# The icon: every size macOS asks for, from the 1024px render (scripts/make-icons.sh).
iconset="dist/AppIcon.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" assets/icon-mac.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" assets/icon-mac.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil --convert icns "$iconset" --output "$app/Contents/Resources/AppIcon.icns"
rm -rf "$iconset"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Headshot Studio</string>
  <key>CFBundleDisplayName</key><string>Headshot Studio</string>
  <key>CFBundleIdentifier</key><string>io.github.sf-steve.headshot-studio</string>
  <key>CFBundleExecutable</key><string>headshot-studio</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.photography</string>
  <!-- The GPU library needs 13.4 (otool -l libwebgpu_dawn.dylib, LC_BUILD_VERSION). -->
  <key>LSMinimumSystemVersion</key><string>13.4</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist" >/dev/null

# Inside out: the library first, then the app around it.
codesign --force --sign - "$app/Contents/Frameworks/libwebgpu_dawn.dylib"
codesign --force --sign - "$app"
codesign --verify --strict "$app"

zip="dist/Headshot-Studio-$version-mac.zip"
ditto -c -k --keepParent "$app" "$zip"
echo "Built $zip ($(du -h "$zip" | cut -f1))"
