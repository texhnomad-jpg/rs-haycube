mod avif_decode;
mod fs_util;
mod gui;
mod haybale;
mod models;
mod sugarcube;

use crate::gui::{execute_batch, is_inspectable_file, HayCubeApp};
use crate::haybale::unpack_haybale;
use crate::models::{GridSize, PackOptions, ProcessMode};
use crate::sugarcube::extract_sugarcube;
use anyhow::Result;
use clap::{Parser, ValueEnum};
use eframe::egui;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliMode {
    Auto,
    Haybale,
    Sugarcube,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliGrid {
    #[value(name = "5x5")]
    Grid5x5,
    #[value(name = "10x10")]
    Grid10x10,
}

#[derive(Parser, Debug)]
#[command(
    name = "haycube",
    version,
    about = "Drag-and-drop Haybale (AVIF grid) & Sugarcube (solid gzip + JSON index) cruncher."
)]
struct Cli {
    /// Files or folders to process (drag-and-drop onto haycube.exe or pass via CLI)
    #[arg(value_name = "PATHS")]
    paths: Vec<PathBuf>,

    /// Force opening the interactive GUI (even when paths are passed)
    #[arg(long)]
    gui: bool,

    /// Force headless CLI mode
    #[arg(long)]
    cli: bool,

    /// Undo / unpack .scube, .sugarcube.json, or .haybale.json files into extracted folders
    #[arg(long, alias = "unpack")]
    undo: bool,

    /// Processing mode
    #[arg(long, value_enum, default_value_t = CliMode::Auto)]
    mode: CliMode,

    /// Haybale grid layout
    #[arg(long, value_enum, default_value_t = CliGrid::Grid5x5)]
    grid: CliGrid,

    /// Tile size in pixels for Haybale
    #[arg(long, default_value_t = 256)]
    size: u32,

    /// Crop to fill square (top-anchored) instead of fitting with margin
    #[arg(long)]
    crop: bool,

    /// AVIF quality (1-100)
    #[arg(long, default_value_t = 50)]
    quality: u8,

    /// AVIF encode speed (1=slowest/smallest, 10=fastest)
    #[arg(long, default_value_t = 5)]
    speed: u8,

    /// Send processed originals to Recycle Bin after archive verification
    #[arg(long, alias = "trash")]
    send2trash: bool,

    /// Max files per Sugarcube
    #[arg(long, default_value_t = 300)]
    max_files: usize,

    /// Max uncompressed MiB per Sugarcube
    #[arg(long, default_value_t = 8)]
    max_mib: u64,

    /// Also ingest any non-binary tiny file <= --tiny-kb into Sugarcubes
    #[arg(long)]
    include_any_tiny: bool,

    /// Size threshold in KB for --include-any-tiny
    #[arg(long, default_value_t = 64)]
    tiny_kb: u64,

    /// Optional note attached to archive metadata
    #[arg(long, default_value = "")]
    note: String,

    /// Comma-separated tags attached to archive metadata
    #[arg(long, default_value = "")]
    tags: String,

    /// Output directory (defaults to source parent folder)
    #[arg(long)]
    out: Option<PathBuf>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    // 1. No args or --gui -> launch GUI
    if (cli.paths.is_empty() && !cli.cli && !cli.undo) || cli.gui {
        return launch_gui(cli.paths);
    }

    // 2. Dropping a single archive/index onto haycube.exe without --undo/--cli -> open Inspector GUI
    if !cli.cli && !cli.undo && cli.paths.len() == 1 && is_inspectable_file(&cli.paths[0]) {
        return launch_gui(cli.paths);
    }

    // 3. Undo / Unpack mode
    if cli.undo {
        return run_undo_cli(&cli);
    }

    // 4. Headless CLI / Explorer drop pack mode
    let mut opts = PackOptions::default();
    opts.mode = match cli.mode {
        CliMode::Auto => ProcessMode::Auto,
        CliMode::Haybale => ProcessMode::Haybale,
        CliMode::Sugarcube => ProcessMode::Sugarcube,
    };
    opts.grid = match cli.grid {
        CliGrid::Grid5x5 => GridSize::Grid5x5,
        CliGrid::Grid10x10 => GridSize::Grid10x10,
    };
    opts.tile_size = cli.size;
    opts.crop_fill = cli.crop;
    opts.avif_quality = cli.quality;
    opts.avif_speed = cli.speed;
    opts.send_to_trash = cli.send2trash;
    opts.sugarcube_max_files = cli.max_files;
    opts.sugarcube_max_raw_bytes = cli.max_mib.max(1) * 1024 * 1024;
    opts.sugarcube_include_any_tiny = cli.include_any_tiny;
    opts.sugarcube_tiny_threshold_bytes = cli.tiny_kb.max(1) * 1024;
    opts.batch_note = cli.note;
    opts.batch_tags = cli
        .tags
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    opts.output_dir = cli.out;

    let report = execute_batch(&cli.paths, &opts, None);

    if report.images_packed > 0 {
        println!(
            "Haybale: {} image(s) | {} KB -> {} KB",
            report.images_packed,
            report.images_orig_bytes / 1024,
            report.images_avif_bytes / 1024
        );
    }
    if report.text_files_packed > 0 {
        println!(
            "Sugarcube: {} file(s) | {} KB -> {} KB",
            report.text_files_packed,
            report.text_orig_bytes / 1024,
            report.text_cube_bytes / 1024
        );
    }
    for p in &report.haybale_outputs {
        println!("  Created: {}", p.display());
    }
    for p in &report.sugarcube_outputs {
        println!("  Created: {}", p.display());
    }
    if report.trashed_count > 0 {
        println!("Sent {} original file(s) to Recycle Bin.", report.trashed_count);
    }
    if !report.skipped.is_empty() {
        println!("Skipped {} item(s).", report.skipped.len());
    }
    if !report.errors.is_empty() {
        eprintln!("Errors ({}):", report.errors.len());
        for (p, err) in &report.errors {
            eprintln!("  {}: {}", p.display(), err);
        }
        std::process::exit(1);
    }

    Ok(())
}

fn run_undo_cli(cli: &Cli) -> Result<()> {
    let mut had_err = false;
    for p in &cli.paths {
        let name = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let dest = cli
            .out
            .clone()
            .unwrap_or_else(|| p.with_extension("unpacked"));

        if name.ends_with(".haybale.json") {
            match unpack_haybale(p, &dest) {
                Ok(n) => println!("Unpacked {n} Haybale tile(s) to {}", dest.display()),
                Err(e) => {
                    eprintln!("Failed unpacking {}: {e}", p.display());
                    had_err = true;
                }
            }
        } else if name.ends_with(".scube") || name.ends_with(".sugarcube.json") {
            let scube_path = if name.ends_with(".sugarcube.json") {
                p.with_extension("").with_extension("scube")
            } else {
                p.clone()
            };
            match extract_sugarcube(&scube_path, &dest, None) {
                Ok(n) => println!("Unpacked {n} Sugarcube file(s) to {}", dest.display()),
                Err(e) => {
                    eprintln!("Failed unpacking {}: {e}", scube_path.display(),);
                    had_err = true;
                }
            }
        } else {
            eprintln!("Not a .scube, .sugarcube.json, or .haybale.json: {}", p.display());
            had_err = true;
        }
    }
    if had_err {
        std::process::exit(1);
    }
    Ok(())
}

fn launch_gui(initial_paths: Vec<PathBuf>) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1020.0, 720.0])
            .with_min_inner_size([760.0, 540.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        "HayCube - Haybale & Sugarcube Archiver",
        options,
        Box::new(move |_cc| Ok(Box::new(HayCubeApp::new(initial_paths)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI error: {e}"))?;

    Ok(())
}
