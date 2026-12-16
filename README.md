# HayCube

**Haybale** and **Sugarcube**: a drag-and-drop file packer written in Rust that keeps tiny files out of your search indexer.

Folders full of thumbnails, scripts, and config files bloat Windows Search with thousands of entries that nobody will ever search for. HayCube bundles them into a few compact archives, so the indexer sees a handful of files instead of thousands.

| Mode | What it packs | What you get |
|---|---|---|
| **Haybale** | Images | 256×256 AVIF thumbnails arranged on a 5×5 or 10×10 grid, plus a JSON index |
| **Sugarcube** | Text and other tiny, highly compressible files | A solid-compressed `.scube` archive with an index and an editable notes system |
| **Auto** | Both | Images go to Haybale, text and tiny files go to Sugarcube |

An optional **Send to Trash** tick moves the originals to the Recycle Bin once they've been packed. Nothing is permanently erased, and you empty the bin yourself.

---

## Why?

- **Fewer indexed files.** 1,000+ tiny files and filenames that only need to exist as thumbnails become a few grid images.
- **Large images get a second life.** Instead of being deleted for offering minimal value, they are crunched into AVIF tiles and recorded in a small index.
- **Text the indexer can't read into.** `.txt`, `.ahk`, `.html`, `.xml` and friends are collated into gzip-compressed archives. Text compresses extremely well, so a cube is a fraction of the size of its contents.

All output files are created with the Windows `FILE_ATTRIBUTE_NOT_CONTENT_INDEXED` attribute, so Windows Search does not crawl their contents.

---

## Haybale (images)

Supported inputs: `png`, `jpg`/`jpeg`, `webp`, `gif`, `bmp`, `tif`/`tiff`, `ico`.

For each image, HayCube:

1. Decodes it (in parallel across CPU cores via [rayon](https://crates.io/crates/rayon)).
2. **Auto-trims** transparent margins, or a uniform border detected from the four corners.
3. Fits it onto a **256×256** tile (aspect ratio preserved, with a 4% margin). Optionally it can crop to fill the tile instead, anchored to the top so faces and subjects stay in frame.
4. Places tiles on a **5×5 (25 tiles)** or **10×10 (100 tiles)** grid and encodes the sheet as a single AVIF.

When there are more images than fit on one grid, extra sheets are created automatically.

Animated GIFs are skipped by default so you don't lose their animation.

### Haybale index

Each sheet gets a `.haybale.json` index recording the grid layout and, for every tile:

- its row, column, and pixel position on the sheet
- the original filename and relative path
- the original width, height, and size in bytes
- a short SHA-256 fingerprint
- a free-form `note` field

The index also stores per-sheet statistics (original bytes vs. AVIF bytes and the percentage saved), plus the batch note and tags you supplied.

> Haybale is lossy. Tiles are 256×256 thumbnails, not full-resolution copies. Keep your originals until you're happy with the results (or use Send to Trash so they stay recoverable).

---

## Sugarcube (text and tiny files)

Text-like extensions are ingested automatically, including `txt`, `ahk`, `html`, `xml`, `json`, `csv`, `md`, `log`, `ini`, `yaml`, `toml`, `css`, `js`, `ts`, `py`, `rs`, `bat`, `ps1`, `sh`, `svg`, `sql`, `srt`, `eml`, and many more (see `TEXT_EXTS` in `fs_util.rs` for the full list).

Optionally, **any other tiny file** (up to 64 KiB by default) can be included. Already-compressed or binary formats such as archives, executables, video, audio, PDFs, and shortcuts are never ingested.

### How a `.scube` works

- All files in a cube are concatenated into one **solid stream** and gzip-compressed at maximum level, which is where the big savings on text come from.
- **Duplicate files are stored once.** Files are de-duplicated by SHA-256, and each entry just points at the shared data.
- A compressed JSON **manifest** records every file's name, relative path, extension, size, offset, SHA-256, and modified time.
- Files are packed into cubes in sorted path order.

### Cube size limits

You may wonder if there's a point to capping how many files go into one cube. There is, because a solid stream has to be decompressed in full to read any single file. HayCube caps each cube by **both** file count and raw size, and starts a new cube when either limit is hit:

| Setting | Default |
|---|---|
| Max files per cube | 300 |
| Max raw bytes per cube | 8 MiB |

Both are configurable in the pack options. With the defaults, opening any file means decompressing at most 8 MiB, which is effectively instant.

### Notes and metadata

Each cube has a **cube note** and **tags**, and every file inside has its own **note**. You can edit all of these later **without recompressing the payload**, so attaching a reminder like "hotkey script for old project" is cheap.

### Extracting and exporting

- **Extract** all files, or a selection, back to a folder. Every file's SHA-256 is verified on the way out, and entry paths are sanitised so a crafted archive can't write outside the destination folder.
- **Export to ZIP** converts a cube to a standard `.zip` (with the manifest included as `_SUGARCUBE_INDEX.json`), so you're never locked into the format.

### File format

For anyone who wants to read `.scube` files with their own tools:

```
8 bytes   magic            "SCUBE01\0"
4 bytes   manifest length  (u32, little-endian)
N bytes   manifest         (gzip-compressed JSON)
8 bytes   payload length   (u64, little-endian)
M bytes   payload          (gzip-compressed solid stream)
```

After writing a cube, HayCube reads its manifest back as a sanity check before the originals are marked as safe to trash.

---

## Send to Trash

Tick **Send to Trash** and the original files that were successfully packed are moved to the Recycle Bin using the [`trash`](https://crates.io/crates/trash) crate. Files that failed to pack are left alone. If a bulk trash operation fails (for example, because one file is locked), HayCube retries file by file so one stubborn file doesn't stop the rest.

Nothing is ever permanently deleted by the tool.

---

## Behaviour details

- **Output location:** if you drop a single folder, output goes into that folder. Otherwise it goes next to the first dropped item, unless you choose an output folder.
- **Folders are scanned recursively**, and symlinks are not followed. Files reached by multiple paths are only processed once.
- **HayCube's own output is never re-ingested.** `.scube` files, `haybale_*.avif` sheets, and `.haybale.json` indexes are skipped, as are existing AVIF files.
- **Safe writes:** output is written to a temporary file and then renamed into place, so an interrupted run won't leave a half-written archive.
- **Unique names:** outputs are named with a timestamp and sequence number (e.g. `haybale_20260101_120000_001.avif`, `sugarcube_20260101_120000_001.scube`), and never overwrite each other.

---

## Options

| Option | Default | Description |
|---|---|---|
| Mode | Auto | Auto, Haybale only, or Sugarcube only |
| Grid size | 5×5 | 5×5 (25 tiles) or 10×10 (100 tiles) |
| Tile size | 256 | Tile edge length in pixels |
| Crop to fill | Off | Fill the whole tile instead of fitting with margins |
| Trim tolerance | 18 | How closely border pixels must match to be trimmed |
| Margin fraction | 0.04 | Padding around the image inside its tile |
| AVIF quality | 50 | 1-100 |
| AVIF speed | 5 | 1-10 (higher is faster but larger) |
| Skip animated GIFs | On | Leave animated GIFs untouched |
| Sugarcube max files | 300 | Files per cube |
| Sugarcube max raw bytes | 8 MiB | Uncompressed bytes per cube |
| Include any tiny file | Off | Also ingest non-text files under the size threshold |
| Tiny file threshold | 64 KiB | Size limit for the option above |
| Send to Trash | Off | Move packed originals to the Recycle Bin |
| Batch note / tags | empty | Written into every index and manifest produced in the run |
| Output directory | auto | Override where output is written |

---

## Building

Requires a recent stable [Rust toolchain](https://rustup.rs). On Windows you'll also want [NASM](https://www.nasm.us/) on your `PATH`, which the AVIF encoder uses for its fast SIMD code (the GitHub workflows install it automatically).

```bash
git clone https://github.com/<your-username>/<repo-name>.git
cd <repo-name>
cargo build --release
```

Run the unit tests with `cargo test`.

## Usage

### Window (drag and drop)

Run `haycube.exe` and drop files or folders onto the window, or drag them straight onto the `.exe` to open the window with them already queued. Then:

1. Pick a mode (Auto, Haybale only, or Sugarcube only) and a grid size.
2. Optionally tick **Send originals to the Recycle Bin**, add a note and tags, or choose an output folder.
3. Press **Process**. Progress and a before/after size summary appear in the log.

The **Sugarcube tools** section lets you extract a `.scube` or export it to a ZIP.

### Command line

Add `--cli` to run headless in the terminal:

```bash
# Auto mode: images -> Haybale, text -> Sugarcube
haycube --cli "D:\Downloads\junk"

# 10x10 Haybale grids only, then trash the originals
haycube --cli --mode haybale --grid 10 --trash "D:\Picturethumbs"

# Tag and annotate a batch, write output somewhere specific
haycube --cli --note "old AHK scripts" --tag scripts --tag 2019 --out "D:\Archive" "D:\Scripts"
```

Sugarcube utilities:

```bash
haycube list      archive.scube
haycube extract   archive.scube -o restored/
haycube export-zip archive.scube -o archive.zip
haycube note      archive.scube --cube-note "old scripts" --tag ahk
haycube note      archive.scube --entry 3 --text "my main hotkey file"
```

Run `haycube --help` for every flag (`--quality`, `--speed`, `--crop-fill`, `--tiny`, `--max-files`, `--max-mib`, and so on).

## Releases

Pushing a tag that starts with `v` triggers the **Windows Release** GitHub Actions workflow. It runs the tests, builds `haycube.exe` for `x86_64-pc-windows-msvc`, and attaches two files to a new GitHub Release:

- `haycube-windows-x86_64.exe`: the standalone executable
- `haycube-windows-x86_64.zip`: the exe plus this README

```bash
git tag v0.1.0
git push origin v0.1.0
```

You can also run the workflow manually from the Actions tab, which uploads the same files as a workflow artifact instead of a release. A separate **CI** workflow runs `cargo check` and `cargo test` on every push to `main`/`master` and on pull requests.

Download the latest build from the [Releases](../../releases) page. No installer is needed.
