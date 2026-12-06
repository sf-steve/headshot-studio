# Headshot Studio

A Rust desktop app that cuts the person out of a headshot, frames them consistently and places them on a branded background. `PLAN.md` holds the design and the milestones; keep it up to date when a decision changes.

Rely on the compiler, lints, tests and real output images for verification, rather than on reading the code by eye.

## Layout

- `crates/core` (`headshot-core`): all image work, with no UI dependencies. `load`, `Segmenter::segment`, `cutout`, `analyse` and `frame` (framing.rs), `compose`, `Backdrop`, `PresetLibrary` (preset.rs: loading, saving, name checks, copying background images into `backgrounds/`), `render` (frame + nudge + compose in one call, used by the app and the CLI; `Quality::Draft` skips edge cleaning for the moving preview), `clean_edges` (refine.rs, edge colour clean-up inside `compose`), `ExportSettings` and `plan_outputs` (export.rs: formats, extra sizes, file names, `settings.json`), `encode_png` and `PngSize` (pngfile.rs: lean full-colour PNGs, or 256 colours through `quantette`; pure Rust on purpose, since `oxipng`'s C library breaks the Windows check), `SharedPresets` and `PresetLibrary::export_shared`/`import_shared` (share.rs: presets and their images in one zip; it reads untrusted files, so keep its checks), the batch helpers `photos_in` and `MaskCache` (batch.rs), and touch-ups (touchup.rs: `Edit` strokes in photo pixels, `apply_edits` at any mask size, `remove_piece`), `PhotoSettings` and `PhotoStore` (photo.rs: what's set for each photo, position and touch-ups, one JSON file per photo in `photos/` beside `presets.json`, named by a stable FNV hash of path, size and modified time, plus `last-batch.json`; the CLI applies them too, `--photo-settings` points elsewhere). `FaceSharpener` (restore.rs: "Sharpen face", GFPGAN toned down by `keep_shape`, giving an enlarged `Reduced` copy with a factor above 1, so framing, nudges and touch-ups stay in the photo's own pixels; the rest of restore.rs is milestone 19's spike). `FaceDetector` (face.rs: YuNet on the CPU, optional; `Subject::with_face` takes a believable face inside the head, and `frame` then sizes the head by eye-to-mouth distance before the neck or width, since hair and collars don't affect it). `Adjust` (adjust.rs: per-photo edge tighten and soften, and the person's brightness and warmth, applied inside `compose` at output size; `measure_cast` reads warmth from the person's near-neutral pixels, never skin, and `even_out_warmth` brings a batch together; brightness is never set automatically; `compose` takes a `Finish` with the circle, quality and adjustments). `render_touch_up` draws the Restore view, with what the mask leaves out shown as a faint grey ghost.
- `crates/cli` (`headshot` binary): a thin command line over `core`.
- `crates/app` (`headshot-studio` binary): the eframe/egui app. It holds no image logic of its own. `steps.rs` is undo and redo of each photo's position, edge, colour and Sharpen face outside touch-up mode (a step ends once the mouse is up and nothing has changed for 0.3s). `touch_up.rs` is the touch-up mode (brushes, undo history, painting on the preview), as a second `impl Studio` block; the worker gets each photo's edits with its requests. The window has two scopes: the left panel is all photos (the list, Even out warmth, Export), the right panel (`inspector.rs`) is the selected photo (Undo and Redo, position, edge, touch-ups, Sharpen face, colour, Copy to other photos, Export this photo), and the top bar holds the preset. Keep controls on the side of the scope they act on. `presets_window.rs` is the preset picker and the Manage presets window (list, editor, sharing).
- `assets/`: the app icon. Edit `icon.svg`, then run `scripts/make-icons.sh` (needs Chrome) to render the committed PNGs and `.ico`. `crates/app/build.rs` builds the `.ico` into the Windows .exe (only when building on Windows), and `package-mac.sh` makes the Mac `.icns`.
- `models/`: ONNX model files, gitignored. Fetch with `scripts/fetch-model.sh [512|portrait|lite]`, which also fetches the YuNet face model (`face_detection_yunet_2023mar.onnx`; `HEADSHOT_FACE_MODEL` overrides it, and the CLI's `--no-faces` turns it off). `scripts/fetch-model.sh sharpen` fetches the face sharpening model (`gfpgan_1.4.onnx`, bundled in releases and listed as Apache-2.0 in the README; optional when building from source; `HEADSHOT_SHARPEN_MODEL` overrides it, and the CLI's `--sharpen-face` sharpens every photo). The 512 model (BiRefNet 512x512, fp16) is the default, then portrait, then lite, whichever is present first; set `HEADSHOT_MODEL=<path>` (app or CLI) or pass `--model` (CLI) to use another. A build moved elsewhere looks in `models/` next to the program.
- `.github/workflows/build.yml`: checks, tests and builds on macOS and Windows on every push. `release.yml`: a `v*` tag builds the Mac app (`scripts/package-mac.sh`) and the Windows zip, both with the models (BiRefNet, YuNet, GFPGAN), onto a draft GitHub Release.
- The repository is public: keep real photos and personal details out of committed files. Personal notes for Claude live in the gitignored `CLAUDE.local.md`.

## Toolchain

Rust is installed through Homebrew's `rustup`, which is keg-only. If `cargo` isn't found, prefix commands with:

```sh
export PATH=/opt/homebrew/opt/rustup/bin:$PATH
```

## Checks

Run all three before calling a change done, and say which ran:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

- For changes that touch files, paths, windows or the model setup, also check the Windows build compiles: `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings` (the target is installed with `rustup target add x86_64-pc-windows-msvc`).
- Fix what a lint reports; don't silence it with `allow`.
- Tests assert relationships ("the head is inside the frame", "the mask is brighter on the right"), not exact pixel values.
- Never delete, weaken or `#[ignore]` a test to make a check pass.
- Non-test code returns errors instead of panicking, except for genuine programmer-error invariants.

## Checking real output

Use the CLI on real photos and look at the resulting PNGs:

```sh
cargo run --release -p headshot-cli -- compose <photos...> --preset navy --out-dir out --mask-cache masks
cargo run --release -p headshot-cli -- batch <folder> --preset navy --out-dir out --mask-cache masks
# several presets, an extra 400px copy, JPEG, a folder per preset:
cargo run --release -p headshot-cli -- batch <folder> -p navy -p "navy circle" --size 400 --format jpeg --folder-per-preset --out-dir out --mask-cache masks
# PNGs reduced to 256 colours (about 70% smaller):
cargo run --release -p headshot-cli -- batch <folder> --preset navy --png smallest --out-dir out --mask-cache masks
cargo run --release -p headshot-cli --example contact_sheet -- sheet.png 5 240 out/*.png
```

Masks are saved the first time and reused after, so re-framing skips the model. Without `--mask-cache` they go to the app's own cache (`~/Library/Caches/Headshot-Studio/masks`), so pass a scratch folder for test photos. Outputs are named `<photo>-<preset>.png` by default (`--name` changes the pattern; extra sizes add `-<w>x<h>`). Look at a contact sheet rather than one image at a time. The output lists each photo with any framing notes ("check: …"), then a summary of what was written, what to check and what failed.

For the app, the UI tests in `crates/app/src/tests.rs` drive the real `Studio` through `egui_kittest` and can save screenshots. Extend the ignored end-to-end test (it needs the model and a folder of at least three photos) rather than launching the window and clicking by hand:

```sh
HEADSHOT_TEST_FOLDER=<folder> HEADSHOT_TEST_OUT=<dir> cargo test --release -p headshot-studio -- --ignored --nocapture
```

The harness fails on widgets without an accessible name, so give every control a label. It also fails on characters the default fonts can't draw (emoji and symbols such as ⚠), which a user would see as blank boxes, so keep UI text to plain characters.

Real headshots stay out of the repo (`test-photos/` and `out/` are gitignored), since they show real people.

## Model

BiRefNet via ONNX Runtime (`ort` 2.0 release candidate; its API moves between RCs, so check the source in `~/.cargo/registry` rather than older docs).

- Input `input_image`, `[1, 3, S, S]` where S is 512 (the default model) or 1024 (portrait, lite): bilinear resize to SxS (aspect ratio is squashed), scale to 0..1, then ImageNet mean/std.
- Output `[1, 1, S, S]` logits: apply a sigmoid, then resize back to the photo's own size.
- `Segmenter` sets `AutoDevicePolicy::PreferCPU` on purpose. `ort`'s default turns on CoreML on macOS, which made loading take about 10 minutes and each photo about 35s. Milestone 5 measured CoreML's other options too (PLAN.md); none beat the CPU. Don't change it without measuring.
- On macOS it registers WebGPU itself (about twice as fast as the CPU), with BiRefNet's 50 large `Split` layers pinned to the CPU and the storage-buffer cache off. Both are needed; see PLAN.md, "GPU inference". If the GPU fails it falls back to the CPU. `HEADSHOT_DEVICE=cpu` forces the CPU, for comparisons.
- The WebGPU build of ONNX Runtime needs `libwebgpu_dawn.dylib` beside each program. `ort` copies it, and `.cargo/config.toml` sets the search path. A "Library not loaded: @rpath/libwebgpu_dawn.dylib" error means that path is missing, for example when a program is copied without the library.
- The mask cache key includes the model, so masks from different models never mix.
- Memory: the target is a peak under 4 GB (colleagues use 8 to 16 GB MacBook Airs). `open` turns off ONNX Runtime's CPU memory arena and memory patterns. With the arena on, memory grew to 13 GB and was never given back. The app's worker unloads the model after 60 idle seconds. With the 512 default the app peaks at about 2.3 GB; the 1024 models peak at 7 to 8 GB because of BiRefNet's decoder (PLAN.md, "Memory"). Measure memory with `/usr/bin/time -l` ("peak memory footprint") or `footprint <pid>`, not only speed. Time the program itself, not `cargo run` or `cargo test`, which only measures cargo. A test binary run directly needs `DYLD_LIBRARY_PATH=target/release`, set inside the time limit wrapper as macOS strips it from `/usr/bin/time`.
- S comes from the model. The `Segmenter` refuses anything that isn't a square BiRefNet export: MODNet, tried for memory, gave wrong masks on the GPU with no error. Check a new model's GPU masks against its CPU masks (`HEADSHOT_DEVICE=cpu`) before trusting it.
- Run anything that does inference with `--release`, or at least give long runs a timeout. A first run that's slow is a bug to investigate, not something to wait out.
