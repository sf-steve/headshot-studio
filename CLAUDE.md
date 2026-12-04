# Headshot Studio

A Rust desktop app that cuts the person out of a headshot, frames them consistently and places them on a branded background. `PLAN.md` holds the design and the milestones; keep it up to date when a decision changes.

Rely on the compiler, lints, tests and real output images for verification, rather than on reading the code by eye.

## Layout

- `crates/core` (`headshot-core`): all image work, with no UI dependencies. `load`, `Segmenter::segment`, `cutout`, `analyse` and `frame` (framing.rs), `compose`, `Backdrop`, `PresetLibrary` (preset.rs), `render` (frame + nudge + compose in one call, used by the app and the CLI; `Quality::Draft` skips edge cleaning for the moving preview), `clean_edges` (refine.rs, edge colour clean-up inside `compose`), and the batch helpers `photos_in`, `OutputNames` and `MaskCache` (batch.rs).
- `crates/cli` (`headshot` binary): a thin command line over `core`.
- `crates/app` (`headshot-studio` binary): the eframe/egui app. It holds no image logic of its own.
- `models/`: ONNX model files, gitignored. Fetch with `scripts/fetch-model.sh [portrait|lite]`. Portrait is the default, with lite used when it's the only one present; set `HEADSHOT_MODEL=<path>` (app or CLI) or pass `--model` (CLI) to use another. A build moved elsewhere looks in `models/` next to the program.
- `.github/workflows/build.yml`: checks, tests and builds on macOS and Windows. Not yet run, because there's no GitHub remote.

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
cargo run --release -p headshot-cli --example contact_sheet -- sheet.png 5 240 out/*.png
```

Masks are saved the first time and reused after, so re-framing skips the model. Without `--mask-cache` they go to the app's own cache (`~/Library/Caches/Headshot-Studio/masks`), so pass a scratch folder for test photos. Outputs are named `<photo>-<preset>.png`. Look at a contact sheet rather than one image at a time. The output lists each photo with any framing notes ("check: …"), then a summary of what was written, what to check and what failed.

For the app, the UI tests in `crates/app/src/tests.rs` drive the real `Studio` through `egui_kittest` and can save screenshots. Extend the ignored end-to-end test (it needs the model and a folder of at least three photos) rather than launching the window and clicking by hand:

```sh
HEADSHOT_TEST_FOLDER=<folder> HEADSHOT_TEST_OUT=<dir> cargo test --release -p headshot-studio -- --ignored --nocapture
```

The harness fails on widgets without an accessible name, so give every control a label. It also fails on characters the default fonts can't draw (emoji and symbols such as ⚠), which a user would see as blank boxes, so keep UI text to plain characters.

Real headshots stay out of the repo (`test-photos/` and `out/` are gitignored), since they show real people.

## Model

BiRefNet via ONNX Runtime (`ort` 2.0 release candidate; its API moves between RCs, so check the source in `~/.cargo/registry` rather than older docs).

- Input `[1, 3, 1024, 1024]`: bilinear resize to 1024x1024 (aspect ratio is squashed), scale to 0..1, then ImageNet mean/std.
- Output `[1, 1, 1024, 1024]` logits: apply a sigmoid, then resize back to the photo's own size.
- `Segmenter` sets `AutoDevicePolicy::PreferCPU` on purpose. `ort`'s default turns on CoreML on macOS, which made loading take about 10 minutes and each photo about 35s. Milestone 5 measured CoreML's other options too (PLAN.md); none beat the CPU. Don't change it without measuring.
- On macOS it registers WebGPU itself (about twice as fast as the CPU), with BiRefNet's 50 large `Split` layers pinned to the CPU and the storage-buffer cache off. Both are needed; see PLAN.md, "GPU inference". If the GPU fails it falls back to the CPU. `HEADSHOT_DEVICE=cpu` forces the CPU, for comparisons.
- The WebGPU build of ONNX Runtime needs `libwebgpu_dawn.dylib` beside each program. `ort` copies it, and `.cargo/config.toml` sets the search path. A "Library not loaded: @rpath/libwebgpu_dawn.dylib" error means that path is missing, for example when a program is copied without the library.
- The mask cache key includes the model, so masks from different models never mix.
- Run anything that does inference with `--release`, or at least give long runs a timeout. A first run that's slow is a bug to investigate, not something to wait out.
