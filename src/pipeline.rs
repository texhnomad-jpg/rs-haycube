use crate::fs_util::{classify_inputs, move_to_trash, resolve_output_dir, FileKind};
use crate::haybale::run_haybale_batch;
use crate::models::{BatchReport, PackOptions, ProgressUpdate};
use crate::sugarcube::run_sugarcube_batch;
use std::path::PathBuf;
use std::sync::mpsc::Sender;

fn send(tx: Option<&Sender<ProgressUpdate>>, msg: ProgressUpdate) {
    if let Some(tx) = tx {
        let _ = tx.send(msg);
    }
}

/// Runs a full batch: classify -> Haybale -> Sugarcube -> optional Recycle Bin.
/// Originals are only trashed if they were successfully packed.
pub fn run_batch(
    inputs: &[PathBuf],
    opts: &PackOptions,
    tx: Option<&Sender<ProgressUpdate>>,
) -> BatchReport {
    let mut report = BatchReport::default();

    send(tx, ProgressUpdate::Stage("Scanning files...".into()));
    let (files, skipped) = classify_inputs(inputs, opts);
    report.skipped = skipped;

    if files.is_empty() {
        send(tx, ProgressUpdate::Log("Nothing to pack.".into()));
        return report;
    }

    let out_dir = resolve_output_dir(inputs, opts.output_dir.as_ref());
    send(
        tx,
        ProgressUpdate::Log(format!(
            "Found {} file(s). Output folder: {}",
            files.len(),
            out_dir.display()
        )),
    );

    let (images, texts): (Vec<_>, Vec<_>) =
        files.into_iter().partition(|f| f.kind == FileKind::Image);

    let mut to_trash: Vec<PathBuf> = Vec::new();

    if !images.is_empty() {
        match run_haybale_batch(&images, &out_dir, opts, tx) {
            Ok(o) => {
                report.images_packed = o.processed_originals.len();
                report.images_orig_bytes = o.orig_bytes;
                report.images_avif_bytes = o.avif_bytes;
                report.haybale_outputs = o.created_files;
                report.skipped.extend(o.skipped);
                report.errors.extend(o.errors);
                to_trash.extend(o.processed_originals);
            }
            Err(e) => report
                .errors
                .push((out_dir.clone(), format!("Haybale failed: {e:#}"))),
        }
    }

    if !texts.is_empty() {
        match run_sugarcube_batch(&texts, &out_dir, opts, tx) {
            Ok(o) => {
                report.text_files_packed = o.processed_originals.len();
                report.text_orig_bytes = o.orig_bytes;
                report.text_cube_bytes = o.cube_bytes;
                report.sugarcube_outputs = o.created_files;
                report.errors.extend(o.errors);
                to_trash.extend(o.processed_originals);
            }
            Err(e) => report
                .errors
                .push((out_dir.clone(), format!("Sugarcube failed: {e:#}"))),
        }
    }

    if opts.send_to_trash && !to_trash.is_empty() {
        send(
            tx,
            ProgressUpdate::Stage(format!(
                "Sending {} original(s) to the Recycle Bin...",
                to_trash.len()
            )),
        );
        let (n, errs) = move_to_trash(&to_trash);
        report.trashed_count = n;
        report.errors.extend(errs);
    }

    report
}

pub fn human_bytes(b: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

fn saved(orig: u64, new: u64) -> String {
    if orig == 0 {
        return "n/a".into();
    }
    format!("{:.0}% smaller", 100.0 * (1.0 - new as f64 / orig as f64))
}

pub fn summarize(r: &BatchReport) -> Vec<String> {
    let mut out = Vec::new();
    if r.images_packed > 0 {
        out.push(format!(
            "Haybale: {} image(s), {} -> {} ({})",
            r.images_packed,
            human_bytes(r.images_orig_bytes),
            human_bytes(r.images_avif_bytes),
            saved(r.images_orig_bytes, r.images_avif_bytes)
        ));
    }
    if r.text_files_packed > 0 {
        out.push(format!(
            "Sugarcube: {} file(s) in {} cube(s), {} -> {} ({})",
            r.text_files_packed,
            r.sugarcube_outputs.len(),
            human_bytes(r.text_orig_bytes),
            human_bytes(r.text_cube_bytes),
            saved(r.text_orig_bytes, r.text_cube_bytes)
        ));
    }
    if r.trashed_count > 0 {
        out.push(format!("Sent {} original(s) to the Recycle Bin", r.trashed_count));
    }
    if !r.skipped.is_empty() {
        out.push(format!("Skipped {} file(s):", r.skipped.len()));
        for (p, why) in r.skipped.iter().take(15) {
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("?");
            out.push(format!("  {name}: {why}"));
        }
        if r.skipped.len() > 15 {
            out.push(format!("  ...and {} more", r.skipped.len() - 15));
        }
    }
    for (p, e) in &r.errors {
        out.push(format!("ERROR {}: {e}", p.display()));
    }
    if out.is_empty() {
        out.push("Nothing was packed.".into());
    }
    out
}
