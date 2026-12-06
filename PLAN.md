# Headshot Studio: plan

A desktop app for stylising speaker headshots: remove the background, place the person on a branded colour, gradient or pattern, frame them consistently, and export. It is written entirely in Rust: an engine library does the inference and compositing, an egui app provides the UI, and a small CLI exposes the same engine headlessly.

It's open source (MIT) at github.com/sf-steve/headshot-studio, and released for Apple Silicon Macs and 64-bit Windows as downloads on GitHub Releases (milestone 9).

Built with Claude Code. Correctness comes from the compiler, strict lints, tests and checking real output images, rather than from reading the Rust by eye. The CLI exists partly so the engine can be run on real photos and its output images checked.

## Stack

- **UI:** egui via eframe. It suits a small tool UI (file list, preset picker, sliders, preview). Everything stays in one language and one toolchain, so the compiler checks the UI too.
- **Rust crates (expected; check current versions and APIs when adding them):**
  - `eframe` / `egui`: the app window and UI
  - `ort`: ONNX Runtime bindings for model inference
  - `image`: decode, resize, composite, encode
  - `ndarray`: tensor shaping between `image` and `ort`
  - `serde` / `serde_json`: presets
  - `clap`: CLI arguments
  - `rfd`: native file and folder pickers
- **Model:** BiRefNet, exported to ONNX (MIT-licensed). Before committing to it:
  - Find a ready-made ONNX export (Hugging Face has community exports; the lite variant is worth trying first for speed).
  - Confirm the input size and normalisation from the model card rather than assuming them. BiRefNet is commonly run at 1024x1024 with ImageNet mean/std, but verify.
  - If it's too slow on CPU, compare against a smaller model. Check each candidate's licence: some popular background-removal models are non-commercial only.

## Workspace layout

A Cargo workspace with three crates. Keep it to these three unless there's a clear reason to split further.

- `crates/core` (`headshot-core`, library): loading images, `segment`, framing, `compose`, presets and export. No UI dependencies, so all of it is testable without a window.
- `crates/cli` (`headshot`, binary): a thin command line over `core`, for example `headshot cutout photo.jpg -o cutout.png`, `headshot compose photo.jpg --preset navy -o out.png` and `headshot batch <folder> --preset navy --out-dir <out>`.
- `crates/app` (`headshot-studio`, binary): the eframe app. It calls into `core` and holds no image logic of its own.

The model file lives in `models/` at the workspace root, fetched by a script and gitignored.

### Checks

These run before any change counts as done:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Fix the code a lint reports rather than silencing it. Tests should assert relationships ("the head is inside the frame", "the top margin grew") rather than exact pixel values.

## Architecture

The `core` crate owns everything that touches pixels, so the preview, the export and the CLI all come from the same code.

- `load(path) -> photo`: decodes the file and applies the EXIF orientation tag. Phone photos are often stored sideways with a rotation flag, and `image` doesn't apply it automatically.
- `segment(photo) -> mask`: runs the model once per photo. Pre-processing resizes to the model's input size; post-processing resizes the mask back to the photo's original size and aspect ratio. Masks are cached on disk (`~/Library/Caches/Headshot-Studio/masks`, shared by the app and the CLI), keyed by a hash of the model (file name and size) and the photo's path, size and modified time, so a photo is segmented once per model and a replaced file isn't served a stale mask.
- `compose(photo, mask, preset, framing, size) -> RGBA image`: a pure function, unit-testable without the model.
- **Preview:** the app keeps a downscaled copy of each photo and its mask (for example 800px on the long edge), made once on load. It runs `compose` on those at preview size on every control change and uploads the result as an egui texture. There's no PNG round trip. While the photo is being moved, the preview is a draft without edge cleaning (about 15ms a frame); on the first frame after it stops, it's redrawn in full (about 55ms).
- **Edge cleaning:** `compose` re-estimates the colour of half-transparent edge pixels, so hair doesn't carry a halo of the old background (see milestone 5). It runs on the visible part after it has been resized to the canvas, so it costs the same at any photo size and the preview matches the export.
- **Export:** the same `compose` call on the full-resolution photo and mask at the preset's output size, written as PNG. A "transparent background" option skips the background layer. A circular crop already needs alpha, so this costs almost nothing.
- **Threading:** inference runs on a background thread so the window stays responsive. Results come back over a channel and the app requests a repaint.

### Framing without a second model

Auto-centring comes from the mask itself, not from face detection:

- **Main subject:** keep only the largest connected region of the mask, so stray blobs don't pull the centre off. This does not split people who touch: the milestone 1 group photo came out as one merged region. Group photos are therefore treated as one subject and centred as a whole, which is acceptable since this app is for individual headshots.
- **Top of head:** the first mask row above an alpha threshold.
- **Neck:** scanning down, the silhouette widens over the head, narrows into the neck, then widens past the head at the shoulders. The neck is the narrowest row in between. On the test photos, real necks measured 72 to 78% of the head's widest row, because collars, ears and hair widen the silhouette there.
- **Horizontal centre:** the centroid of the mask between the top of the head and the neck.
- **Scale (decided in milestone 2):** by **head height**, from the top of the head to the neck, so the head is the preset's `head_size` fraction of the canvas height. Head width, hair included, is the fallback when there's no neck or the top is cut off. It's converted using a median width-to-height ratio of 0.93 (range 0.80 to 1.00 on the test photos).
  - Compared on the test set, head height gave the most even face sizes. Head width was thrown by hairstyles (slicked-back hair came out about 16% too large). Shoulder width varied most with pose and clothing, so it was dropped.
  - Head height's weak spot is a high collar, which pushes the detected neck down and makes the face slightly small.

Edge cases, each reported as a note for the user to check:

- **No neck** (long hair over the shoulders, a high collar): the head's widest row is guessed and the scale comes from head width. This looked right on the long-hair test photo, but it's the least reliable path. If real photos are often wrong here, that's the case for a face detector.
- **Head cropped at the top:** the neck is placed where it would normally be, the scale comes from width, and the photo's cut edge is kept above the canvas so the head never looks flat-topped.
- **Body would float:** the person's lowest row is always treated as a cut, whether it's the photo's edge or a table or desk in front of them. (Milestone 3 found a photo where a table hides the body 7% above the photo's edge.) If that cut would land above the canvas bottom (a tight crop), the person is moved down. If the photo is also cut at the top, the person is enlarged instead, since that's the only way to hide both edges.
- **Several people** (several heads side by side in the head band) are flagged but not corrected.
- **Edge shows:** a cut through the person (a photo edge, or the bottom of the body) lands inside the canvas. This is checked again after every manual nudge, because shrinking or moving the person by hand can reveal an edge that automatic framing kept hidden.

The user can then nudge the result: drag on the preview to move it and scroll to scale, plus sliders for precise values. Add a proper face detector only if this proves unreliable on real photos.

### Presets

A JSON file in the app's config directory, seeded with placeholder brand presets on first run. The app and the CLI read the same file. Each preset has:

- name
- output size (default 1000x1000)
- background: solid hex, linear gradient (two stops and an angle), or a pattern image (tiled or cover-scaled)
- framing defaults: head-top margin and head size
- optional circular crop

Presets were first edited only in a text editor. From milestone 6 the app has a preset editor, and from milestone 8 presets can be shared as a file (both asked for on 2026-12-04).

## Milestones

Each milestone ends in something runnable. Work through them in order and adjust the later ones as the earlier ones teach us things. The riskiest part, the model, comes first.

- [x] **1. Workspace and inference spike.**
  - Run `git init`, create the workspace with the three crates, and add a `CLAUDE.md` that records the checks and the conventions above.
  - Add a script that fetches the model into `models/`.
  - In `core`, implement `load` (with EXIF orientation) and `segment`.
  - Add `headshot cutout photo.jpg -o out.png` to the CLI. It writes the mask and the cut-out RGBA PNG.
  - Check the pre- and post-processing on portrait and landscape photos, then time inference on CPU.

  **Results (2026-12-04, M3 Pro, BiRefNet lite, CPU):**
  - The model loads in about 1.6s, and each photo takes 4 to 8s, including resizing 15 to 18 MP originals.
  - Masks line up on portrait and landscape photos. Hair edges on a plain background are clean at full resolution.
  - `ort`'s default device policy turns on CoreML on macOS. With it, the model took about 10 minutes to load and 35s per photo. `Segmenter` now forces CPU.
  - A group photo comes out as one merged region, and so does a person hugging two dogs. "Keep the largest region" therefore won't isolate a single person in those photos (see framing).
- [x] **2. Compose, framing and presets (CLI only).**
  - Implement `compose` with the three background types, mask-based framing and the circular crop. Load presets.
  - Add `headshot compose photo.jpg --preset <name> -o out.png` and run it across the test set.
  - Add unit tests for `compose` and the framing maths using synthetic masks: a plain head shape, a wide-hair shape, a head cropped at the top, and two people.
  - Compare head width against shoulder width here.

  **Results (2026-12-04):**
  - `headshot compose` supports `--scale-by`, `--transparent`, nudges (`--nudge-x`, `--nudge-y`, `--zoom`) and `--mask-cache <dir>`. The cache reuses saved masks, so re-framing nine photos takes about 1.5s instead of a minute. `headshot presets` lists the presets and where the file lives.
  - Presets are seeded on first run at `~/Library/Application Support/Headshot-Studio/presets.json`, with a generated `patterns/dots.png`. The placeholders are Navy, Sunrise (gradient), Dots (pattern) and Navy circle.
  - A dev tool makes contact sheets: `cargo run --release -p headshot-cli --example contact_sheet -- out.png <columns> <cell> <images...>`.
  - All five ordinary solo portraits found a neck and framed consistently. The long-hair portrait fell back to width and still looked right.
  - The spacesuit, dog and group photos are framed oddly but flagged, which is acceptable for a headshot tool.
  - Open question: on a tight crop, the person is moved down and the head sits low. The alternative is to enlarge them instead. To revisit with real photos.
- [x] **3. The app.** An eframe window:
  - open an image and run `segment` on a background thread
  - pick a preset
  - live preview from the downscaled cache
  - drag and scroll to nudge, plus sliders
  - export a single PNG, optionally with a transparent background

  **Results (2026-12-04):**
  - A worker thread owns the model. It loads the model at startup, then decodes, segments and measures each photo you open, keeping masks in memory keyed by path and modified time.
  - The preview composes a copy with a 1600px long edge at up to 800px, with the same `frame` and `compose` calls as export. A core test checks the preview matches the full-size render.
  - Export renders at full size on its own thread.
  - Photos open from a button or by drag and drop. A "Reload presets" button picks up edits to `presets.json`.
  - Framing notes are shown in plain English, recomputed after each nudge.
  - UI tests drive the real `Studio` through `egui_kittest` (clicks, drags, scrolls, screenshots):
    - a fast test runs with the normal suite;
    - an end-to-end session with the real model runs on request: `HEADSHOT_TEST_PHOTO=<jpg> HEADSHOT_TEST_OUT=<dir> cargo test --release -p headshot-studio -- --ignored --nocapture`.

    The harness also enforces accessible names: the preset picker needed a label.
  - Opening a photo takes about 7 to 8s for an 18 MP JPEG, mostly the model. Reopening it skips the model.
- [x] **4. Batch.**
  - Pick a folder or drop many files, and show a list with a thumbnail per photo. Flag photos where framing couldn't find the top of the head.
  - Apply one preset to all of them, with per-photo nudges, and export everything to an output folder.
  - Add `headshot batch <folder> --preset <name> -o <out>` to the CLI.

  **Results (2026-12-04):**
  - The app holds a list of photos. "Add photos…", "Add folder…" and drag and drop all add to it. Folders are expanded (photos directly inside, sorted, hidden files skipped) and a photo already in the list isn't added twice.
  - The right-hand panel shows a thumbnail per photo in the current preset, with a status: finding the person, ready, adjusted, check this one (any framing note, not just a cut-off head), no person found, or failed with the reason. Up and down arrows move through the list.
  - The preset applies to the whole batch; nudges are per photo. "Export all" picks a folder and writes every photo with a progress bar, then reports what was saved and what failed. A photo that fails doesn't stop the rest.
  - Only small copies (1280px for the preview, 320px for thumbnails) stay in memory. Export reloads each full-size photo, and its mask comes from the disk cache, so a batch doesn't run the model twice or fill memory.
  - Output files are named `<photo>-<preset>.png`, with `-2`, `-3` added when two photos would share a name (`ana.jpg` and `ana.png`).
  - CLI: `headshot batch <folder> --preset <name> --out-dir <out>`, plus `compose` with several photos. Both print each photo's notes, then a summary (written, to check, failed), and exit with an error if any photo failed. The masks are cached by default, so a second run of nine photos takes about 2s.
  - `--scale-by` was removed: head height with the width fallback is the only scaling now.
  - The end-to-end UI test now drives a batch: `HEADSHOT_TEST_FOLDER=<folder of 3+ photos> HEADSHOT_TEST_OUT=<dir> cargo test --release -p headshot-studio -- --ignored --nocapture`. It selects a photo, drags it, checks the other photos kept their positions, switches preset, exports all and counts the files.
  - egui's default fonts have no emoji or symbols such as ⚠: they draw as blank boxes, and the test harness fails on them. UI text sticks to plain characters.
- [x] **5. Stretch.**
  - GPU execution providers in `ort`: CoreML on macOS, DirectML on Windows. Measure against plain CPU before assuming a win. In milestone 1, CoreML with default settings was much slower than CPU (see above). It may do better with explicit options, such as GPU only rather than the Neural Engine, or a cached compiled model.
  - Compare the portrait-tuned BiRefNet (`scripts/fetch-model.sh portrait`, about 973 MB) against lite for quality and speed.
  - A Windows build, unsigned is fine, either on a Windows machine or via a GitHub Actions matrix.
  - Edge refinement if hair looks rough: mask feathering, or a light decontamination pass to remove the old background's colour fringe. Upscaling the model's mask to full resolution is where soft hair edges will show first.

  **Results (2026-12-04, M3 Pro, macOS 15.7):**
  - **CoreML is not worth it for BiRefNet; stay on CPU.** CPU takes about 6.5s per 1024x1024 inference with lite. The CoreML options measured:
    - The MLProgram format, on any compute units, fails to compile one of BiRefNet's convolutions ("Required param 'pad' is missing").
    - The NeuralNetwork format on CPU and GPU loads in 6.5s, but one inference ran for more than 4.5 minutes without finishing.
    - The default (all units) was about 35s per photo after a 10-minute load (milestone 1).

    The CPU thread count made no consistent difference (5, 8 or 11 threads against the default), so the default stays. The macOS ONNX Runtime build always includes CoreML, so trying it again only needs `ort`'s `coreml` feature.
  - **DirectML** couldn't be measured without a Windows machine. The default Windows ONNX Runtime build includes it, so it's a later experiment with `ort`'s `directml` feature.
  - **Portrait model against lite** (12 test photos):
    - Speed: about 12.5s per photo against 7s.
    - Size: 973 MB against 224 MB.
    - The masks agree on all but 0.3 to 1% of the person's pixels, except the spacesuit (4%) and one photo with a table (2%).
    - Where they differ, portrait is right every time. Lite dropped an arm behind a shuttle model, kept a dark table, left a red patch of background next to a dog, and punched holes in a helmet.
    - Hair is about equal; portrait's edges are slightly softer.

    Since masks are cached, the extra 5s is paid once per photo, so **portrait became the default** after milestone 5. (Later replaced by the 512 model for memory; see "Memory".) Lite is used if it's the only model present; `HEADSHOT_MODEL=<path>` (or the CLI's `--model`) picks either.
  - **Edge cleaning:** hair didn't look rough, but light backgrounds left a pale outline around dark hair on dark presets (clearest on curly hair against a white studio wall). `refine.rs` now cleans the colour of half-transparent pixels with blur fusion (Forte and Pitié, "Approximate Fast Foreground Colour Estimation", ICIP 2021). The pale outline is gone and a blue tint on stray hairs from a blue backdrop is reduced. Only edge pixels change (about 1% of the canvas); opaque ones are untouched.
    - Cost: about 40ms per 1000px picture. Export always cleans. The preview skips cleaning while the photo is moving and redraws in full when it stops (`Quality::Draft` and `Quality::Final`).
  - **Model lookup:** `default_model_path` now tries, in order, `HEADSHOT_MODEL`, then a `models` folder next to the program, then the repository's `models/` (portrait first in each, then lite). A copied or Windows build can carry its model with it.
  - **Fix:** the mask cache now includes the model in its key. Before this, switching models would have reused the other model's masks.
  - **Windows:** the workspace type-checks and passes clippy for `x86_64-pc-windows-msvc` from this Mac (`rustup target add x86_64-pc-windows-msvc`, then `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings`). Linking a Windows program on a Mac needs Microsoft's C runtime and SDK, so `.github/workflows/build.yml` does the real build:
    - On macOS and Windows it runs fmt, clippy and the tests, builds release, and keeps the programs as a download.
    - Not yet run, because the repository has no GitHub remote.
    - The model isn't included: put it in a `models` folder next to the programs.

- [x] **6. Preset editor and image backgrounds.**
  - "New", "Duplicate", "Edit" and "Delete" in the Look section. Editing swaps the left panel for the preset's fields, and the preview and thumbnails follow every change. "Save" writes `presets.json`; "Cancel" puts the preset back as it was.
  - Fields:
    - name (must be filled in and unique)
    - width and height
    - shape: rectangle or circle
    - background: colour, gradient (two colours and an angle), or image
    - framing: space above the head and head size
  - An image background is any JPEG or PNG, shown "Repeated" (tiled) or "Filling the canvas" (cover). The file is copied into a `backgrounds` folder beside `presets.json`, so presets never point into someone's Downloads folder and can be shared later. Images with the same name but different contents get a new name rather than overwriting.
  - `presets.json` is written to a temporary file and then renamed, so a crash can't leave half a file. In the file, the existing `"pattern"` type stays as it is, so old files still load.
  - Core work, with tests:
    - `PresetLibrary::save` round-trips
    - name checks
    - copying an image in and avoiding a clash
  - UI tests: create, edit, cancel, save and reload a preset, checking the preview changes.

  **Results (2026-12-04):**
  - The Look section has Edit, New, Duplicate and Delete:
    - New starts from a plain dark colour.
    - Duplicate copies the selected preset as "<name> copy", placed right after it.
    - Delete asks first, and the last preset can't be deleted.
  - While editing, the left panel shows only the editor. Changes apply to the preview and thumbnails as they're made, drawn as quick drafts while a slider or colour is being dragged.
  - Colours have a picker and a hex field. Switching between colour, gradient and image carries the colour across and remembers the last image, so trying a colour doesn't lose a chosen image.
  - A newly chosen image fills the picture; "Repeat" tiles it instead.
  - Names are trimmed and must be unique ignoring case. A clash keeps the editor open with "Another preset already has this name." and writes nothing.
  - Core: `PresetLibrary::save`, `name_problem`, `unused_name` and `import_background`. The last refuses files that aren't images, reuses an identical file, and names a different file with the same name `brand-2.png`.
  - Five new UI tests drive the editor through its labels: cancel, save to disk, new and duplicate with a name clash, delete, and image backgrounds. The end-to-end session now also edits the preset with the real model and screenshots it with a gradient and with an image.
  - Not done: images left behind when an edit is cancelled, or by a deleted preset, stay in `backgrounds`. They're small, and removing files a colleague's shared preset might use felt riskier than keeping them.
- [x] **7. Export options.** Remembered between runs in `settings.json` beside `presets.json`:
  - Format: PNG, or JPEG with a quality slider (default 90). JPEG has no transparency, so circle crops and transparent exports are filled with a chosen colour (white by default).
  - Several presets at once: tick the presets to export with, defaulting to the one on screen. Each photo keeps its own position in every preset, since positions are relative to the canvas.
  - Extra sizes: besides the preset's own size, any number of extra sizes given as a long edge in pixels (such as 2000 for print or 200 for an avatar). Each is rendered at that size, not scaled down from another export.
  - File naming: a pattern built from `{photo}`, `{preset}` and `{size}`, default `{photo}-{preset}`. Extra sizes add `-{size}` when the pattern doesn't contain `{size}`. There's an option to put each preset in its own folder. Name clashes still get `-2`, `-3`.
  - "Export this photo…" asks for a file name when there's one output and a folder otherwise.
  - Core work, with tests:
    - working out the list of files a batch will write, as a pure function
    - JPEG encoding with the fill
  - The CLI gets matching `--format`, `--quality`, `--size`, `--name` and repeatable `--preset` options, so real exports can be checked from the command line.

  **Results (2026-12-04):**
  - The options live in an "Export options…" window, so the left panel stays short. Under the export buttons, one line says what an export will write, such as "JPEG at quality 90, 2 presets, 2 sizes, a folder per preset".
  - The window shows an example file name for the selected photo. A size that isn't a number, a size out of range (16 to 10,000), a pattern without `{photo}`, or an unknown part such as `{date}` shows the reason and greys out the export buttons.
  - Settings are saved to `settings.json` when the mouse is let go, not on every step of a slider. A file that can't be read falls back to the defaults and says so. Settings written before a field existed still load.
  - Presets ticked under "Also export with" are kept by name. One renamed or deleted since is skipped.
  - The worker loads each photo and its mask once, then renders every preset and size from them. The message counts images: "Saved 16 images to …".
  - Core: `ExportSettings`, `plan_outputs` (every file a batch writes, never two with the same name, ignoring case), `ExportNames`, `save_image` and `flatten`. `OutputNames` is gone. Characters Windows or macOS refuse in file names are replaced with `-`.
  - CLI: `--preset` can be repeated, plus `--format png|jpeg` (defaults to the `-o` file's extension), `--quality`, `--fill`, repeatable `--size`, `--name` and `--folder-per-preset`. `-o` refuses a request that would make more than one file.
  - Checked by eye: 4 photos with Navy and Navy circle, at their own size and 400px, as JPEG. The circles get white corners, and the small copies are framed exactly like the full-size ones.
  - Tests:
    - Eight core tests cover naming, clashes, sizes, patterns, the settings file, and JPEG and PNG encoding.
    - Three new UI tests cover settings kept across a restart, problems blocking export, and unreadable settings.
    - The end-to-end session now also exports JPEGs with two presets, a 300px copy and a folder per preset, and counts the files.
- [x] **8. Sharing presets.**
  - "Export presets…" writes one `.zip` holding `presets.json` and the background images it uses.
  - "Import presets…" adds a colleague's zip. A preset with the same name as one already there replaces it, after a confirmation that lists which ones. Its images are copied into `backgrounds`, renamed if they'd clash.
  - Import reads only `presets.json` and the image files the presets name, using bare file names, so a crafted zip can't write anywhere else. It checks everything before changing anything.
  - Tests: export then import round-trips; replacing by name; a clashing image is renamed; a zip with a path such as `../x` is refused.

  **Results (2026-12-04):**
  - "Share presets…" and "Import presets…" sit under "Reload presets". Sharing writes `headshot-presets.zip`:
    - `presets.json`, with every image background rewritten to `backgrounds/<name>`
    - the images themselves: an image used twice is stored once, and two different images with the same name get numbered names
  - Import adds new presets at the end and replaces same-named ones (ignoring case) in place. If anything would be replaced it first says "Importing replaces your presets: …", with "Replace them" and "Don't import". Afterwards it reports "Imported 5 presets (1 new, 4 replaced)". The preset on screen is redrawn if it was replaced.
  - Reading a shared file trusts nothing:
    - It reads only `presets.json` and the images its presets name, and only as `backgrounds/<bare name>`. It refuses `../x.png`, `backgrounds/../../x.png`, absolute paths, nested folders and hidden files.
    - Each file inside may unpack to at most 64 MB, and each image must decode.
    - Presets need names that are unique (ignoring case), canvas sizes from 16 to 10,000 pixels, and at most 500 presets.
    - All of this is checked before anything is written. Images are then written under names chosen here, inside our own `backgrounds` folder, never over a different image. The presets file is only replaced once the new list has been saved.
  - The `zip` crate (MIT) is used with only its pure-Rust deflate, so there are no C libraries for the Windows build. Files inside the zip are dated 1980, as the crate's date support is left off. That's cosmetic.
  - Tests:
    - Five core tests: a round trip with images, replacing in place, an image clash, eight kinds of bad file (none of which write anything), and the name rule.
    - Two UI tests: one person edits and shares, another imports, first declining and then replacing; and a file that isn't shared presets.
    - The end-to-end session shares and re-imports and screenshots the confirmation. That screenshot caught the three buttons overflowing the panel, so Share and Import now have their own row.
- [ ] **9. Public repository and releases (2026-12-04).**
  - Before the first push, the commits were given a GitHub noreply address as author. Personal notes for Claude live in a gitignored `CLAUDE.local.md`.
  - MIT licence, README with download and first-launch steps, licence and repository fields in every `Cargo.toml`.
  - `scripts/package-mac.sh` builds `dist/Headshot Studio.app` and zips it (417 MB, mostly the model). The bundle holds:
    - the program in `Contents/MacOS`
    - the GPU library in `Contents/Frameworks`, found through a third search path
    - the model in `Contents/Resources/models`, which `default_model_path` now checks
    - an `Info.plist` with a minimum of macOS 13.4, which the GPU library needs
    - an ad hoc signature, so a downloaded copy is "unidentified developer" (Open Anyway) rather than "damaged"
  - Checked:
    - The command-line tool, run from inside a copy of the bundle outside the repo, loaded the model from `Resources` and ran on the GPU.
    - The app opened from the unzipped release with a valid signature.
  - Windows release builds are windowed programs, with no console window behind them.
  - `.github/workflows/release.yml`: pushing a `v*` tag builds both downloads, each with the model fetched by its pinned checksum, and puts them on a draft release with first-launch notes. Run by hand, it builds them as artifacts only.
  - On GitHub:
    - The first cloud build passed on macOS and Windows: formatting, clippy, every test and a release build. It was the first time the Windows build was compiled and tested for real rather than only checked with clippy, and nothing needed fixing.
    - A hand-started release run built both zips. The Windows one (436 MB) holds `Headshot Studio.exe`, `DirectML.dll` (ONNX Runtime's GPU library for Windows, which the build links), `LICENSE` and `models/`. The Mac one holds the bundle described above.
    - GitHub warned that the actions ran on Node 20, so they were moved to their current versions, which run on Node 24.
  - App icon (chosen from five concepts): a person half on the grey-and-white checkerboard that stands for a removed background and half on brand blue, with a before-and-after slider between them.
    - `assets/icon.svg` is the source. `scripts/make-icons.sh` renders it with Chrome into committed files, so builds need no SVG renderer: `icon-mac.png` (1024px on Apple's grid, with margin and shadow), `icon-square.png` (256px) and `icon.ico` (16 to 256px).
    - Mac: `package-mac.sh` makes `AppIcon.icns` with `sips` and `iconutil` and names it in `Info.plist`. Finder showed it on the rebuilt app.
    - Windows: `crates/app/build.rs` builds `icon.ico`, the product name and the copyright into the .exe with the `winresource` crate (MIT). It needs Microsoft's resource compiler, so it runs only when building on Windows; checking the Windows build from a Mac skips it.
    - The running window gets the icon from a PNG built into the program (the Mac one on a Mac, the square one elsewhere). A test checks it decodes as a square with transparent corners.
  - Still to do: check the Windows .exe shows its icon, then publish the draft release made by the `v0.1.0` tag.
  - Later: Mac signing and notarisation with a Developer ID Application certificate (made by the Apple account's Account Holder) and an App Store Connect API key, as repository secrets.

### Round two (asked for on 2026-12-04)

Four improvements, built in this order on the `enhancements` branch, one commit each, merged into `main` when reviewed. The preview comes first because the touch-up brushes need zoom to work precisely.

- [x] **10. A sharp preview that shows its zoom.**
  - Why it looks blurry today:
    - The preview is rendered 800 pixels across, then stretched to fit the panel. On a Retina screen the panel is about 1,400 real pixels wide.
    - It's drawn from a copy of the photo reduced to 1,280 pixels, so a tight crop of a large photo is enlarged before it's even drawn.
    - So the blur is partly real, and nothing says how big the picture is shown.
  - Plan:
    - **Real pixels:** render the preview at the size it's shown, in screen pixels, up to the preset's own size. Above 100% it's enlarged with sharp, square pixels (no smoothing), so hair edges can be inspected.
    - **Full detail:** the worker loads the selected photo at full size, with its cached mask. The reduced copy is still used for drafts while dragging, so moving stays smooth. Only one full-size photo is held at a time.
    - **Zoom controls:** a bar above the preview with Fit, 100% and 200% buttons, - and +, and a readout such as "Fit (68%)". Here 100% means one exported pixel to one screen pixel, so on a Retina screen a 1000-pixel picture is shown 500 points wide. Keyboard: Cmd+0 for Fit, Cmd+1 for 100%, Cmd+plus and Cmd+minus.
    - **Panning:** zoomed in past Fit, scroll pans the view and pinch zooms it. Dragging still moves the person, and the Size slider still resizes them; at Fit, scroll and pinch resize as now. The hint under "Position" says which applies.
  - Tests: the zoom readout and buttons; Fit keeps the whole picture visible; at 100% the drawn size in screen pixels equals the preset size; zoomed in, scrolling pans rather than resizing.

  **Results (2026-12-05):**
  - On a Retina MacBook the preview panel is wider than a 1000-pixel preset, so Fit enlarges the picture. The readout now says so: "Fit (138%)" in the end-to-end session. 100% shows it 500 points across, and above 100% each pixel is a sharp square.
  - The preview is rendered at its on-screen size in real pixels, up to the preset's size (it was always 800).
  - The worker loads the selected photo and its mask at full size. A request for that copy goes ahead of anything else waiting, and only the latest one counts, so selecting a photo during a big batch still sharpens it at once. Drafts while dragging or resizing the window still use the 1,280-pixel copy.
  - egui's own Cmd + and Cmd - (which zoom the whole window) are turned off, so they zoom the preview instead.
  - The checkerboard behind transparent pictures only paints the visible part, so 800% stays quick.
  - Tests: two UI tests on a Retina-scale window (sizes at Fit and 100%, the readout, + and -, Cmd 0; scrolling pans when zoomed and resizes when fitted), and one worker test of the request order. The end-to-end session now runs at Retina scale, waits for the full-size copy, and screenshots Fit and 200%. Its peak memory is 2.4 GB (2.3 GB before), as only one full-size photo is held.

- [x] **11. Export sizes you can see.**
  - "Extra sizes" exists, but only as a text field inside Export options, so it's easy to miss.
  - Plan:
    - The side panel's Export section lists the sizes as tick boxes: the preset's own size always, plus common sizes (2000, 600, 400, 300 and 150 on the long edge) and any others typed in.
    - Each shows its real width and height for the current preset (for example "300 x 400" for a portrait preset).
    - An "Other size…" field adds a custom size to the list. The setting is still `extra_sizes` in `settings.json`, so the CLI's `--size` is unchanged.
    - The summary line and "Export all (N)" count the files that will be written.
  - Tests: ticking a size adds it to the settings and the file count; a custom size is validated as now.

  **Results (2026-12-05):**
  - The Export section shows:
    - "Sizes", with the preset's own size as a greyed, always-ticked box ("1000 x 1000 (the preset's size)")
    - 2000, 600, 400, 300 and 150 as tick boxes side by side, plus any added sizes. Each is labelled with its real width and height for the preset on screen, such as "240 x 300" on an 800 x 1000 preset.
    - "Other size" with an Add button (or Enter). Bad entries are refused with the reason and nothing changes, so a half-typed size no longer blocks export.
  - The text field in Export options is gone; that window now says where sizes are chosen. `extra_sizes` in `settings.json` and the CLI's `--size` are unchanged.
  - The summary ends with the number of files an export will write, such as "JPEG at quality 90, 2 presets, 2 sizes, a folder per preset (16 files)".
  - A first layout as a single column pushed the Export buttons off a MacBook-sized window (seen in an end-to-end screenshot), so the sizes wrap side by side.
  - The summary no longer loads other presets' background images to count them. It used to do that on every frame whenever such a preset was ticked.
  - Tests: one UI test adds sizes through Other size, including refusals and the real shape on a portrait preset. The settings-remembered test ticks sizes. The end-to-end session ticks 300 x 300 and checks the file count before exporting.

- [x] **12. Smaller PNGs.**
  - TinyPNG's big saving (2 MB to 500 KB on one headshot) comes from reducing the picture to at most 256 colours, with dithering so gradients don't band. A lossless squeeze alone usually saves 10 to 30%.
  - First plan: an export option "PNG size" with Standard, Smaller (lossless, with `oxipng`) and Smallest (fewer colours, then `oxipng`). Libraries had to be MIT-compatible and keep the Windows build working. `libimagequant`, which pngquant is built on, is GPL, so it was out.

  **Results (2026-12-05):** measured on 16 exports (4 test photos x Navy, Sunrise, Dots and Navy circle, plus two with a transparent background), in a throwaway program outside the repository.
  - **Lossless:**
    - `oxipng` saved 17% on opaque pictures (854 to 710 KB, about 0.2 s each), but it builds `libdeflate`, a C library, which can't be compiled for Windows from the Mac (the same reason `zip` uses pure-Rust deflate). So it isn't used.
    - The `png` crate alone, with its fdeflate encoder, gets close at almost no cost: writing RGB when nothing is transparent saved 13% (854 to 743 KB in 3 ms). zlib levels 3 to 9 were all larger and slower.
    - For circles, the hidden colour behind transparent pixels is made uniform: each takes the nearest visible colour in its row. That saved 15% (543 to 463 KB, beating `oxipng`'s 516). Using the nearest colour rather than black keeps programs that resize without regard to transparency from drawing dark edges.
    - Both are free and change nothing visible, so every PNG is now written this way, and a separate "Smaller" choice had nothing left to offer. On all 16 exports: 12,072 KB to 10,572 KB (12% smaller).
  - **Fewer colours** (`quantette`, MIT or Apache-2.0, pure Rust):
    - Its k-means with Floyd-Steinberg dithering came closest to the original: average error 0.9 to 1.3 levels out of 255, with smooth gradients and natural skin and teeth at 100%. Its faster Wu method brightened teeth a little.
    - `exoquant` (MIT) handles transparency but left visible speckle in gradients and a pink cast on lips, and was three times slower.
    - `quantette` has no transparency, so for circles and transparent backgrounds the code combines:
      - k-means for solid pixels
      - up to 32 palette entries for soft edge pixels, by k-means on colour and opacity together, premultiplied so distances match what's seen over any background
      - one clear entry

      On the circle that halved `exoquant`'s error (0.99 against 2.11).
    - The palette PNG is written by the `png` crate (unfiltered, zlib level 9). That's about 17% larger than `oxipng` would make it, but still 70% smaller than before: 3,652 KB for the 16 exports, about 65 ms more per file. At 100% the hair against gradients, the dots and the circle edges look the same as full colour.
  - **Choices:**
    - Export options, under PNG: "Full colour" (the default) or "Smallest file"
    - the summary reads "PNG in 256 colours, …"
    - CLI: `--png full|smallest`
    - `settings.json`: `"png_size"`
  - Tests:
    - core: full colour keeps every visible pixel and writes RGB when opaque; hidden pixels take the nearest visible colour; Smallest has at most 256 colours, is smaller, looks the same (average seen error under 3 levels), and keeps clear, solid and soft pixels as they were; a picture with few colours is kept exactly
    - UI: the choice is offered only for PNG and remembered

- [x] **13. Touch-up brushes.** For stray hair, a bit of background the model kept, or something it cut away by mistake.
  - **Tools:** a "Touch up" mode for the selected photo, with:
    - an Erase brush and a Restore brush, each with a size and a softness
    - "Remove piece": click a stray island, such as a blob of background or a detached strand, and it goes in one click
    - Undo and Redo (Cmd+Z, Shift+Cmd+Z), and "Clear touch-ups"
  - **What you see:** in touch-up mode, what's been removed shows as the original photo, dimmed and tinted, so it's clear what Restore would bring back.
  - **How edits are kept:**
    - Edits are strokes in the photo's own pixel coordinates, not pixels on the preview. So they apply at full resolution, to every preset and size, and undo just replays the list.
    - They're saved per photo in the app's data folder, beside `presets.json`, identified like the mask cache (path, size and modified time). They survive restarts, and the CLI applies them too.
  - **Framing:** it stays still while painting. When touch-up mode ends, the photo is measured again, so erasing a blob above the head can correct the framing.
  - **Core functions:** applying strokes to a mask, and removing the connected piece under a point.
  - Tests:
    - core: erasing lowers the mask only inside the brush; restoring raises it; a soft brush fades; removing a piece clears that island and nothing else; strokes replay the same at different mask sizes
    - UI: painting changes the preview, undo brings it back, edits survive reloading
    - end to end: touch-ups reach the exported file

  **Results (2026-12-05):**
  - **As planned, with these details:**
    - "Touch up" in the left panel replaces the position controls while it's on. Tools: Erase, Restore, Remove piece. Brush size is in points on screen (4 to 200), so it feels the same at any zoom; it's turned into photo pixels when the stroke starts. Softness runs from a hard edge to a fade from the centre.
    - In touch-up mode, dragging paints instead of moving the photo. Scroll looks around and pinch zooms, at any zoom. While painting, the preview is a draft from the reduced copy; when the stroke ends it's redrawn from the full-size photo.
    - What the mask leaves out shows as the photo, dimmed and tinted red, over the preset's background (`render_touch_up` in core). Changed after trying it; see "Touch-up views" below.
    - Undo history keeps whole lists of edits, so "Clear touch-ups" can be undone too. The history lasts for the session; the edits themselves are saved after every change.
    - Remove piece looks up to 12 photo pixels from the click for a piece, clears it with a 2-pixel faint edge, and refuses anything that is more than half the mask ("That's part of the person. Use Erase for it.").
    - Files: `touchups/<hash>.json` beside `presets.json`. The hash is FNV-1a, written out by hand rather than Rust's standard hasher, which may change between Rust versions and would lose saved work. The mask cache still uses the standard one; losing a cached mask only costs a re-run of the model.
    - The worker gets the edits with each Prepare, Export and new Measure request; the window applies them to its own copies, so undo needs nothing from the worker. Leaving touch-up mode sends Measure, which re-measures the person for framing.
    - CLI: applies the app's touch-ups by default; `--touch-ups <dir>` points it at another folder.
  - **Checked on a real photo:**
    - In the end-to-end test, erasing across a shoulder showed the tinted band while touching up and the backdrop afterwards. Re-exporting all four photos changed exactly that photo's file.
    - The CLI, given a touch-up file written by hand with the same hash, applied it ("2 touch-ups applied") with a soft-edged band in the output. A Remove piece click on empty background changed nothing.
  - **Touch-up views (2026-12-05, after trying it):** with the tinted original always showing, you couldn't tell whether something had been erased. Erased hair still looked like hair, and on a reddish photo background the tint matched. Seeing the original only helps Restore; Erase needs to see the result.
    - Erase and Remove piece now show the finished picture, as it will export.
    - Restore shows what's been removed as a faint grey ghost (the photo in grey at 40% over the background), clearly not part of the picture. Choosing Restore ticks "Show removed parts"; choosing the other tools unticks it.
    - Holding Option switches between the two for a moment.
    - "Check the cut-out on": Preset's, White, Black or Green, for spotting stray hair that blends into the preset's background. It only changes the preview.
    - Tests: core, the ghost is grey and nearer the background than the photo; UI, which view each tool, the tick box and Option give, and the Check on choice.

### Round three (asked for on 2026-12-05)

Four improvements on the `enhancements-2` branch, one commit each. Mac signing and notarising was left out for now.

- [x] **14. Everything about a photo is saved, and the last batch can be reopened.**
  - Today touch-ups come back when a photo is added again, but its position doesn't, which is inconsistent and loses work.
  - The per-photo file grows to hold everything set for that photo: position, edge and colour (milestones 15 and 16), and touch-ups. It moves from `touchups/` to `photos/` beside `presets.json`, named the same way (stable hash of path, size and modified time). Older files carry no position, so it's optional when reading. Touch-ups saved in the day before this aren't carried over: the feature was never released.
  - The list of photos is saved too, and when the window opens empty, "Reopen last photos (N)" adds them again, each with its own settings. So last month's batch can be redone with a new preset in two clicks.
  - The CLI applies a photo's saved position as well as its touch-ups, so its output matches the app. `--nudge-x`, `--nudge-y` and `--zoom` still override it. `--touch-ups` becomes `--photo-settings <dir>`.
  - Tests: core, settings round-trip and old files without a position still read; UI, a nudged photo comes back nudged, and the reopen button brings back the batch.

  **Results (2026-12-05):**
  - `PhotoSettings` (position and touch-ups for now) and `PhotoStore` live in `photo.rs`. Settings back at their defaults remove the photo's file.
  - The app saves a photo's settings once the mouse is let go, as it does the export settings, so a drag doesn't write a file every frame. Removing a photo or clearing the list saves first. A failure shows under Photos.
  - The batch list (`photos/last-batch.json`) is only written when there are photos, so after "Clear all" the button still offers them. Photos that have since been moved or deleted are left out.
  - CLI, on a real photo with a saved position: the output moved and shrank as saved, and `--nudge-y 0` put it back to the defaults (any of the three flags replaces the whole saved position).

- [x] **15. Edge controls: tighten and soften.**
  - On a contrasting background, a faint light halo shows where the old background clings to the edge of the hair. Brushing that off every photo is tedious.
  - Two sliders for the photo, with "Use for all photos":
    - **Tighten edge** pushes the half-see-through outer ring of the cut-out to fully clear (a levels adjustment on the mask). Solid parts don't move, and fine hair thins rather than vanishing, unlike shrinking the shape.
    - **Soften edge** blurs the mask's edge a little, for a gentler join.
  - Done in `compose`, on the mask at output size, before edge colour cleaning. That's cheap, and the same at preview and export size because the blur is measured against the canvas.
  - Tests: core, tightening clears soft edge pixels and keeps solid ones; softening widens the edge; zero changes nothing; the preview and export agree. Checked on real photos at 100% against the green check background, before and after.

  **Results (2026-12-05):**
  - What the fringe is: a see-through band a few pixels wide, from the 512 model's mask being scaled up to the photo. On white it shows as grey smudges beside dark hair, on green as a dark-green blur. So levels was the right tool; shrinking the shape wasn't needed.
  - On 05.jpg (long dark hair), Tighten 0.5 removed the smudge on white and green, 1.0 made the edge crisper still. On 06.jpg (textured hair), full Tighten turned a blurry outline crisp without losing any hair.
  - `Adjust` (adjust.rs) is saved with the photo and used by the CLI. `compose` now takes a `Finish` (circle, quality, adjustments) rather than more loose arguments; `Source` carries the photo's `Adjust`.
  - **Left panel:** the Edge section pushed Export off the bottom of an 800-point window. Now:
    - Export always stays in view below the scrolling part.
    - Edge, the position sliders ("Exact position") and "Share and import presets" are folded away until opened.
    - The export message names the folder, not its whole path.
    - There's space below the last control: a control flush against the bottom edge of the scrolling area didn't take clicks.
  - The UI test helper scrolls a control into view and waits for it to stop moving before clicking, as a person would.

- [x] **16. Brightness and warmth, and evening out warmth across a batch.**
  - Photos from different shoots differ in brightness and warmth, which shows side by side.
  - **Not matched automatically: brightness.** Matching it from faces would make darker-skinned people lighter and lighter-skinned people darker, because skin isn't a neutral reference. Brightness is a manual slider per photo, with "Use for all photos".
  - **Warmth** can be evened out: "Even out warmth" measures each photo on the near-neutral parts of the person (white shirts, grey jackets, the whites of the eyes, teeth), which should look neutral in any shoot. It ignores skin and coloured clothing by leaving out saturated pixels. Each photo's warmth slider is set to bring it towards the batch's middle, within a small limit. A photo without enough neutral pixels is left alone and the summary says so. The sliders show what it did, and "Reset" undoes it.
  - Applied to the person only, never the background, in linear light (the brightness slider is in stops, warmth moves red against blue).
  - Tests: core, brightness lightens and darkens, warmth shifts red against blue, zero changes nothing, the background is untouched; the warmth estimate finds a cast on a made-up photo with a grey shirt and ignores skin-coloured pixels. Checked on the test photos with a contact sheet.

  **Results (2026-12-05):**
  - Brightness (-1 to 1 stops) and warmth (-1 to 1; at 1, red up and blue down by a quarter of a stop each) are part of `Adjust`. They're applied to the person's colours inside `compose`, after edge cleaning, through one table per channel in linear light. The app has a folded "Colour (this photo)" section: two sliders, "Use this brightness for all", "Reset colour" and "Even out warmth". "Reset edge" and "Reset colour" each leave the other's settings alone.
  - **Measuring** (`measure_cast`): the person's solid pixels that are near-neutral (spread between channels at most 15% of the brightest), not too dark and not blown out, needing at least 2% of the person. The result is log2 of red over blue in linear light. The worker measures each photo's preview copy when it prepares it.
  - On the test photos, the counted pixels are teeth, white badges and stripes, hair highlights and a white model shuttle. Skin and the orange suit are never counted.
  - **Two passes:** a strong cast tints a white shirt past the cut-off, so one pass caught only about 60% of a made-up 0.3 cast. The second pass judges "neutral" with the first estimate taken off, and catches about 85%. More passes caught a little more, but started pulling in blue and orange suits. Under-correcting is the safe side.
  - **Evening out** (`even_out_warmth`) aims each photo at the batch's median, capped at 0.5 on the slider. Fewer than two measurable photos changes nothing. The note names photos left alone (nothing white or grey) and says if some are still loading.
  - Checked with warmed and cooled copies of two test photos in a batch: after evening out, each matches its original by eye.
  - **Limit:** clothing that reflects colour onto the white parts throws the reading. 05.jpg's orange suit reads slightly warm, so that photo is cooled a little (-0.39 on the slider). The slider shows it, and "Reset colour" undoes it.

- [x] **17. Undo for position and adjustments, and a "Touched up" mark.**
  - Cmd Z and Shift Cmd Z undo and redo position, edge and colour changes for the selected photo when not touching up (touching up keeps its own history). A drag, a slider drag or a burst of scrolling is one step.
  - The photo list shows "Touched up" for photos with touch-ups, beside "Adjusted".
  - Tests: UI, a drag undoes in one step and redoes; a slider change undoes; the list shows the mark.

  **Results (2026-12-05):**
  - Each photo keeps its own history of position, edge and colour (`steps.rs` in the app). A step begins with the first change and ends once the mouse is up and nothing has changed for 0.3 seconds. So a drag, a slider drag or a burst of scrolling is one step, and so is "Use for all photos" or "Even out warmth" (one step for each photo it changed). Pressing Cmd Z ends any step under way first. Up to 200 steps per photo, kept while the app is open.
  - A new change after undoing clears what could be redone, as in other apps. Cmd Z works straight after dragging a slider.
  - The list shows "Touched up", or "Adjusted, touched up". "Check this one" still comes first, so a photo with framing notes doesn't show the mark; the left panel still says how many touch-ups it has.

### Round four (asked for on 2026-12-05)

On the `ui-two-scopes` branch.

- [x] **18. One side for all photos, the other for this photo.**
  - The left panel had grown cluttered and mixed the two scopes: Photos and Look (all photos), then Position, Touch up, Edge and Colour (this photo), then Export (all photos). "Use this brightness for all" sat inside "Colour (this photo)". Edge and Colour were folded away at the foot of the scrolling part, under the pinned Export, so on a small window you'd never see them.
  - **Each scope gets its own side:**
    - **Top bar:** Add photos, Add folder, the preset, Transparent background and "Manage presets…". The look applies to every photo.
    - **Left, "All photos":** the list with its count and what to check, Remove and Clear all. Pinned below the list: "Even out warmth" and Export (sizes, options, "Export all").
    - **Right, "This photo":** the file name, Undo and Redo, any framing notes, then Position, Edge, Touch up and Colour, all open. Touch up replaces the sections while it's on. Pinned at the foot: "Copy to other photos…" and "Export this photo…".
    - **Status bar:** the model's state.
  - **"Manage presets…"** opens a window with the list of presets, Edit, New, Duplicate, Delete, and sharing (Share, Import, Reload). Editing happens there, with the preview following behind it, instead of taking over the left panel.
  - **"Copy to other photos…"** replaces "Use for all photos" and "Use this brightness for all". It asks what to copy (edge, brightness, warmth) and can skip photos that already have their own value for a setting. Position and touch-ups always stay with their photo. Each photo changed is one undo step, as before.
  - The list says what's been changed on each photo: "Moved", "Edge", "Colour", "Touched up".
  - Tests: UI, the existing tests follow the controls to their new places; Copy to copies only what's ticked and skips photos as asked; the list marks; the end-to-end screenshots at 1280 x 800 and at the 900 x 560 minimum window.

  **Results (2026-12-05):**
  - The This photo panel is `inspector.rs` and the presets window `presets_window.rs`, both `impl Studio` blocks like `touch_up.rs`. The pinned footers are panels inside the side panels, so the old measuring of Export's height each frame is gone.
  - Each section's Reset sits on the right of its title and is greyed out when there's nothing to reset. The section titles are "Position", "Edge", "Touch-ups" and "Colour"; "Exact position" stays folded, as dragging does most of it.
  - **Changed along the way:** the first screenshot at 900 x 560 showed the photo list squeezed to one and a half rows, because the size tick boxes made the pinned Export block tall. The tick boxes moved into the Export options window, and the Export section shows the sizes on one line ("Sizes: 1000 x 1000, 300 x 300"), so they're still visible (milestone 11) without the height. At 900 x 560 all four test photos now show.
  - Exports are greyed out while a preset is being edited, and the presets window can't be closed until Save or Cancel, as before when the editor took over the panel.
  - "Even out warmth" is greyed out with a single photo. Copy to says "Copy to N photos", or "Nothing would change" when every other photo already matches.
  - A scrolling area inside the presets window swallowed clicks on Save and Cancel in the UI tests, so the window isn't scrolled; the editor fits from the top of a 560-point window.

- [x] **19. Face restoration for poor photos (`face-restoration` branch): a spike, then "Sharpen face".**
  - Some photos arrive small, soft and compressed. The test case is a 400 x 400 JPEG of 34 KB with the face about 150 pixels across, cropped tight at the top and on one shoulder.
  - **This changes a non-goal:** restoration models redraw the face, which "the person's pixels are never redrawn" ruled out. It's explored here as a deliberate, per-photo choice the user makes, with a before and after.
  - Pipeline (`restore.rs`, and the `restore_spike` example): find the face and five points with YuNet; line the face up with the FFHQ template at 512 x 512; restore it; paste it back into the photo enlarged so the face is about template size (at most 4x), fading out towards the square's edges. The rest of the photo is enlarged by resampling, or by Real-ESRGAN. `scripts/fetch-restore-models.sh` fetches the models (1.3 GB, checksums pinned).

  **Spike results (2026-12-05):**
  - **Licences** (repositories read on 2026-12-05; not legal advice): YuNet (MIT) and Real-ESRGAN (BSD 3-clause) are clear for commercial use. CodeFormer is non-commercial only (S-Lab License 1.0). GPEN has no licence, and its author mentions "commercial issues". GFPGAN and RestoreFormer++ have Apache 2.0 code, but no stated terms for their weights, and GFPGAN's licence lists non-commercial third-party parts (StyleGAN2, DFDNet). **None of the face models is clearly cleared for use at work.**
  - **Speed, on the CPU:** finding the face 0.05s; restoring 1.1 to 2.6s (GPEN and GFPGAN quickest, CodeFormer slowest); loading each model 0.2 to 0.5s. Real-ESRGAN took 28s for the 400 x 400 photo (the fp16 export on the CPU, in 192-pixel tiles); not looked into, as its result wasn't wanted (below).
  - **Memory:** 1.2 GB at the peak running every model in turn, well inside the 4 GB target.
  - **Results on the test photo** (512 x 512 faces compared side by side, then through the Navy preset):
    - All four make the face clearly sharper: eyes, teeth, eyebrows and hair strands near the face.
    - GFPGAN changes the face most: narrower cheeks, smoother skin, smile lines softened. It looks younger and less like her.
    - CodeFormer at fidelity 0.5 is similar; at 0.8 it keeps the face's shape and lines and is the closest to the photo, with less added sharpness.
    - GPEN and RestoreFormer++ keep the skin's texture and the face's shape well, a little over-sharpened.
    - Real-ESRGAN on its own looks painted: the wood background smears and the skin turns waxy. Not worth its 28s.
    - The paste-back fades without a visible join, but hair outside the restored square stays soft, so there's a sharp face inside softer hair.
    - At Navy's 1000 pixels the face is about 250 pixels across, so the gain is smaller than at 512; it matters more for larger exports.
  - **Framing, separately:** the same photo shows the tight-crop problem. Framing moves the person down so the body reaches the bottom edge, which leaves a small head at the foot of an empty canvas. That's for the framing code, not a model, and needs no licence.
  - Not done in the spike: the app, the GPU, and the mask cache (an enhanced photo gets a new mask, which is fine).

  **Toning GFPGAN down, and the degraded-photo test (2026-12-06):**
  - **Licence focus:** of the face models, only GFPGAN and RestoreFormer++ have Apache 2.0 code. Their weights still have no stated terms, and all of these models were trained on FFHQ, which NVIDIA publishes for non-commercial use. RestoreFormer++ did odd things to earrings, so GFPGAN is the one carried forward.
  - **`keep_shape`** tones GFPGAN down, since it has no strength setting. The broad shapes and shading come from the original face, and only the fine detail from GFPGAN. The two are divided by a blur radius in the 512 face's pixels: 2 keeps the person's face, and larger hands more to the model. A plain mix with the original just trades airbrushing for blur.
  - **The test** (`examples/restore_degraded.rs`): six sharp photos were degraded to the poor photo's quality. Each was shrunk to its 77-pixel eye distance, cropped to 400 x 400, blurred slightly and saved as a JPEG at quality 85 (22 to 28 KB, against the test photo's 34 KB). Then each was restored and compared with the sharp original, every face lined up by the same points. The original's are mapped back from the degraded photo, since lining it up by its own points made a separate difference that swamped everything else.
  - **Shape error** (difference after a 3-pixel blur, inside the eyes-nose-mouth oval; lower is closer):

    | | degraded | GFPGAN | keep 2 | keep 4 | CodeFormer 0.8 |
    |---|---|---|---|---|---|
    | range over 6 photos | 1.2 to 1.9 | 3.7 to 4.8 | 1.2 to 1.9 | 1.5 to 2.1 | 4.1 to 4.9 |

    Keeping the shape at radius 2 stays exactly as true to the face as the input, while full GFPGAN and CodeFormer drift about 2.5 to 3 times as far.
  - **Detail**, the part a restorer adds: correlated with the original's real fine detail at 0.39 to 0.48 for GFPGAN and keep 2, and 0.35 to 0.40 for CodeFormer. So a good part of what's added is real, but not all of it. By pixel difference, every restorer is further from the original's detail than the blurry input (an invented lash a pixel out costs more than a missing one), as expected for any restorer. Numbers can rank restorers, but can't show restoring is worth it; that's for the eye.
  - **By eye** (`.scratch/face-restoration/7-` to `10-`): full GFPGAN removes freckles, lifts shadows under the eyes, brightens skin and drops one woman's teal eyeshadow, changing her eye colour too. Keep 2 keeps the shadows, the eyeshadow and the eye colour, and still sharpens lashes, brows, irises and teeth. It's the most faithful restorer on every measure and by eye.
  - **Real-ESRGAN for the hair: no.** Hair comes out as a smooth, painted mass (strands and an afro's texture lost), and its waxy skin shows through at the edge of the face square. GFPGAN's square already covers most of the hair near the face, and its edge doesn't show. 27 to 30 seconds a photo on the CPU too.
  - Speed: GFPGAN 1.2 to 1.4s a photo on the CPU.

  **"Sharpen face" in the app (2026-12-06):**
  - **How:** `FaceSharpener` (restore.rs) restores the face with GFPGAN, keeps the original's shape at radius 2, and pastes it into the photo enlarged so the face reaches the model's size. It enlarges up to 4x, but never past 4096 pixels on the long edge. A face already within 15% of the model's size is left alone, since there's nothing to gain. The result is a `Reduced` with a factor above 1: an enlarged copy of the photo, with the mask enlarged to match. Previews and exports already draw from resized copies, so nothing else changes. The person is measured, framed, nudged and touched up in the photo's own pixels, so ticking the box never moves them. `Reduced::shrunk` makes the preview copy from the enlarged one.
  - **Which face:** the one framing uses (`Subject::pick_face`, split out of `with_face`): believable, and in this person's head.
  - **The app:** a "Face" section in This photo, between Touch-ups and Colour. It has the "Sharpen face" tick box, a line saying what came of it ("Sharpening…", "No face was found to sharpen.", "The face is big enough to be sharp already."), and "Hold to see before", which shows the photo unsharpened while it's held. Without the model the box is greyed out, and the section says the model isn't installed. The list marks the photo "Sharpened". The setting is saved with the photo (`PhotoSettings::sharpen_face`), and export uses it. Ticking or unticking is one undo step with position, edge and colour (`steps.rs`). An undo or redo that flips it has the photo prepared again, as ticking does. "Copy to other photos" leaves it out on purpose: sharpening is a judgement for each photo, worth checking with "Hold to see before".
  - **The worker:** it loads GFPGAN when it's first needed and keeps the last two sharpened photos, so selecting, previewing and exporting sharpen a photo only once. It unloads both, with the cut-out model, after a quiet minute. Requests to prepare, show at full size and export carry the photo's choice. A full-size copy asked for before the box changed is ignored when it arrives.
  - **The CLI:** it sharpens photos with the box ticked in the app, and every photo with `--sharpen-face`. It sharpens from the touched-up mask, since it keeps nothing between photos.
  - **The model:** `scripts/fetch-model.sh sharpen` fetches GFPGAN 1.4 as ONNX (340 MB, from the facefusion-assets re-host with its checksum pinned, since TencentARC publish only PyTorch weights) into `models/`. `HEADSHOT_SHARPEN_MODEL` points elsewhere. **Bundled in the Mac app and the Windows zip** (decided 2026-12-06), and listed in the README as Apache-2.0, GFPGAN's licence. That takes the Mac zip from about 410 MB to 720 MB.
  - **Measured:** sharpening takes 1.2 to 1.5s a photo on the CPU. Segmenting and sharpening three small photos in one run peaked at 2.6 GB, inside the 4 GB target.
  - **Tests:** an enlarged copy, and one shrunk from it, draw like the photo itself; `sharpen_scale` leaves big faces alone and keeps within the limit; the setting is saved and loaded with the photo. UI tests cover the greyed-out box without the model, ticking it, undoing and redoing it as a step of its own, the reason when it can't be done, and "Hold to see before" only while held. The end-to-end test sharpens the smallest face, takes screenshots sharpened and held, and checks that export changes only that photo's file.
  - **Results:** on the poor test photo and two degraded ones through Navy (`.scratch/face-restoration/11-` and `12-`), the framing is identical. The eyes, brows and teeth come out sharper, the eyeshadow stays, and each person still looks like themselves.

- [x] **20. Framing tightly cropped photos** (`tight-crop-framing` branch; 19 is the face restoration spike on its own branch).
  - A tight photo, cut just below the shoulders, was framed by moving the person down until the body reached the canvas bottom. The test photo (400 x 400, long hair, no neck found, so sized by a hair-and-shoulders width of 264 pixels) ended up with the head top at 54% of the canvas: a small head at the foot of an empty canvas.
  - **Now**, in `frame`:
    - A body that's only a little short (up to 8% of the canvas height) is still moved down, so head sizes stay the same across a batch.
    - Shorter than that, the person is enlarged so the photo runs from the top margin to the canvas bottom, up to twice the preset's head size. Only what's left past that limit is moved down.
    - The left and right edges are measured separately (`touches_left`, `touches_right` replace `touches_sides`). If a side of the photo that cuts through the person would show, the head moves aside, by up to 12% of the canvas width, to push it off. A photo too narrow to hide both sides is split evenly between them. The new note says "Moved off centre so the photo's cut edges don't show."
    - "Moved down" is no longer noted for a rounding error of a fraction of a pixel after enlarging.
  - Tests: a little short is moved down at the same size; well short is enlarged with the top margin kept; very short is enlarged to the limit then moved down; a cut right edge is pushed off by moving the head right; a narrow photo shows the same strip of each cut side. The old move-down test now expects enlarging.
  - **Results (2026-12-05):** the test photo is enlarged 1.9x past the head-width estimate and fills the canvas from the top margin, with a small shift off centre; it no longer reports a cut edge showing. The four earlier test photos come out unchanged, with no new notes. Her head is larger than the others' in a batch, since the photo itself is that tight; the 2x limit bounds it.
  - Seen along the way: with long hair hiding the neck, the head is sized by hair and shoulder width, which makes it too small. YuNet (MIT, 230 KB, from milestone 19) finds the eyes reliably and could size heads by face instead.
  - **Sizing heads by the face (added on the same branch):**
    - `face.rs`: `FaceDetector` runs YuNet on the CPU (about 50 ms a photo, measured on 14 photos with cached masks, mostly from shrinking the photo to 640 pixels) and returns each face's box and five points. `Subject::with_face` takes the best face that is believable and inside this person's head: all five points inside the photo, eye-to-mouth between 0.7 and 1.4 times the eye distance, its centre within the head's width and above the neck (without a neck, in the upper 60% of the person). A face elsewhere, such as another person or a print, or one cut off by the photo's edge, is ignored.
    - `frame` sizes the head from the face first, then the neck, then the width. The face needs no neck and no uncropped top, so long hair, high collars and photos cut through the hair are sized like any other. `Framing::by_face` says which was used. "No neck" is only noted when there's no face either.
    - **Calibration** (`examples/faces.rs`) used 14 photos, 8 of them with a clear neck and an uncut top. Top-of-head-to-neck was 3.06 times the eye-to-mouth distance, ranging from 2.77 to 3.24 (about 5% spread). Eye distance spread about 8.5% and the face box about 9%, so eye-to-mouth it is, which also holds up when the head is turned. The face sits a fairly steady 2.4 eye-to-mouth distances below the top, but that turned out to be no use for a cut top: the photo's cut edge is always clamped to the canvas top anyway.
    - The face model is optional. `scripts/fetch-model.sh` fetches it beside BiRefNet, from OpenCV's own Hugging Face repository with the revision and checksum pinned (the spike's copy was a re-host: a different file, though it gave identical faces). It's bundled in the Mac app and the Windows zip. Without it, framing works as before. The CLI says so once, and `--no-faces` turns it off for comparisons. The app's worker loads it on first use, keeps it (it's tiny), and finds each photo's faces once, since touch-ups change the mask, not the photo.
    - Tests: a face sets the head size; faces beside the head, down on the body, cut off, or squashed are ignored, and the best one in the head is picked; a face found in a larger photo is measured in the mask's pixels; a face sizes a head with a cut top without "fell back"; a face stands in for a missing neck.
    - **Results (2026-12-05), mask against face on the 14 photos** (`.scratch/face-sizing/mask-vs-face.png`): two photos that came out badly are now right. A full-length spacesuit photo with no neck was a small figure in the middle of the canvas, and a photo with two dogs had them widen the head, leaving a tiny person with a cut edge showing. Both are now proper headshots. A third photo with no neck comes out a little larger, and the cut face is rejected and framed as before. The rest move by a few percent at most. The 400 x 400 test photo was already enlarged to fill the canvas, which still decides it. Notes to check fell from 9 photos to 7, and peak memory for the run was 142 MB.

## After the milestones

### GPU inference (2026-12-04)

ONNX Runtime's **WebGPU** support, which runs on Metal on macOS, roughly halves the time per photo. CoreML had failed (see milestone 5).

| Per photo, real photos, M3 Pro | CPU | GPU (WebGPU) |
|---|---|---|
| Portrait (the default) | about 11.5s | about 6s |
| Lite | about 6.5s | about 3.5s |

- Six photos with portrait took 44s instead of 75s. The app's batch session took 32s instead of 56s.
- The masks match the CPU's within 1/255, with a handful of pixels in a million on the other side of the cut-off.
- **Two things were needed:**
  - BiRefNet's decoder has 50 `Split` layers that cut a tensor into 16 or 32 pieces, more than the 10 buffers a WebGPU shader may use. Those layers are pinned to the CPU (`/decoder/Split`, `/decoder/Split_1` to `_49`, the same in both models), which costs about 0.6s a photo.
  - WebGPU's storage-buffer cache is turned off. With it on, each photo took longer than the last (8s, 13s, 14s, 20s).
- **Safety:** if the GPU can't load or run the model, the `Segmenter` moves to the CPU and stays there. `HEADSHOT_DEVICE=cpu` forces the CPU. The app shows which device is in use; the CLI prints it when the model loads.
- **Packaging:** this ONNX Runtime build needs `libwebgpu_dawn.dylib` next to the program. `ort` copies it there, `.cargo/config.toml` adds the matching search path (`@executable_path`), and the CI workflow ships it with the macOS programs.
- **Windows:** unchanged, still CPU. The default Windows ONNX Runtime build has DirectML, which is the thing to measure there.
- **Not tried yet:**
  - A half-precision (fp16) model, which may be faster again on the GPU.
  - Rewriting the large `Split` layers as `Slice`s, so nothing has to come back to the CPU mid-model.
- **Memory** was the next problem; see below.

### Memory (2026-12-04)

**Target: a peak under 4 GB**, so colleagues' 8 to 16 GB MacBook Airs stay comfortable, and memory given back when the app is idle.

**Where it went** (portrait, one process, measured with macOS's `footprint`):

| | CPU | GPU |
|---|---|---|
| After loading | 0.9 GB | 1.1 GB |
| After photo 1 | 8.2 GB | 6.9 GB |
| After photo 2 | 13 GB | 8.1 GB |
| Model dropped | 0.02 GB | 1.1 GB |

- **ONNX Runtime's memory arena** kept the most any run had needed, never gave it back, and grew from photo to photo.
- **The peak inside a run** comes from BiRefNet's decoder, which both models share. Its deformable convolutions were exported as generic gather, reshape and multiply steps, and each makes a 784 MB temporary at 1024x1024. That's why lite (0.1 GB of weights) also peaks at about 6 GB.

**What changed:**
- **The CPU arena and memory patterns are off.** Between photos, memory drops back to the model's own size: about 0.9 GB for portrait instead of 8 to 13 GB. Runs are no slower. Six photos now peak at 6.9 GB on the CPU and 7.9 GB on the GPU, against 12 to 14 GB before.
- **The app unloads the model after 60 quiet seconds** and loads it again (2 to 3s) when a photo needs it. The app shows "Model unloaded to save memory". On the CPU that frees everything. On the GPU, about one model's worth of weights stays reserved by the GPU library, but repeated loads don't add to it.
  - **Fixed 2026-12-04:** loading the model again after an unload always failed ("only one environment is allowed per process"), and the window only said "the model isn't available". `ort` allows one ONNX Runtime environment per process, ever, even after the first is dropped. The environment is now made once and kept (it's small; the model's memory is in the session, which is still dropped). An ignored core test loads, unloads and reloads the model three times, and the end-to-end session adds a photo after the unload and checks the model runs again. A failed load is now reported with its reason, in the photo's error and in the side panel.
- **The `Segmenter` reads the input size from the model** rather than assuming 1024, so 512x512 models work.

**What didn't help the peak:**
- Prepacking off, and lower graph optimisation levels: all about 6.6 GB.
- The fp16 versions of both models: 5.8 to 6.5 GB. It does halve the memory held between photos, and lite fp16 on the GPU is the fastest yet at 2.8s a photo.
- The 1024 exports are fixed at 1024x1024, so they can't simply be run smaller.

**Smaller models.** Three candidates were tried, all measured on the 12 test photos, with the arena and memory patterns off:

| Model | Size | Peak, GPU | Peak, CPU | Per photo, GPU | Per photo, CPU | Disagrees with portrait |
|---|---|---|---|---|---|---|
| Portrait, 1024 | 973 MB | 6.9 to 7.9 GB | 6.6 to 6.9 GB | 6s | 11.5s | (reference) |
| BiRefNet 512, fp16 | 473 MB | 2.1 to 2.2 GB | 1.8 GB | 1.2s | 2.8s | 0.78% of the person |
| Lite 512, fp16 | 98 MB | 1.7 to 1.8 GB | 1.6 GB | 0.9s | 1.2s | 1.22% |
| MODNet | 26 MB | (wrong masks) | 0.1 to 1.0 GB | | 0.4s | 2.18% |

- **BiRefNet 512** ([onnx-community/BiRefNet_512x512-ONNX](https://huggingface.co/onnx-community/BiRefNet_512x512-ONNX), MIT) differs from portrait by 0.3 to 0.6% on ordinary photos, and 3.3% on the spacesuit. Hair is slightly softer at export size. No large mistakes. Its GPU and CPU masks agree to within 0.02%.
- **Lite 512** repeats lite's mistakes: it drops the arm behind the shuttle model and keeps the dark table. Rejected.
- **MODNet** is tiny and needs a different preparation (any size, values scaled to -1..1, a 0..1 matte out). On the CPU its edges are about three times wider, it leaves red patches near the edge on one photo, and with the dog it framed a tiny figure. On the GPU (WebGPU) its masks were simply wrong, with holes through faces, while the run reported no error. Rejected. Support for it was taken out again.

**Decision: BiRefNet 512 (fp16) is the default.** The app's end-to-end test peaks at 2.3 GB, against 7 to 8 GB with portrait, and a photo takes about 1.2s instead of 6s. Portrait and lite still work if they're the only models present, or are chosen with `HEADSHOT_MODEL` or `--model`. The `Segmenter` refuses any model that isn't a square BiRefNet export ("it needs a BiRefNet export"), because the MODNet result showed that an untested model can give wrong masks without any error.

## Open questions

- **HEIC input.** iPhones save HEIC by default, and `image` can't read it. The options are:
  - accept JPEG and PNG only, and convert HEIC beforehand (macOS can do this with `sips`)
  - add `libheif` support, which brings in a C library and complicates the Windows build

  The app currently accepts JPEG and PNG only. Still to decide.
- **Colour profiles.** iPhone photos are usually in Display P3, and `image` ignores embedded profiles, so colours may shift slightly. Treat everything as sRGB at first and revisit if the shift is visible.

## Test material

Collect 10 to 15 real headshots, including some awkward ones: curly or flyaway hair, glasses, busy backgrounds, low contrast against the background, hands near the face, a head cropped at the top, group-style crops, and at least one phone photo with a rotation flag. Keep them outside the repo, or gitignore them, since they show real people.

## Non-goals

- Installers and auto-update: a zip on GitHub Releases is enough
- Code signing and notarisation, for now. The release workflow can sign later with a Developer ID certificate.
- Generative or AI background "replacement": the person's pixels are never redrawn, except the face when "Sharpen face" is ticked for a photo (milestone 19), which is the user's choice for each photo, with a before and after
