# StreamTuner-ng

An internet-radio browser. Pick a directory in the sidebar, pick a category, double-click a station to play it.
Version 2.0.1 is a Rust port of the earlier desktop application: same directories, same behaviour, a new profile format.

Audio by libmpv, stations from the directories listed below.

## Directories

RadioBrowser, Shoutcast, TuneIn, iHeartRadio, Live365, SomaFM, Radio Paradise, FIP, Nightride.FM, Jamendo, LITT Live and
AudioAddict (needs a subscriber listen key; off until you enable it in Options). Favorites and Local (your own URLs) are
always there. Provider breakage is reported on the project's issue tracker.

## Running

* **Windows:** unzip anywhere and run `streamtuner-ng.exe`. Keep `libmpv-2.dll` next to it. Your data lives in a `data`
  folder beside the program, so the whole folder can be copied to another machine.
* **Linux:** run the binary. If a `data` folder exists beside it, that is your data folder (portable mode); otherwise
  `~/.local/share/streamtuner-ng` is used. libmpv must be installed (`libmpv.so.2`) or placed beside the binary.
* `--data DIR` chooses another data folder (used by tests). `--version` prints the version. `--selftest` runs the
  headless self-check.

Passwords and keys (such as the AudioAddict listen key) are stored in `secrets.json` inside the data folder. The file is
plain text; on file systems that cannot keep it private (FAT32, exFAT) the app does not save credentials.
Only one copy of the app can use a data folder at a time.

## Building

Release builds only (`cargo build --release -p st-app --features desktop`). The audio engine is loaded at run time, so the
build needs no libmpv.

## Adding a provider

Every directory is a small Rust module under `crates/st-providers/src/<id>/`. Read `example/` first: it is a heavily
commented provider that shows categories, paging, search, resolve, options and extra columns. To add yours:

1. Create `crates/st-providers/src/<id>/mod.rs` implementing `Provider` (metadata, categories, stations, optional
   resolve), with its recorded responses under `tests/fixtures/` and its tests under `tests/`.
2. Add one line to `crates/st-providers/src/registry.rs` (the only place that lists providers) and a `pub mod <id>;`
   line to `crates/st-providers/src/lib.rs`.
3. Add the new directory to the explicit source allowlist in `.gitignore` if the existing patterns do not cover it
   (the repository denies every file that is not named).
4. Touch the crate's `Cargo.toml` only if your provider needs a new dependency.

Providers call the network only through `ctx.http` (TLS verification, redirect rules, size caps and cancellation come
with it), return rows built with `Row::make`, and never see each other.

## Licence

Apache-2.0, see `LICENSE` and `NOTICE`.
