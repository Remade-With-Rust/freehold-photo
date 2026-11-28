[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![release](https://img.shields.io/github/v/tag/Remade-With-Rust/freehold-photo)](https://github.com/Remade-With-Rust/freehold-photo/tags)
[![pure Rust](https://img.shields.io/badge/pure-Rust-b7410e.svg)](#release-status)
[![remade with rust](https://img.shields.io/badge/remade--with--rust-portfolio-orange.svg)](https://github.com/remade-with-rust)

### In The Wild
> [MATA Network](https://mata.network) ships Freehold Photo as part of its default creative toolkit, providing sovereign resources in a distributed cloud.

Freehold tools run locally and keep files on the user's machine: no account and no upload. Freehold Photo runs as a desktop app, and an agent can drive it over its CLI and its MCP server.

MATA builds Freehold into its tooling. **Download:** Windows and Apple silicon Mac builds, with SHA-256 checksums, are on [mata.network/freehold/photo/](https://mata.network/freehold/photo/) and on this repo's [Releases](https://github.com/Remade-With-Rust/freehold-photo/releases) page.

# Freehold Photo

## Raster editing, retouching and mock-ups.

Freehold Photo is a layered raster editor with masks, for retouching and mock-ups. It is written in pure Rust. It saves `.free-photo` (old `.pcraft` files still open), imports PSD and Affinity files, and works in PNG, JPEG, TIFF, WebP, EXR, PDF and SVG.

## On Remade With Rust crates

Round -2 moved Photo's JPEG, HEIC and OpenEXR decoders to house crates. The JPEG gate ran 3,145 files through Photo's own import, old build against each commit: after the last JPEG commit, 0 lost, 35 gained, no panic. **The losses and the fallbacks kept are in the table too.**

| component | replaced | gated on | result | trade-off |
|---|---|---|---|---|
| `rusty_jpeg` 0.4.14 | craft-jpeg (12-bit and arithmetic-coded JPEGs) | 3,145 JPEGs | they open as far as before; 12-bit samples within 35/65535 of the old decode, 8-bit arithmetic within 2 levels | lossless JPEG and 12-bit progressive Huffman stay "unsupported", though rusty_jpeg reads them: opening them needs its own gate |
| `rusty_jpeg` 0.4.14 | zune-jpeg (every 8-bit JPEG, lossy DNG tiles) | 3,145 JPEGs; 81 lossy DNGs made from public-domain photos | 0 lost; intact files identical except files missing only their end marker (1-4 levels); every clean DNG tile identical; RGB files marked with Adobe transform 0, which zune-jpeg couldn't open, now open | **zune-jpeg kept as the fallback** for 8-bit files rusty_jpeg refuses: without it 5 bit-flipped files were lost. The damaged area of a recovered file is now grey, libjpeg-turbo's fill |
| `rff-format-heif` 0.9.2 (`rusty_h265` 0.7.3) | heic-rs, through craft-heif | all 256 HEIC/HEIF files on the build machine | 0 lost, 1 gained; 4 iPhone photos differ by up to 15 levels (rusty_h265 was measured bit-exact in YUV on one of them, so the old decoder is the likelier one off) | craft-heif kept as the fallback; it opens 4 files the house path refuses (monochrome-coded alpha, 4:2:2, 4:4:4). **Not in this release's binaries:** the apps are built without the `heif` feature, so neither decoder ships |
| `rusty_exr` 0.2.0 | exr (flat parts; every write) | all 56 EXRs on the build machine through Photo; 45 directly | flat parts bit-identical; writes byte-identical in all five of Photo's compressions; multi-threaded decode 0.46-0.99× exr's time on 9 real files | exr kept for headers, deep data, streaming and as the fallback. Single-threaded, three ZIP-compressed HDRIs took 1.02-1.07× exr's time |

Left out: SVG import stays on usvg/resvg. Photo rasterises SVG element by element and runs its embedded-image budgets inside usvg's image resolver; `rusty_svgtree` 0.2.0 has neither hook yet, and the request is with its owners.

## Release status

- **Alpha:** expect rough edges and keep copies of important files. Release builds are not code-signed yet, so Windows SmartScreen and macOS Gatekeeper warn on first launch.
- **Permissive licence:** MIT OR Apache-2.0.
- **Pure Rust:** the app, its CLI and every house crate in the table are written in Rust.
- **Signed releases:** every release is a signed `freehold-photo-*` tag. This one is `freehold-photo-v0.23.1-2`.
- **Built and tested:** `build-freehold -Test` on the tag's commit: 18,686 passed, 91 failed, 118 ignored. 62 failures are the previous release's, each with a recorded verdict. The other 29 reported memory or scratch-disk pressure during the full run; all 29 passed when rerun alone.
- **Binary scan:** the binary guard found no third-party brand names or links in either program.
- **Supply chain:** `cargo audit` on this release's lockfile: no vulnerability, no yanked crate. `cargo deny` advisories, licences and sources: ok (earlier round).
- **Gated before it moved:** before each crate move, the old build and the new one ran side by side on the same files. Anything the new crate lost is in the table above, with the fallback that was kept or the reason none was.

## Drive it from an agent

Every Freehold CLI has the same shape:

```sh
freehold-photo-cli commands [FILTER]            # every command, its id and its parameters
freehold-photo-cli describe <command-id>        # one command's full parameter schema
freehold-photo-cli run --in art.free-photo --cmd '<command-id>={...}'
freehold-photo-cli script steps.jsonl --in art.free-photo --save art.free-photo
freehold-photo-cli mcp                          # MCP server on stdio, headless
```

Commands are the API: the menu items are thin wrappers over the same command ids. Read `commands` first rather than guessing ids. A headless session's work is lost when the process exits unless you save.

**MCP.** `freehold-photo-cli mcp` serves Photo's commands on stdio, headless by default. The server is named `freehold-photo` and its resources are `freehold-photo://`. The app's control channel is off unless it is started with `--control <PORT>` (or a port is set in Preferences › Integrations), and it requires a 64-hex token. Check `freehold-photo-cli mcp --help` for the bridge to a running app and any file-access roots.

## Build from a tag

Build from the latest `freehold-*` tag. Its `Cargo.toml` takes the craft-libs crates from folders beside it (the `[patch."https://github.com/storytold/craft-libs"]` section, and `[patch.crates-io]` for vendored crates): `../craft-libs-6e03f65` (tag `freehold-craft-libs-6e03f65-1`) and `../craft-libs-b8f7d93` (tag `freehold-craft-libs-b8f7d93-1`). Each is a tag of [freehold-craft-libs](https://github.com/Remade-With-Rust/freehold-craft-libs); check them out beside the tool before you build.

```sh
git clone https://github.com/Remade-With-Rust/freehold-photo
git -C freehold-photo checkout freehold-photo-v0.23.1-2
git clone https://github.com/Remade-With-Rust/freehold-craft-libs craft-libs-6e03f65
git -C craft-libs-6e03f65 checkout freehold-craft-libs-6e03f65-1
git clone https://github.com/Remade-With-Rust/freehold-craft-libs craft-libs-b8f7d93
git -C craft-libs-b8f7d93 checkout freehold-craft-libs-b8f7d93-1
cd freehold-photo
cargo build --release --locked
```

HEIC is off in a default build. `--features heif` turns it on (rff-format-heif, with craft-heif as the fallback).

Official releases also set the optional `CRAFT_FONTS_DIR` build input to a craft-fonts checkout; NOTICE lists the fonts that embeds. LICENSE-MIT, LICENSE-APACHE and NOTICE are on the tag.

## The Remade With Rust ecosystem

<!-- ORG BOILERPLATE — keep identical across repos -->

**Remade With Rust** is an initiative by **[Mata Network](https://www.mata.network/)**
to rebuild essential C and C++ tools in Rust — for the memory safety, the
predictable performance, and the freedom of a permissive license. Each project
keeps the wire protocols and file formats people already use, in Rust code
you can depend on.

We build the core in the open, test it against real files, and open-source it
so the community can extend it. No copyleft. No surprises. Just the tools we rely on, made faster and
safer.

| Project | What it is |
|---|---|
| 🎬 **[remade_ffmpeg_rs](https://github.com/Remade-With-Rust/remade_ffmpeg_rs)** | **Our FFmpeg alternative.** Drop-in `ffmpeg` and `ffprobe` binaries — demux → decode → filter → encode → mux, rebuilt as composable Rust crates with **zero GPL/LGPL**. Apache-2.0. `rusty_h264` is its H.264 codec. |
| 🧠 **[FFAI](https://github.com/Remade-With-Rust/FFAI)** | **Our sister project: media *for* AI.** "The AI media toolkit, remade with rust." Embedded ASR + TTS (**Mercury**), OCR (**Carmenta**) and vision-language captioning (**Argus**) behind an ffmpeg-style, swap-by-name architecture — no Python, no CUDA. MIT OR Apache-2.0. |
| 🌐 **[Mata Network](https://www.mata.network/)** | **The home page.** *"Stop sacrificing your privacy for convenience."* Sovereign, self-hostable privacy infrastructure — wallet & identity, password manager, contact manager, and a browser extension that stops information leaking as you browse. Remade With Rust is its open-source arm. |

→ All projects: **[github.com/Remade-With-Rust](https://github.com/Remade-With-Rust)**

<!-- /ORG BOILERPLATE -->

## License

MIT OR Apache-2.0, at your option ([LICENSE-MIT](https://github.com/Remade-With-Rust/freehold-photo/blob/freehold-photo-v0.23.1-2/LICENSE-MIT), [LICENSE-APACHE](https://github.com/Remade-With-Rust/freehold-photo/blob/freehold-photo-v0.23.1-2/LICENSE-APACHE)).

Copyright notices for all code in this app, including code it builds on, are kept unchanged in the licence files and [NOTICE](https://github.com/Remade-With-Rust/freehold-photo/blob/freehold-photo-v0.23.1-2/NOTICE) on every release tag. Other projects' names and logos were removed from this build.

Third-party material bundled with the program is listed in [NOTICE](NOTICE), with the per-item list in ATTRIBUTION.md. The licence files are on the tag.

## About Mata Network

Freehold Photo is part of the [remade-with-rust](https://github.com/remade-with-rust)
portfolio from [Mata Network](https://www.mata.network/): the default creative
toolkit for MATA's sovereign, distributed cloud.
