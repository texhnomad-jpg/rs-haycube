use crate::fs_util::{write_non_indexed_bytes, DiscoveredFile};
use crate::models::{PackOptions, ProgressUpdate, SugarcubeEntry, SugarcubeManifest};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::Sender;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const MAGIC: &[u8; 8] = b"SCUBE01\0";

pub struct SugarcubeBatchOutcome {
    pub created_files: Vec<PathBuf>,
    pub processed_originals: Vec<PathBuf>,
    pub orig_bytes: u64,
    pub cube_bytes: u64,
    pub errors: Vec<(PathBuf, String)>,
}

fn gzip_compress(data: &[u8]) -> Result<Vec<u8>> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::best());
    enc.write_all(data)?;
    Ok(enc.finish()?)
}

fn gzip_decompress(data: &[u8]) -> Result<Vec<u8>> {
    let mut dec = GzDecoder::new(data);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)?;
    Ok(out)
}

fn chunk_files(
    files: &[DiscoveredFile],
    max_files: usize,
    max_raw_bytes: u64,
) -> Vec<Vec<DiscoveredFile>> {
    let max_files = max_files.max(1);
    let max_raw_bytes = max_raw_bytes.max(1024);
    let mut chunks: Vec<Vec<DiscoveredFile>> = Vec::new();
    let mut cur: Vec<DiscoveredFile> = Vec::new();
    let mut cur_bytes: u64 = 0;

    for f in files {
        let would_exceed_count = cur.len() >= max_files;
        let would_exceed_bytes = !cur.is_empty() && (cur_bytes.saturating_add(f.size) > max_raw_bytes);
        if would_exceed_count || would_exceed_bytes {
            chunks.push(std::mem::take(&mut cur));
            cur_bytes = 0;
        }
        cur_bytes = cur_bytes.saturating_add(f.size);
        cur.push(f.clone());
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

pub fn run_sugarcube_batch(
    files: &[DiscoveredFile],
    out_dir: &Path,
    opts: &PackOptions,
    progress_tx: Option<&Sender<ProgressUpdate>>,
) -> Result<SugarcubeBatchOutcome> {
    let mut outcome = SugarcubeBatchOutcome {
        created_files: Vec::new(),
        processed_originals: Vec::new(),
        orig_bytes: 0,
        cube_bytes: 0,
        errors: Vec::new(),
    };

    if files.is_empty() {
        return Ok(outcome);
    }

    let chunks = chunk_files(
        files,
        opts.sugarcube_max_files,
        opts.sugarcube_max_raw_bytes,
    );
    let total_cubes = chunks.len();
    let stamp = Utc::now().format("%Y%m%d_%H%M%S").to_string();

    if let Some(tx) = progress_tx {
        let _ = tx.send(ProgressUpdate::Stage(format!(
            "Compressing {} file(s) into {} Sugarcube(s)...",
            files.len(),
            total_cubes
        )));
    }

    for (idx, chunk) in chunks.iter().enumerate() {
        let cube_num = idx + 1;
        if let Some(tx) = progress_tx {
            let _ = tx.send(ProgressUpdate::Progress {
                done: idx,
                total: total_cubes,
                detail: format!("Packing Sugarcube {cube_num}/{total_cubes} ({} files)...", chunk.len()),
            });
        }

        let mut solid_stream = Vec::<u8>::new();
        let mut dedup_map: HashMap<String, (u64, u64)> = HashMap::new();
        let mut entries = Vec::<SugarcubeEntry>::new();
        let mut chunk_orig_bytes = 0u64;
        let mut dedup_count = 0usize;
        let mut chunk_originals = Vec::<PathBuf>::new();

        for df in chunk {
            let raw = match fs::read(&df.abs_path) {
                Ok(b) => b,
                Err(e) => {
                    outcome
                        .errors
                        .push((df.abs_path.clone(), format!("Read failed: {e}")));
                    continue;
                }
            };

            let sha256 = hex::encode(Sha256::digest(&raw));
            let raw_size = raw.len() as u64;
            chunk_orig_bytes += raw_size;

            let offset = if let Some(&(existing_off, existing_len)) = dedup_map.get(&sha256) {
                if existing_len == raw_size {
                    dedup_count += 1;
                    existing_off
                } else {
                    let off = solid_stream.len() as u64;
                    solid_stream.extend_from_slice(&raw);
                    off
                }
            } else {
                let off = solid_stream.len() as u64;
                solid_stream.extend_from_slice(&raw);
                dedup_map.insert(sha256.clone(), (off, raw_size));
                off
            };

            let modified_utc = fs::metadata(&df.abs_path)
                .ok()
                .and_then(|m| m.modified().ok())
                .map(|st| {
                    let dt: DateTime<Utc> = st.into();
                    dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                });

            let name = df
                .abs_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string();
            let ext = df
                .abs_path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();

            entries.push(SugarcubeEntry {
                id: entries.len(),
                name,
                rel_path: df.rel_path.clone(),
                ext,
                raw_size,
                offset,
                sha256,
                modified_utc,
                note: String::new(),
            });
            chunk_originals.push(df.abs_path.clone());
        }

        if entries.is_empty() {
            continue;
        }

        let compressed_payload = gzip_compress(&solid_stream)?;
        let manifest = SugarcubeManifest {
            version: 1,
            created_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            cube_note: opts.batch_note.clone(),
            tags: opts.batch_tags.clone(),
            total_files: entries.len(),
            total_raw_bytes: chunk_orig_bytes,
            unique_stream_bytes: solid_stream.len() as u64,
            compressed_payload_bytes: compressed_payload.len() as u64,
            deduplicated_count: dedup_count,
            entries,
        };

        let manifest_json = serde_json::to_vec(&manifest)?;
        let compressed_manifest = gzip_compress(&manifest_json)?;

        let cube_path = unique_scube_path(out_dir, &stamp, cube_num);
        let json_path = cube_path.with_extension("sugarcube.json");
        let assembled = assemble_scube(&compressed_manifest, &compressed_payload)?;
        write_non_indexed_bytes(&cube_path, &assembled)?;

        let pretty_json = serde_json::to_vec_pretty(&manifest)?;
        write_non_indexed_bytes(&json_path, &pretty_json)?;

        // Round-trip sanity check before marking originals safe to trash
        let _verified = read_sugarcube_manifest(&cube_path)
            .with_context(|| format!("Verification failed for {}", cube_path.display()))?;

        let cube_file_size = fs::metadata(&cube_path)?.len();
        outcome.orig_bytes += chunk_orig_bytes;
        outcome.cube_bytes += cube_file_size;
        outcome.created_files.push(cube_path);
        outcome.created_files.push(json_path);
        outcome.processed_originals.extend(chunk_originals);
    }

    if let Some(tx) = progress_tx {
        let _ = tx.send(ProgressUpdate::Progress {
            done: total_cubes,
            total: total_cubes,
            detail: "Sugarcube packing complete.".to_string(),
        });
    }

    Ok(outcome)
}

fn unique_scube_path(dir: &Path, stamp: &str, seq: usize) -> PathBuf {
    let mut attempt = 0usize;
    loop {
        let name = if attempt == 0 {
            format!("sugarcube_{stamp}_{seq:03}.scube")
        } else {
            format!("sugarcube_{stamp}_{seq:03}_{attempt}.scube")
        };
        let p = dir.join(name);
        if !p.exists() {
            return p;
        }
        attempt += 1;
    }
}

fn assemble_scube(compressed_manifest: &[u8], compressed_payload: &[u8]) -> Result<Vec<u8>> {
    let m_len: u32 = compressed_manifest
        .len()
        .try_into()
        .context("Manifest exceeds 4 GiB")?;
    let p_len: u64 = compressed_payload.len() as u64;

    let mut out = Vec::with_capacity(8 + 4 + compressed_manifest.len() + 8 + compressed_payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&m_len.to_le_bytes());
    out.extend_from_slice(compressed_manifest);
    out.extend_from_slice(&p_len.to_le_bytes());
    out.extend_from_slice(compressed_payload);
    Ok(out)
}

pub fn read_sugarcube_manifest(path: &Path) -> Result<SugarcubeManifest> {
    let f = File::open(path).with_context(|| format!("Failed opening {}", path.display()))?;
    let mut r = BufReader::new(f);

    let mut magic = [0u8; 8];
    r.read_exact(&mut magic)?;
    if &magic != MAGIC {
        bail!("Not a valid Sugarcube (.scube) archive: {}", path.display());
    }

    let mut m_len_buf = [0u8; 4];
    r.read_exact(&mut m_len_buf)?;
    let m_len = u32::from_le_bytes(m_len_buf) as usize;

    let mut compressed_manifest = vec![0u8; m_len];
    r.read_exact(&mut compressed_manifest)?;
    let json_bytes = gzip_decompress(&compressed_manifest)?;
    let manifest: SugarcubeManifest = serde_json::from_slice(&json_bytes)?;
    Ok(manifest)
}

fn read_sugarcube_full(path: &Path) -> Result<(SugarcubeManifest, Vec<u8>)> {
    let f = File::open(path).with_context(|| format!("Failed opening {}", path.display()))?;
    let mut r = BufReader::new(f);

    let mut magic = [0u8; 8];
    r.read_exact(&mut magic)?;
    if &magic != MAGIC {
        bail!("Not a valid Sugarcube (.scube) archive: {}", path.display());
    }

    let mut m_len_buf = [0u8; 4];
    r.read_exact(&mut m_len_buf)?;
    let m_len = u32::from_le_bytes(m_len_buf) as usize;

    let mut compressed_manifest = vec![0u8; m_len];
    r.read_exact(&mut compressed_manifest)?;
    let json_bytes = gzip_decompress(&compressed_manifest)?;
    let manifest: SugarcubeManifest = serde_json::from_slice(&json_bytes)?;

    let mut p_len_buf = [0u8; 8];
    r.read_exact(&mut p_len_buf)?;
    let p_len = u64::from_le_bytes(p_len_buf) as usize;

    let mut compressed_payload = vec![0u8; p_len];
    r.read_exact(&mut compressed_payload)?;
    Ok((manifest, compressed_payload))
}

/// Updates the cube note, tags, and per-entry notes without recompressing the payload.
/// Also updates the companion `.sugarcube.json` index file.
pub fn update_sugarcube_metadata(path: &Path, updated: &SugarcubeManifest) -> Result<()> {
    let (_old_manifest, compressed_payload) = read_sugarcube_full(path)?;
    let manifest_json = serde_json::to_vec(updated)?;
    let compressed_manifest = gzip_compress(&manifest_json)?;
    let assembled = assemble_scube(&compressed_manifest, &compressed_payload)?;
    write_non_indexed_bytes(path, &assembled)?;
    let json_path = path.with_extension("sugarcube.json");
    let pretty_json = serde_json::to_vec_pretty(updated)?;
    write_non_indexed_bytes(&json_path, &pretty_json)?;
    Ok(())
}

pub fn read_sugarcube_entry_bytes(path: &Path, entry_id: usize) -> Result<(SugarcubeEntry, Vec<u8>)> {
    let (manifest, compressed_payload) = read_sugarcube_full(path)?;
    let entry = manifest
        .entries
        .iter()
        .find(|e| e.id == entry_id)
        .cloned()
        .with_context(|| format!("Entry id {entry_id} not found"))?;
    let solid = gzip_decompress(&compressed_payload)?;
    let start = entry.offset as usize;
    let end = start.saturating_add(entry.raw_size as usize);
    if end > solid.len() {
        bail!("Corrupt Sugarcube offset for {}", entry.rel_path);
    }
    let slice = solid[start..end].to_vec();
    Ok((entry, slice))
}

pub fn sanitize_rel_path(rel: &str) -> PathBuf {
    let mut clean = PathBuf::new();
    for comp in Path::new(rel).components() {
        if let Component::Normal(part) = comp {
            let s = part.to_string_lossy();
            let safe: String = s
                .chars()
                .map(|c| match c {
                    '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
                    _ => c,
                })
                .collect();
            if !safe.is_empty() && safe != "." && safe != ".." {
                clean.push(safe);
            }
        }
    }
    if clean.as_os_str().is_empty() {
        clean.push("extracted_file");
    }
    clean
}

/// Extracts all (or selected) entries from a `.scube` archive into `dest_dir`.
pub fn extract_sugarcube(
    scube_path: &Path,
    dest_dir: &Path,
    selected_ids: Option<&[usize]>,
) -> Result<usize> {
    let (manifest, compressed_payload) = read_sugarcube_full(scube_path)?;
    let solid = gzip_decompress(&compressed_payload)?;
    fs::create_dir_all(dest_dir)?;

    let mut extracted = 0usize;
    for entry in &manifest.entries {
        if let Some(ids) = selected_ids {
            if !ids.contains(&entry.id) {
                continue;
            }
        }

        let start = entry.offset as usize;
        let end = start.saturating_add(entry.raw_size as usize);
        if end > solid.len() {
            bail!("Corrupt entry bounds for {}", entry.rel_path);
        }
        let data = &solid[start..end];
        let digest = hex::encode(Sha256::digest(data));
        if digest != entry.sha256 {
            bail!(
                "SHA-256 mismatch extracting {} (expected {}, got {})",
                entry.rel_path,
                entry.sha256,
                digest
            );
        }

        let safe_rel = sanitize_rel_path(&entry.rel_path);
        let target = dest_dir.join(safe_rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, data)?;
        extracted += 1;
    }

    Ok(extracted)
}

/// Exports a `.scube` archive to a standard `.zip` file (including `_SUGARCUBE_INDEX.json`).
pub fn export_sugarcube_to_zip(scube_path: &Path, zip_path: &Path) -> Result<()> {
    let (manifest, compressed_payload) = read_sugarcube_full(scube_path)?;
    let solid = gzip_decompress(&compressed_payload)?;

    let file = File::create(zip_path)?;
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let index_json = serde_json::to_vec_pretty(&manifest)?;
    zip.start_file("_SUGARCUBE_INDEX.json", options)?;
    zip.write_all(&index_json)?;

    for entry in &manifest.entries {
        let start = entry.offset as usize;
        let end = start.saturating_add(entry.raw_size as usize);
        if end > solid.len() {
            bail!("Corrupt entry bounds for {}", entry.rel_path);
        }
        let zip_entry_name = sanitize_rel_path(&entry.rel_path)
            .to_string_lossy()
            .replace('\\', "/");
        zip.start_file(zip_entry_name, options)?;
        zip.write_all(&solid[start..end])?;
    }

    zip.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_util::FileKind;

    #[test]
    fn sugarcube_pack_dedup_note_edit_and_extract() {
        let tmp = std::env::temp_dir().join(format!(
            "haycube_test_sc_{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(2)
        ));
        fs::create_dir_all(&tmp).unwrap();

        let p1 = tmp.join("a.txt");
        let p2 = tmp.join("b.ahk");
        let p3 = tmp.join("a_copy.txt");

        let body1 = "hello world repeated line\n".repeat(40);
        let body2 = "#NoEnv\nSendMode Input\n^j::MsgBox Hello!\n".repeat(20);
        fs::write(&p1, &body1).unwrap();
        fs::write(&p2, &body2).unwrap();
        fs::write(&p3, &body1).unwrap();

        let files = vec![
            DiscoveredFile {
                abs_path: p1.clone(),
                rel_path: "sub/a.txt".into(),
                size: body1.len() as u64,
                kind: FileKind::SugarcubeText,
            },
            DiscoveredFile {
                abs_path: p2.clone(),
                rel_path: "b.ahk".into(),
                size: body2.len() as u64,
                kind: FileKind::SugarcubeText,
            },
            DiscoveredFile {
                abs_path: p3.clone(),
                rel_path: "a_copy.txt".into(),
                size: body1.len() as u64,
                kind: FileKind::SugarcubeText,
            },
        ];

        let mut opts = PackOptions::default();
        opts.batch_note = "initial archive".into();
        opts.batch_tags = vec!["scripts".into()];

        let out = run_sugarcube_batch(&files, &tmp, &opts, None).unwrap();
        assert_eq!(out.created_files.len(), 2);
        let scube_path = &out.created_files[0];
        let json_path = &out.created_files[1];
        assert!(json_path.exists());

        let mut manifest = read_sugarcube_manifest(scube_path).unwrap();
        assert_eq!(manifest.total_files, 3);
        assert_eq!(manifest.deduplicated_count, 1);
        assert_eq!(manifest.cube_note, "initial archive");

        // Edit metadata notes without touching payload
        manifest.cube_note = "updated archive note".into();
        manifest.entries[1].note = "hotkey script".into();
        update_sugarcube_metadata(scube_path, &manifest).unwrap();

        let manifest2 = read_sugarcube_manifest(scube_path).unwrap();
        assert_eq!(manifest2.cube_note, "updated archive note");
        assert_eq!(manifest2.entries[1].note, "hotkey script");

        // Extract and verify exact contents
        let extract_dir = tmp.join("out");
        let n = extract_sugarcube(scube_path, &extract_dir, None).unwrap();
        assert_eq!(n, 3);
        assert_eq!(fs::read_to_string(extract_dir.join("sub/a.txt")).unwrap(), body1);
        assert_eq!(fs::read_to_string(extract_dir.join("b.ahk")).unwrap(), body2);
        assert_eq!(fs::read_to_string(extract_dir.join("a_copy.txt")).unwrap(), body1);

        // Export to zip
        let zip_path = tmp.join("export.zip");
        export_sugarcube_to_zip(scube_path, &zip_path).unwrap();
        assert!(zip_path.exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sanitize_rel_path_blocks_traversal() {
        let p = sanitize_rel_path("../../Windows/System32/evil:name.txt");
        assert!(!p.is_absolute());
        let s = p.to_string_lossy();
        assert!(!s.contains(".."));
        assert!(!s.contains(':'));
    }
}
