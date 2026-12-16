use crate::models::{PackOptions, ProcessMode};
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct DiscoveredFile {
    pub abs_path: PathBuf,
    pub rel_path: String,
    pub size: u64,
    pub kind: FileKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Image,
    SugarcubeText,
    SugarcubeTinyOther,
}

pub const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "ico", "avif",
];

pub const TEXT_EXTS: &[&str] = &[
    "txt", "ahk", "html", "htm", "xhtml", "xml", "json", "jsonc", "jsonl", "csv", "tsv", "md",
    "markdown", "log", "ini", "cfg", "conf", "yaml", "yml", "toml", "css", "scss", "less", "js",
    "mjs", "cjs", "ts", "tsx", "jsx", "py", "pyw", "rs", "c", "h", "cpp", "hpp", "cc", "cs",
    "java", "go", "rb", "php", "lua", "bat", "cmd", "ps1", "psm1", "sh", "bash", "zsh", "svg",
    "sql", "reg", "srt", "vtt", "ass", "ssa", "nfo", "eml", "m3u", "m3u8", "url", "desktop",
    "plist", "rtf", "tex", "bib", "diff", "patch", "env", "gitignore", "gitattributes",
];

pub const NEVER_INGEST_EXTS: &[&str] = &[
    "scube", "avif", "zip", "7z", "rar", "gz", "bz2", "xz", "zst", "tar", "exe", "dll", "sys",
    "msi", "cab", "iso", "mp4", "mkv", "avi", "mov", "webm", "mp3", "flac", "ogg", "wav", "aac",
    "pdf", "lnk",
];

pub fn ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn is_haycube_artifact(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    name.ends_with(".scube")
        || name.ends_with(".haybale.json")
        || (name.starts_with("haybale_") && name.ends_with(".avif"))
        || name.contains(".haycube_tmp")
}

pub fn classify_inputs(
    inputs: &[PathBuf],
    opts: &PackOptions,
) -> (Vec<DiscoveredFile>, Vec<(PathBuf, String)>) {
    let mut seen = HashSet::<PathBuf>::new();
    let mut accepted = Vec::new();
    let mut skipped = Vec::new();

    for input in inputs {
        let abs_root = fs::canonicalize(input).unwrap_or_else(|_| input.clone());
        if input.is_dir() {
            let root_name = input
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("root")
                .to_string();
            for entry in WalkDir::new(input).follow_links(false).into_iter() {
                let Ok(entry) = entry else { continue };
                if !entry.file_type().is_file() {
                    continue;
                }
                let p = entry.path().to_path_buf();
                let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
                if !seen.insert(canon) {
                    continue;
                }
                let rel = p
                    .strip_prefix(input)
                    .map(|r| format!("{}/{}", root_name, normalize_rel(r)))
                    .unwrap_or_else(|_| file_name_or_unknown(&p));
                classify_one(p, rel, opts, &mut accepted, &mut skipped);
            }
        } else if input.is_file() {
            if !seen.insert(abs_root) {
                continue;
            }
            let rel = file_name_or_unknown(input);
            classify_one(input.clone(), rel, opts, &mut accepted, &mut skipped);
        } else {
            skipped.push((input.clone(), "Path does not exist".to_string()));
        }
    }

    accepted.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    (accepted, skipped)
}

fn classify_one(
    path: PathBuf,
    rel_path: String,
    opts: &PackOptions,
    accepted: &mut Vec<DiscoveredFile>,
    skipped: &mut Vec<(PathBuf, String)>,
) {
    if is_haycube_artifact(&path) {
        skipped.push((path, "Skipped existing HayCube artifact".to_string()));
        return;
    }

    let size = match fs::metadata(&path) {
        Ok(m) => m.len(),
        Err(e) => {
            skipped.push((path, format!("Metadata error: {e}")));
            return;
        }
    };

    let ext = ext_lower(&path);

    if IMAGE_EXTS.contains(&ext.as_str()) {
        if opts.mode == ProcessMode::Sugarcube {
            skipped.push((path, "Skipped image (Sugarcube-only mode)".to_string()));
        } else {
            accepted.push(DiscoveredFile {
                abs_path: path,
                rel_path,
                size,
                kind: FileKind::Image,
            });
        }
        return;
    }

    if TEXT_EXTS.contains(&ext.as_str()) {
        if opts.mode == ProcessMode::Haybale {
            skipped.push((path, "Skipped text file (Haybale-only mode)".to_string()));
        } else {
            accepted.push(DiscoveredFile {
                abs_path: path,
                rel_path,
                size,
                kind: FileKind::SugarcubeText,
            });
        }
        return;
    }

    if opts.mode != ProcessMode::Haybale
        && opts.sugarcube_include_any_tiny
        && size <= opts.sugarcube_tiny_threshold_bytes
        && !NEVER_INGEST_EXTS.contains(&ext.as_str())
    {
        accepted.push(DiscoveredFile {
            abs_path: path,
            rel_path,
            size,
            kind: FileKind::SugarcubeTinyOther,
        });
        return;
    }

    if ext == "avif" {
        skipped.push((path, "Already AVIF (skipped)".to_string()));
    } else {
        skipped.push((path, "Unsupported or binary file type".to_string()));
    }
}

pub fn normalize_rel(p: &Path) -> String {
    p.components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str().map(|x| x.to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub fn file_name_or_unknown(p: &Path) -> String {
    p.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string()
}

/// Determines a sensible output directory from user override or dropped paths.
pub fn resolve_output_dir(inputs: &[PathBuf], explicit: Option<&PathBuf>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.clone();
    }
    if inputs.len() == 1 && inputs[0].is_dir() {
        return inputs[0].clone();
    }
    if let Some(first) = inputs.first() {
        if let Some(parent) = first.parent() {
            if !parent.as_os_str().is_empty() {
                return parent.to_path_buf();
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Creates a file marked with Windows `FILE_ATTRIBUTE_NOT_CONTENT_INDEXED` (0x2000)
/// so Windows Search Indexer does not crawl its contents.
pub fn create_non_indexed_file(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed creating dir {}", parent.display()))?;
        }
    }

    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_ATTRIBUTE_ARCHIVE (0x20) | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED (0x2000)
        opts.attributes(0x0000_2020);
    }

    opts.open(path)
        .with_context(|| format!("Failed creating {}", path.display()))
}

pub fn write_non_indexed_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("haycube_tmp");
    {
        let mut f = create_non_indexed_file(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
    }
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).with_context(|| format!("Failed renaming to {}", path.display()))?;
    Ok(())
}

/// Sends files to the OS Recycle Bin / Trash cleanly.
/// Returns the count successfully moved to trash and any per-file errors.
pub fn move_to_trash(paths: &[PathBuf]) -> (usize, Vec<(PathBuf, String)>) {
    if paths.is_empty() {
        return (0, Vec::new());
    }
    match trash::delete_all(paths) {
        Ok(()) => (paths.len(), Vec::new()),
        Err(_) => {
            // Fall back to one-by-one so one locked file doesn't stop the rest
            let mut ok = 0;
            let mut errs = Vec::new();
            for p in paths {
                match trash::delete(p) {
                    Ok(()) => ok += 1,
                    Err(e) => errs.push((p.clone(), format!("Recycle Bin error: {e}"))),
                }
            }
            (ok, errs)
        }
    }
}
