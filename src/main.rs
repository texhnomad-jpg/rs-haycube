#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![allow(dead_code)]

mod avif_decode;
mod fs_util;
mod gui;
mod haybale;
mod models;
mod pipeline;
mod sugarcube;

use clap::{Parser, Subcommand, ValueEnum};
use models::{GridSize, PackOptions, ProcessMode, ProgressUpdate};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;

#[derive(Copy, Clone, ValueEnum)]
enum ModeArg {
    Auto,
    Haybale,
    Sugarcube,
}

#[derive(Copy, Clone, ValueEnum)]
enum GridArg {
    #[value(name = "5")]
    G5,
    #[value(name = "10")]
    G10,
}

#[derive(Parser)]
#[command(
    name = "haycube",
    version,
    about = "Drag-and-drop file cruncher: Haybale (AVIF image grids) and Sugarcube (compressed text bundles)",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,

    /// Files or folders to pack (drag them onto the exe to preload the window)
    paths: Vec<PathBuf>,

    /// Run headless in the terminal instead of opening the window
    #[arg(long)]
    cli: bool,

    #[arg(long, value_enum, default_value = "auto")]
    mode: ModeArg,

    /// Haybale grid size
    #[arg(long, value_enum, default_value = "5")]
    grid: GridArg,

    /// Send successfully packed originals to the Recycle Bin
    #[arg(long)]
    trash: bool,

    /// Note stored in every index/manifest produced
    #[arg(long, default_value = "")]
    note: String,

    /// Tag stored in every index/manifest (repeatable)
    #[arg(long = "tag")]
    tags: Vec<String>,

    /// Output folder (default: next to the input)
    #[arg(long)]
    out: Option<PathBuf>,

    #[arg(long, default_value_t = 50)]
    quality: u8,

    #[arg(long, default_value_t = 5)]
    speed: u8,

    /// Crop images to fill the whole tile
    #[arg(long)]
    crop_fill: bool,

    /// Also pack any other tiny non-binary file (<= 64 KiB) into Sugarcubes
    #[arg(long)]
    tiny: bool,

    /// Max files per Sugarcube
    #[arg(long, default_value_t = 300)]
    max_files: usize,

    /// Max raw MiB per Sugarcube
    #[arg(long, default_value_t = 8)]
    max_mib: u64,
}

#[derive(Subcommand)]
enum Cmd {
    /// List the contents of a .scube
    List { cube: PathBuf },
    /// Extract a .scube into a folder (SHA-256 verified)
    Extract {
        cube: PathBuf,
        /// Destination folder (default: a folder named after the cube)
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Export a .scube to a standard .zip
    ExportZip {
        cube: PathBuf,
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Edit the cube note, tags, or one entry's note without recompressing
    Note {
        cube: PathBuf,
        #[arg(long)]
        cube_note: Option<String>,
        /// Replace the cube's tags (repeatable)
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Entry id to annotate (see `list`)
        #[arg(long, requires = "text")]
        entry: Option<usize>,
        /// Note text for --entry
        #[arg(long)]
        text: Option<String>,
    },
}

#[cfg(windows)]
fn attach_console() {
    // Lets --help and CLI output show up when launched from a terminal,
    // even though the release build uses the GUI subsystem.
    extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    unsafe {
        AttachConsole(0xFFFF_FFFF);
    }
}

#[cfg(not(windows))]
fn attach_console() {}

#[cfg(windows)]
pub fn is_elevated() -> bool {
    use std::ffi::c_void;
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn GetTokenInformation(
            token: *mut c_void,
            class: u32,
            info: *mut c_void,
            len: u32,
            ret_len: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    unsafe {
        let mut token: *mut c_void = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), 0x0008, &mut token) == 0 {
            return false;
        }
        let mut elevation: u32 = 0;
        let mut ret: u32 = 0;
        let ok = GetTokenInformation(token, 20, &mut elevation as *mut u32 as *mut c_void, 4, &mut ret);
        CloseHandle(token);
        ok != 0 && elevation != 0
    }
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

fn build_options(cli: &Cli) -> PackOptions {
    PackOptions {
        mode: match cli.mode {
            ModeArg::Auto => ProcessMode::Auto,
            ModeArg::Haybale => ProcessMode::Haybale,
            ModeArg::Sugarcube => ProcessMode::Sugarcube,
        },
        grid: match cli.grid {
            GridArg::G5 => GridSize::Grid5x5,
            GridArg::G10 => GridSize::Grid10x10,
        },
        avif_quality: cli.quality,
        avif_speed: cli.speed,
        crop_fill: cli.crop_fill,
        sugarcube_include_any_tiny: cli.tiny,
        sugarcube_max_files: cli.max_files,
        sugarcube_max_raw_bytes: cli.max_mib.max(1) * 1024 * 1024,
        send_to_trash: cli.trash,
        batch_note: cli.note.clone(),
        batch_tags: cli.tags.clone(),
        output_dir: cli.out.clone(),
        ..PackOptions::default()
    }
}

fn run_headless(cli: &Cli) -> ExitCode {
    if cli.paths.is_empty() {
        eprintln!("No input paths given.");
        return ExitCode::from(2);
    }
    let opts = build_options(cli);
    let inputs = cli.paths.clone();
    let (tx, rx) = mpsc::channel();

    let worker = std::thread::spawn(move || {
        let report = pipeline::run_batch(&inputs, &opts, Some(&tx));
        let _ = tx.send(ProgressUpdate::Finished(report));
    });

    let mut final_report = None;
    while let Ok(msg) = rx.recv() {
        match msg {
            ProgressUpdate::Stage(s) | ProgressUpdate::Log(s) => println!("{s}"),
            ProgressUpdate::Progress { detail, .. } => println!("  {detail}"),
            ProgressUpdate::Finished(r) => {
                final_report = Some(r);
                break;
            }
        }
    }
    let _ = worker.join();

    match final_report {
        Some(r) => {
            println!("---- Done ----");
            for line in pipeline::summarize(&r) {
                println!("{line}");
            }
            if r.errors.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        None => ExitCode::from(1),
    }
}

fn run_command(cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::List { cube } => {
            let m = sugarcube::read_sugarcube_manifest(&cube)?;
            println!(
                "{} file(s), {} raw -> {} compressed ({} duplicate(s) stored once)",
                m.total_files,
                pipeline::human_bytes(m.total_raw_bytes),
                pipeline::human_bytes(m.compressed_payload_bytes),
                m.deduplicated_count
            );
            if !m.cube_note.is_empty() {
                println!("Note: {}", m.cube_note);
            }
            if !m.tags.is_empty() {
                println!("Tags: {}", m.tags.join(", "));
            }
            for e in &m.entries {
                let note = if e.note.is_empty() {
                    String::new()
                } else {
                    format!("  # {}", e.note)
                };
                println!(
                    "[{:>4}] {:>10}  {}{}",
                    e.id,
                    pipeline::human_bytes(e.raw_size),
                    e.rel_path,
                    note
                );
            }
        }
        Cmd::Extract { cube, out } => {
            let dest = out.unwrap_or_else(|| cube.with_extension(""));
            let n = sugarcube::extract_sugarcube(&cube, &dest, None)?;
            println!("Extracted {n} file(s) to {}", dest.display());
        }
        Cmd::ExportZip { cube, out } => {
            let zip = out.unwrap_or_else(|| cube.with_extension("zip"));
            sugarcube::export_sugarcube_to_zip(&cube, &zip)?;
            println!("Wrote {}", zip.display());
        }
        Cmd::Note {
            cube,
            cube_note,
            tags,
            entry,
            text,
        } => {
            let mut m = sugarcube::read_sugarcube_manifest(&cube)?;
            if let Some(n) = cube_note {
                m.cube_note = n;
            }
            if !tags.is_empty() {
                m.tags = tags;
            }
            if let (Some(id), Some(t)) = (entry, text) {
                let e = m
                    .entries
                    .iter_mut()
                    .find(|e| e.id == id)
                    .ok_or_else(|| anyhow::anyhow!("No entry with id {id}"))?;
                e.note = t;
            }
            sugarcube::update_sugarcube_metadata(&cube, &m)?;
            println!("Updated {}", cube.display());
        }
    }
    Ok(())
}

fn main() -> eframe::Result<ExitCode> {
    attach_console();
    // The release build has no console, so record crashes in a file instead of failing silently.
    std::panic::set_hook(Box::new(|info| {
        let path = std::env::temp_dir().join("haycube-crash.log");
        let _ = std::fs::write(&path, format!("{info}\n"));
        eprintln!("{info}");
    }));
    let cli = Cli::parse();

    if let Some(cmd) = cli.command {
        return Ok(match run_command(cmd) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("Error: {e:#}");
                ExitCode::from(1)
            }
        });
    }

    if cli.cli {
        return Ok(run_headless(&cli));
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([720.0, 640.0])
            .with_min_inner_size([480.0, 420.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    let initial = cli.paths.clone();
    eframe::run_native(
        "HayCube",
        options,
        Box::new(move |_cc| Ok(Box::new(gui::HayCubeApp::new(initial)))),
    )?;
    Ok(ExitCode::SUCCESS)
}
