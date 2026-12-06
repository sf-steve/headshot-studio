# Headshot Studio

A desktop app for consistent, on-brand headshots. Add a folder of photos and it cuts each person out of their background, frames them all the same way, and places them on your brand's colour, gradient or image. Then it exports the lot.

- Runs entirely on your computer: photos never leave it.
- Frames every photo alike (the same head size and space above the head), with a quick drag to adjust any one of them.
- Edge controls that clear the faint fringe around hair, for every photo at once.
- Brightness and warmth for each person, and "Even out warmth" across a batch, measured on white and grey clothing rather than skin.
- Touch-up brushes for the odd stray hair or bit of background: erase it, bring back what the cut-out missed, or click a stray piece to remove it.
- *Sharpen face* for small or soft photos: sharper eyes, lashes and teeth that still look like the person, with a before and after.
- Presets for each look: size, square or circle, background, framing. Share them with colleagues as one file.
- Exports PNG or JPEG, in several presets and sizes at once. PNGs can be reduced to 256 colours, like TinyPNG, for files about 70% smaller.

## Download

Get the latest version from the [Releases page](https://github.com/sf-steve/headshot-studio/releases).

- **Mac** (Apple Silicon, macOS 13.4 or later): download the `mac.zip`, unzip it, and move **Headshot Studio** to Applications.
- **Windows** (64-bit Windows 10 or 11): download the `windows.zip`, unzip it, and run **Headshot Studio.exe**. Keep the `models` folder beside it.

### The first time you open it

The app isn't signed by a registered developer, so your computer asks before opening it the first time.

- **Mac:** open it once and choose **Done** in the warning. Then go to **System Settings > Privacy & Security**, scroll down, click **Open Anyway** next to Headshot Studio, and confirm.
- **Windows:** when SmartScreen says it protected your PC, click **More info**, then **Run anyway**.

After that it opens normally.

## Using it

1. **Add photos:** use *Add photos…* or *Add folder…*, or drop them onto the window. Finding the person takes about a second a photo on a recent Mac (a few seconds on Windows).
2. **Pick a look:** choose a preset. *Edit*, *New* and *Duplicate* change the size, shape, background and framing, and the preview follows as you go.
3. **Adjust:** photos marked *Check this one* may need a nudge. Drag the preview to move the person, and scroll or pinch to resize. *Touch up* gives brushes to erase or restore parts of the cut-out by hand; zoom in with *100%* or *200%* for fine work. Hold Option to see what's been removed, and check the cut-out on white, black or green to spot stray hair. *Edge* clears a fringe around hair; *Colour* sets brightness and warmth, and *Even out warmth* brings a batch into line. For a small or blurry photo, tick *Sharpen face*, and hold *Hold to see before* to compare. Cmd Z undoes a move or a slider, and Shift Cmd Z redoes it. Each photo's position, adjustments and touch-ups are kept, and *Reopen last photos* brings back the last batch as you left it.
4. **Export:** *Export all…* saves every photo. *Export options…* chooses PNG or JPEG, extra sizes, more presets and how files are named.

To give colleagues your presets, use *Share presets…*, and send them the file to add with *Import presets…*.

## How it works

Background removal uses [BiRefNet](https://github.com/ZhengPeng7/BiRefNet), at 512×512 in half precision, run with [ONNX Runtime](https://onnxruntime.ai). On a Mac it runs on the GPU. The app peaks at about 2.3 GB of memory, and gives the model's memory back after a minute without work. Framing sizes each head by the face, found with [YuNet](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet), and by the head and neck in the cut-out, then places every person the same way. Edge colours are cleaned so hair doesn't keep a halo of the old background. *Sharpen face* enlarges the photo and redraws the face's fine detail with [GFPGAN](https://github.com/TencentARC/GFPGAN), keeping the shape and shading of the person's own face (about a second and a half a photo; the app then peaks at about 2.6 GB).

Built with Claude Code, in Rust: an image engine (`crates/core`), the [egui](https://github.com/emilk/egui) app (`crates/app`), and a command line (`crates/cli`) that does the same work in scripts. [PLAN.md](PLAN.md) records the design and what was measured along the way.

## Building from source

You need [Rust](https://rustup.rs). Then:

```sh
scripts/fetch-model.sh                       # the models, into models/ (473 MB)
scripts/fetch-model.sh sharpen               # the Sharpen face model (340 MB)
cargo run --release -p headshot-studio       # the app
cargo run --release -p headshot-cli -- --help
scripts/package-mac.sh                       # a Mac app and zip, in dist/
```

Pushing a `v*` tag builds the Mac and Windows downloads on GitHub Actions and creates a draft release (`.github/workflows/release.yml`).

## Licence

MIT, see [LICENSE](LICENSE). The models and libraries it includes:

- [BiRefNet](https://github.com/ZhengPeng7/BiRefNet) (by Peng Zheng and others; ONNX export from [onnx-community](https://huggingface.co/onnx-community/BiRefNet_512x512-ONNX)), which cuts people out: MIT.
- [YuNet](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet) (from OpenCV Zoo), which finds faces: MIT.
- [GFPGAN](https://github.com/TencentARC/GFPGAN) 1.4 (by Tencent ARC Lab; ONNX export from [facefusion-assets](https://github.com/facefusion/facefusion-assets)), which sharpens faces: Apache-2.0.
- [ONNX Runtime](https://onnxruntime.ai): MIT.
- [quantette](https://github.com/Ivordir/Quantette), which reduces PNG colours: MIT or Apache-2.0.
