# HayCube

Drag-and-drop Rust file cruncher built to keep Windows Search Indexer bloat down while preserving thumbnails and tiny text/script files in compact, searchable archives.

<img width="1272" height="927" alt="image" src="https://github.com/user-attachments/assets/426a68f4-5656-45c9-88f0-8ef001b948db" />


## Features

1. **Staging Queue GUI (`haycube.exe`)**
   - Double-click `haycube.exe` to open the GUI.
   - Drag & drop files or folders multiple times into the **Staging Queue** before clicking **Make Haybale**, **Make Sugarcube**, or **Make Both (Auto)**.
   - Optional **Send processed originals to Recycle Bin (`send2trash`)** checkbox.
   - Attach **Batch Notes** and **Tags** to archive metadata.

2. **Haybale Maker (Images -> 5x5 / 10x10 AVIF Grid + `.haybale.json`)**
   - Trims uniform borders / transparent margins, resizes to `256x256` (fit with margin or top-anchored `--crop`), and packs systematically into `5x5` (25 tiles) or `10x10` (100 tiles) `.avif` sheets.
   - Writes a compact `.haybale.json` index with exact `(row, col, x, y, w, h)`, original filenames, dimensions, SHA-256 prefix, and editable notes.
   - Marks output files with `FILE_ATTRIBUTE_NOT_CONTENT_INDEXED` on Windows.

3. **Sugarcube Maker (Text & Tiny Files -> `.scube` + `.sugarcube.json`)**
   - Collates `.txt`, `.ahk`, `.html`, `.xml`, `.json`, `.md`, `.csv`, `.log`, `.ini`, scripts, etc. into solid Gzip-compressed `.scube` archives (with content deduplication) plus a companion `.sugarcube.json` index.
   - Defaults to **300 files or 8 MiB uncompressed** per Sugarcube (whichever hits first) for fast random-access inspection and strong cross-file compression.

4. **Undo / Unpack & Inspect**
   - Open or drop any `.scube`, `.sugarcube.json`, or `.haybale.json` onto `haycube.exe` (or use the **Undo / Inspect** tab, `--undo`, or `haycube_drop_undo.bat`) to preview entries, edit/save notes, export `.zip`, or unpack files back out.
   - Built-in pure-Rust AVIF decoding (`avif-parse` + `rav1d`) unpacks Haybale `.avif` tiles directly to PNGs without needing `ffmpeg` or ImageMagick.

## GitHub Actions Releases

Push a tag starting with `v` (e.g. `git tag v0.1.0 && git push origin v0.1.0`) to trigger `.github/workflows/release.yml`, which builds `haycube.exe` for Windows `x86_64` and attaches both `haycube-windows-x86_64.exe` and `haycube-windows-x86_64.zip` to the GitHub Release.
