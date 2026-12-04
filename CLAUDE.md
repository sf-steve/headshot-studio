# Headshot Studio

A Rust desktop app that cuts the person out of a headshot, frames them consistently and places them on a branded background. `PLAN.md` holds the design and the milestones; keep it up to date when a decision changes.

Rely on the compiler, lints, tests and real output images for verification, rather than on reading the code by eye.

## Layout

- `crates/core` (`headshot-core`): all image work, with no UI dependencies. `load`, `Segmenter::segment`, `cutout`, `analyse` and `frame` (framing.rs), `compose`, `Backdrop`, and `PresetLibrary` (preset.rs).
- `crates/cli` (`headshot` binary): a thin command line over `core`.
- `crates/app` (`headshot-studio` binary): the eframe/egui app. It holds no image logic of its own.
- `models/`: ONNX model files, gitignored. Fetch with `scripts/fetch-model.sh [lite|portrait]`.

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

- Fix what a lint reports; don't silence it with `allow`.
- Tests assert relationships ("the head is inside the frame", "the mask is brighter on the right"), not exact pixel values.
- Never delete, weaken or `#[ignore]` a test to make a check pass.
- Non-test code returns errors instead of panicking, except for genuine programmer-error invariants.

## Checking real output

Use the CLI on real photos and look at the resulting PNGs:

```sh
cargo run --release -p headshot-cli -- compose <photos...> --preset navy --out-dir out --mask-cache masks
cargo run --release -p headshot-cli --example contact_sheet -- sheet.png 5 240 out/*.png
```

`--mask-cache` saves masks the first time and reuses them after, so re-framing skips the model. Look at a contact sheet rather than one image at a time. The compose output prints each photo's measurements and any notes (`TopCropped`, `NoNeck` and so on).

For the app, the UI tests in `crates/app/src/tests.rs` drive the real `Studio` through `egui_kittest` and can save screenshots. Extend the ignored end-to-end test (it needs the model and a photo) rather than launching the window and clicking by hand:

```sh
HEADSHOT_TEST_PHOTO=<photo.jpg> HEADSHOT_TEST_OUT=<dir> cargo test --release -p headshot-studio -- --ignored --nocapture
```

The harness fails on widgets without an accessible name, so give every control a label.

Real headshots stay out of the repo (`test-photos/` and `out/` are gitignored), since they show real people.

## Model

BiRefNet via ONNX Runtime (`ort` 2.0 release candidate; its API moves between RCs, so check the source in `~/.cargo/registry` rather than older docs).

- Input `[1, 3, 1024, 1024]`: bilinear resize to 1024x1024 (aspect ratio is squashed), scale to 0..1, then ImageNet mean/std.
- Output `[1, 1, 1024, 1024]` logits: apply a sigmoid, then resize back to the photo's own size.
- `Segmenter` sets `AutoDevicePolicy::PreferCPU` on purpose. `ort`'s default turns on CoreML on macOS, which made loading take about 10 minutes and each photo about 35s. Don't remove it without measuring.
- Run anything that does inference with `--release`, or at least give long runs a timeout. A first run that's slow is a bug to investigate, not something to wait out.
