use crate::fs_util::{classify_inputs, move_to_trash, resolve_output_dir, DiscoveredFile, FileKind};
use crate::haybale::{load_haybale_index, run_haybale_batch, save_haybale_index, unpack_haybale};
use crate::models::{
    BatchReport, GridSize, HaybaleIndex, PackOptions, ProcessMode, ProgressUpdate, SugarcubeManifest,
};
use crate::sugarcube::{
    export_sugarcube_to_zip, extract_sugarcube, read_sugarcube_entry_bytes, read_sugarcube_manifest,
    run_sugarcube_batch, update_sugarcube_metadata,
};
use eframe::egui;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Pack,
    Inspect,
}

enum LoadedArchive {
    None,
    Sugarcube {
        scube_path: PathBuf,
        manifest: SugarcubeManifest,
        tags_text: String,
        selected_entry: Option<usize>,
        preview_text: String,
    },
    Haybale {
        index_path: PathBuf,
        index: HaybaleIndex,
        tags_text: String,
    },
}

pub struct HayCubeApp {
    tab: ActiveTab,
    opts: PackOptions,
    tags_input: String,
    max_raw_mib: u32,
    tiny_kb: u32,

    // Staging queue
    queued_paths: Vec<PathBuf>,
    queued_images: usize,
    queued_text: usize,
    queued_skipped: usize,

    // Worker state
    is_running: bool,
    rx: Option<Receiver<ProgressUpdate>>,
    stage_text: String,
    progress_frac: f32,
    logs: Vec<String>,
    last_report: Option<BatchReport>,

    // Inspector / Undo state
    archive: LoadedArchive,
    search_query: String,
    inspect_status: String,
}

impl HayCubeApp {
    pub fn new(initial_paths: Vec<PathBuf>) -> Self {
        let mut app = Self {
            tab: ActiveTab::Pack,
            opts: PackOptions::default(),
            tags_input: String::new(),
            max_raw_mib: 8,
            tiny_kb: 64,
            queued_paths: Vec::new(),
            queued_images: 0,
            queued_text: 0,
            queued_skipped: 0,
            is_running: false,
            rx: None,
            stage_text: "Drop files or folders anywhere to queue them.".to_string(),
            progress_frac: 0.0,
            logs: Vec::new(),
            last_report: None,
            archive: LoadedArchive::None,
            search_query: String::new(),
            inspect_status: String::new(),
        };

        if initial_paths.len() == 1 && is_inspectable_file(&initial_paths[0]) {
            app.tab = ActiveTab::Inspect;
            app.open_archive(initial_paths[0].clone());
        } else if !initial_paths.is_empty() {
            app.enqueue_paths(initial_paths);
        }
        app
    }

    fn enqueue_paths(&mut self, paths: Vec<PathBuf>) {
        // If user drops a single .scube / .haybale.json / .sugarcube.json on the Inspect tab, open it directly
        if self.tab == ActiveTab::Inspect && paths.len() == 1 && is_inspectable_file(&paths[0]) {
            self.open_archive(paths[0].clone());
            return;
        }
        let mut existing: HashSet<PathBuf> = self.queued_paths.iter().cloned().collect();
        for p in paths {
            if is_inspectable_file(&p) && self.queued_paths.is_empty() {
                self.tab = ActiveTab::Inspect;
                self.open_archive(p);
                return;
            }
            if existing.insert(p.clone()) {
                self.queued_paths.push(p);
            }
        }
        self.recount_queue();
    }

    fn recount_queue(&mut self) {
        if self.queued_paths.is_empty() {
            self.queued_images = 0;
            self.queued_text = 0;
            self.queued_skipped = 0;
            return;
        }
        let mut preview_opts = self.opts.clone();
        preview_opts.mode = ProcessMode::Auto;
        preview_opts.sugarcube_tiny_threshold_bytes = (self.tiny_kb as u64) * 1024;
        let (accepted, skipped) = classify_inputs(&self.queued_paths, &preview_opts);
        self.queued_images = accepted.iter().filter(|f| f.kind == FileKind::Image).count();
        self.queued_text = accepted.len() - self.queued_images;
        self.queued_skipped = skipped.len();
    }

    fn start_pack(&mut self, mode: ProcessMode, ctx: &egui::Context) {
        if self.is_running || self.queued_paths.is_empty() {
            return;
        }

        let mut opts = self.opts.clone();
        opts.mode = mode;
        opts.sugarcube_max_raw_bytes = (self.max_raw_mib.max(1) as u64) * 1024 * 1024;
        opts.sugarcube_tiny_threshold_bytes = (self.tiny_kb.max(1) as u64) * 1024;
        opts.batch_tags = self
            .tags_input
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let inputs = self.queued_paths.clone();
        let (tx, rx) = mpsc::channel();
        let ctx2 = ctx.clone();
        self.rx = Some(rx);
        self.is_running = true;
        self.progress_frac = 0.0;
        self.stage_text = "Starting...".to_string();
        self.logs.clear();
        self.last_report = None;

        thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                execute_batch(&inputs, &opts, Some(&tx))
            }));
            let report = result.unwrap_or_else(|_| {
                let mut r = BatchReport::default();
                r.errors
                    .push((PathBuf::new(), "Internal panic while processing".to_string()));
                r
            });
            let _ = tx.send(ProgressUpdate::Finished(report));
            ctx2.request_repaint();
        });
    }

    fn open_archive(&mut self, path: PathBuf) {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if name.ends_with(".haybale.json") {
            match load_haybale_index(&path) {
                Ok(idx) => {
                    let tags_text = idx.tags.join(", ");
                    self.archive = LoadedArchive::Haybale {
                        index_path: path,
                        index: idx,
                        tags_text,
                    };
                    self.inspect_status = "Loaded Haybale index.".to_string();
                }
                Err(e) => {
                    self.inspect_status = format!("Error loading Haybale index: {e}");
                }
            }
            return;
        }

        let scube_path = if name.ends_with(".sugarcube.json") {
            path.with_extension("").with_extension("scube")
        } else {
            path.clone()
        };

        if !scube_path.exists() {
            self.inspect_status = format!("Matching .scube not found: {}", scube_path.display());
            return;
        }

        match read_sugarcube_manifest(&scube_path) {
            Ok(manifest) => {
                let tags_text = manifest.tags.join(", ");
                self.archive = LoadedArchive::Sugarcube {
                    scube_path,
                    manifest,
                    tags_text,
                    selected_entry: None,
                    preview_text: String::new(),
                };
                self.inspect_status = "Loaded Sugarcube archive.".to_string();
            }
            Err(e) => {
                self.inspect_status = format!("Error loading Sugarcube: {e}");
            }
        }
    }

    fn poll_worker(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.rx else {
            return;
        };
        let mut finished = None;
        while let Ok(msg) = rx.try_recv() {
            match msg {
                ProgressUpdate::Stage(s) => {
                    self.stage_text = s.clone();
                    self.logs.push(s);
                }
                ProgressUpdate::Progress { done, total, detail } => {
                    self.progress_frac = if total > 0 {
                        (done as f32 / total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    self.stage_text = detail.clone();
                    self.logs.push(detail);
                }
                ProgressUpdate::Log(s) => self.logs.push(s),
                ProgressUpdate::Finished(rep) => {
                    finished = Some(rep);
                }
            }
        }

        if let Some(rep) = finished {
            self.is_running = false;
            self.rx = None;
            self.progress_frac = 1.0;
            self.stage_text = format!(
                "Done! {} image(s), {} text/tiny file(s), {} trashed.",
                rep.images_packed, rep.text_files_packed, rep.trashed_count
            );
            self.last_report = Some(rep);
            // Clear queue after successful run so user can drop next batch cleanly
            self.queued_paths.clear();
            self.recount_queue();
        } else {
            ctx.request_repaint();
        }
    }
}

impl eframe::App for HayCubeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker(ctx);

        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|df| df.path.clone())
                .collect()
        });
        if !dropped.is_empty() && !self.is_running {
            self.enqueue_paths(dropped);
        }

        let is_hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());

        egui::TopBottomPanel::top("top_nav").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("HayCube");
                ui.separator();
                ui.selectable_value(&mut self.tab, ActiveTab::Pack, "Pack (Queue & Drop)");
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::Inspect,
                    "Undo / Inspect (.scube & .haybale.json)",
                );
                if is_hovering {
                    ui.separator();
                    ui.colored_label(egui::Color32::LIGHT_GREEN, "Drop to add!");
                }
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            ActiveTab::Pack => self.ui_pack_tab(ui, ctx),
            ActiveTab::Inspect => self.ui_inspect_tab(ui),
        });
    }
}

impl HayCubeApp {
    fn ui_pack_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.columns(2, |cols| {
            // Left column: Staging Queue & Dropzone
            cols[0].group(|ui| {
                ui.heading("1. Staging Queue");
                ui.label("Drag & drop files or folders anywhere onto this window to queue them.");
                ui.horizontal(|ui| {
                    if ui.button("+ Add Files").clicked() && !self.is_running {
                        if let Some(files) = rfd::FileDialog::new().pick_files() {
                            self.enqueue_paths(files);
                        }
                    }
                    if ui.button("+ Add Folder").clicked() && !self.is_running {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            self.enqueue_paths(vec![folder]);
                        }
                    }
                    if ui
                        .add_enabled(!self.queued_paths.is_empty() && !self.is_running, egui::Button::new("Clear Queue"))
                        .clicked()
                    {
                        self.queued_paths.clear();
                        self.recount_queue();
                    }
                });

                ui.add_space(4.0);
                ui.label(format!(
                    "Queued items: {}  |  Images: {}  |  Text/Tiny: {}  |  Skipped: {}",
                    self.queued_paths.len(),
                    self.queued_images,
                    self.queued_text,
                    self.queued_skipped
                ));
                ui.separator();

                let mut remove_idx: Option<usize> = None;
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .show(ui, |ui| {
                        if self.queued_paths.is_empty() {
                            ui.weak("Queue is empty. Drop files or folders here...");
                        } else {
                            for (i, p) in self.queued_paths.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    if ui.small_button("x").clicked() && !self.is_running {
                                        remove_idx = Some(i);
                                    }
                                    ui.label(p.display().to_string());
                                });
                            }
                        }
                    });
                if let Some(idx) = remove_idx {
                    self.queued_paths.remove(idx);
                    self.recount_queue();
                }
            });

            // Right column: Options & Metadata
            cols[1].group(|ui| {
                ui.heading("2. Options & Notes");

                ui.horizontal(|ui| {
                    ui.label("Haybale Grid:");
                    ui.selectable_value(&mut self.opts.grid, GridSize::Grid5x5, "5x5 (25)");
                    ui.selectable_value(&mut self.opts.grid, GridSize::Grid10x10, "10x10 (100)");
                });

                ui.horizontal(|ui| {
                    ui.label("Tile px:");
                    ui.selectable_value(&mut self.opts.tile_size, 128, "128");
                    ui.selectable_value(&mut self.opts.tile_size, 256, "256");
                    ui.selectable_value(&mut self.opts.tile_size, 512, "512");
                    ui.checkbox(&mut self.opts.crop_fill, "Crop to fill (top-anchored)");
                });

                ui.add(egui::Slider::new(&mut self.opts.avif_quality, 20..=90).text("AVIF Quality"));
                ui.add(egui::Slider::new(&mut self.opts.avif_speed, 1..=10).text("AVIF Speed (higher=faster)"));

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Sugarcube caps:");
                    ui.add(egui::DragValue::new(&mut self.opts.sugarcube_max_files).range(10..=5000).suffix(" files"));
                    ui.add(egui::DragValue::new(&mut self.max_raw_mib).range(1..=64).suffix(" MiB"));
                });
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut self.opts.sugarcube_include_any_tiny, "Also ingest any tiny file <=").changed() {
                        self.recount_queue();
                    }
                    if ui.add(egui::DragValue::new(&mut self.tiny_kb).range(1..=1024).suffix(" KB")).changed() {
                        self.recount_queue();
                    }
                });

                ui.separator();
                ui.label("Batch Note (saved in .haybale.json & .scube/.sugarcube.json):");
                ui.text_edit_singleline(&mut self.opts.batch_note);
                ui.horizontal(|ui| {
                    ui.label("Tags (comma-sep):");
                    ui.text_edit_singleline(&mut self.tags_input);
                });

                ui.horizontal(|ui| {
                    ui.label("Output dir:");
                    let out_label = self
                        .opts
                        .output_dir
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "(same as source)".to_string());
                    ui.label(out_label);
                    if ui.button("Choose...").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            self.opts.output_dir = Some(d);
                        }
                    }
                    if self.opts.output_dir.is_some() && ui.button("Reset").clicked() {
                        self.opts.output_dir = None;
                    }
                });

                ui.separator();
                ui.checkbox(
                    &mut self.opts.send_to_trash,
                    "Send processed originals to Recycle Bin (send2trash)",
                );
            });
        });

        ui.add_space(8.0);

        // Action bar
        ui.group(|ui| {
            ui.horizontal(|ui| {
                let can_haybale = !self.is_running && self.queued_images > 0;
                let can_sugarcube = !self.is_running && self.queued_text > 0;
                let can_both = !self.is_running && (self.queued_images > 0 || self.queued_text > 0);

                if ui
                    .add_enabled(can_haybale, egui::Button::new(format!("Make Haybale ({} img)", self.queued_images)))
                    .clicked()
                {
                    self.start_pack(ProcessMode::Haybale, ctx);
                }

                if ui
                    .add_enabled(can_sugarcube, egui::Button::new(format!("Make Sugarcube ({} files)", self.queued_text)))
                    .clicked()
                {
                    self.start_pack(ProcessMode::Sugarcube, ctx);
                }

                if ui
                    .add_enabled(can_both, egui::Button::new("Make Both (Auto)"))
                    .clicked()
                {
                    self.start_pack(ProcessMode::Auto, ctx);
                }

                ui.separator();
                ui.add(egui::ProgressBar::new(self.progress_frac).text(&self.stage_text));
            });
        });

        ui.add_space(6.0);

        // Log / Results
        ui.group(|ui| {
            ui.heading("Output & Log");
            if let Some(rep) = &self.last_report {
                if rep.images_packed > 0 {
                    ui.label(format!(
                        "Haybale: {} images | {} KB -> {} KB",
                        rep.images_packed,
                        rep.images_orig_bytes / 1024,
                        rep.images_avif_bytes / 1024
                    ));
                }
                if rep.text_files_packed > 0 {
                    ui.label(format!(
                        "Sugarcube: {} files | {} KB -> {} KB",
                        rep.text_files_packed,
                        rep.text_orig_bytes / 1024,
                        rep.text_cube_bytes / 1024
                    ));
                }
                if rep.trashed_count > 0 {
                    ui.colored_label(
                        egui::Color32::LIGHT_GREEN,
                        format!("Sent {} original file(s) to Recycle Bin.", rep.trashed_count),
                    );
                }
                if !rep.errors.is_empty() {
                    ui.colored_label(
                        egui::Color32::LIGHT_RED,
                        format!("{} error(s) occurred.", rep.errors.len()),
                    );
                }
                for out in &rep.haybale_outputs {
                    ui.label(format!("  Created: {}", out.display()));
                }
                for out in &rep.sugarcube_outputs {
                    ui.label(format!("  Created: {}", out.display()));
                }
            }

            egui::ScrollArea::vertical()
                .max_height(150.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in &self.logs {
                        ui.label(line);
                    }
                });
        });
    }

    fn ui_inspect_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Open .scube / .sugarcube.json / .haybale.json...").clicked() {
                if let Some(p) = rfd::FileDialog::new()
                    .add_filter("HayCube Archives", &["scube", "json"])
                    .pick_file()
                {
                    self.open_archive(p);
                }
            }
            ui.label("Or drag & drop an archive/index onto this window.");
            if !self.inspect_status.is_empty() {
                ui.separator();
                ui.label(&self.inspect_status);
            }
        });

        ui.separator();

        match &mut self.archive {
            LoadedArchive::None => {
                ui.centered_and_justified(|ui| {
                    ui.label("Drop a .scube, .sugarcube.json, or .haybale.json file here to inspect, edit notes, or undo/unpack.");
                });
            }
            LoadedArchive::Sugarcube {
                scube_path,
                manifest,
                tags_text,
                selected_entry,
                preview_text,
            } => {
                let scube_path_clone = scube_path.clone();
                ui.horizontal(|ui| {
                    ui.heading(format!(
                        "Sugarcube: {} ({} files, {} KB -> {} KB)",
                        scube_path_clone.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                        manifest.total_files,
                        manifest.total_raw_bytes / 1024,
                        manifest.compressed_payload_bytes / 1024
                    ));
                });

                ui.horizontal(|ui| {
                    if ui.button("Undo / Unpack All").clicked() {
                        let default_dest = scube_path_clone.with_extension("unpacked");
                        let dest = rfd::FileDialog::new()
                            .set_directory(scube_path_clone.parent().unwrap_or_else(|| Path::new(".")))
                            .pick_folder()
                            .unwrap_or(default_dest);
                        match extract_sugarcube(&scube_path_clone, &dest, None) {
                            Ok(n) => self.inspect_status = format!("Unpacked {n} file(s) to {}", dest.display()),
                            Err(e) => self.inspect_status = format!("Unpack failed: {e}"),
                        }
                    }

                    if let Some(eid) = *selected_entry {
                        if ui.button("Unpack Selected").clicked() {
                            if let Some(dest) = rfd::FileDialog::new().pick_folder() {
                                match extract_sugarcube(&scube_path_clone, &dest, Some(&[eid])) {
                                    Ok(n) => self.inspect_status = format!("Unpacked {n} file to {}", dest.display()),
                                    Err(e) => self.inspect_status = format!("Unpack failed: {e}"),
                                }
                            }
                        }
                    }

                    if ui.button("Export .zip").clicked() {
                        let default_zip = scube_path_clone.with_extension("zip");
                        if let Some(zip_dest) = rfd::FileDialog::new()
                            .set_file_name(
                                default_zip
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("export.zip"),
                            )
                            .save_file()
                        {
                            match export_sugarcube_to_zip(&scube_path_clone, &zip_dest) {
                                Ok(()) => self.inspect_status = format!("Exported zip to {}", zip_dest.display()),
                                Err(e) => self.inspect_status = format!("Export failed: {e}"),
                            }
                        }
                    }

                    if ui.button("Save Notes").clicked() {
                        manifest.tags = tags_text
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        match update_sugarcube_metadata(&scube_path_clone, manifest) {
                            Ok(()) => self.inspect_status = "Saved notes to .scube and .sugarcube.json.".to_string(),
                            Err(e) => self.inspect_status = format!("Save failed: {e}"),
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.label("Cube Note:");
                    ui.text_edit_singleline(&mut manifest.cube_note);
                    ui.label("Tags:");
                    ui.text_edit_singleline(tags_text);
                });

                ui.horizontal(|ui| {
                    ui.label("Filter:");
                    ui.text_edit_singleline(&mut self.search_query);
                });

                let q = self.search_query.to_ascii_lowercase();
                ui.columns(2, |cols| {
                    cols[0].group(|ui| {
                        ui.heading("Entries");
                        egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                            for entry in &mut manifest.entries {
                                if !q.is_empty()
                                    && !entry.rel_path.to_ascii_lowercase().contains(&q)
                                    && !entry.note.to_ascii_lowercase().contains(&q)
                                {
                                    continue;
                                }
                                let is_sel = *selected_entry == Some(entry.id);
                                ui.horizontal(|ui| {
                                    if ui
                                        .selectable_label(
                                            is_sel,
                                            format!("{} ({} B)", entry.rel_path, entry.raw_size),
                                        )
                                        .clicked()
                                    {
                                        *selected_entry = Some(entry.id);
                                        match read_sugarcube_entry_bytes(&scube_path_clone, entry.id) {
                                            Ok((_e, bytes)) => {
                                                let slice = &bytes[..bytes.len().min(32 * 1024)];
                                                *preview_text = String::from_utf8_lossy(slice).to_string();
                                            }
                                            Err(e) => {
                                                *preview_text = format!("Preview error: {e}");
                                            }
                                        }
                                    }
                                    ui.add(
                                        egui::TextEdit::singleline(&mut entry.note)
                                            .hint_text("note...")
                                            .desired_width(130.0),
                                    );
                                });
                            }
                        });
                    });

                    cols[1].group(|ui| {
                        ui.heading("Preview");
                        egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(preview_text)
                                    .code_editor()
                                    .desired_width(f32::INFINITY),
                            );
                        });
                    });
                });
            }
            LoadedArchive::Haybale {
                index_path,
                index,
                tags_text,
            } => {
                let index_path_clone = index_path.clone();
                ui.heading(format!(
                    "Haybale: {} ({}x{} @ {}px, {} tiles)",
                    index.atlas_file, index.grid_cols, index.grid_rows, index.tile_size, index.total_tiles
                ));

                ui.horizontal(|ui| {
                    if ui.button("Undo / Unpack Tiles to PNG").clicked() {
                        let default_dest = index_path_clone.with_extension("unpacked");
                        let dest = rfd::FileDialog::new()
                            .set_directory(index_path_clone.parent().unwrap_or_else(|| Path::new(".")))
                            .pick_folder()
                            .unwrap_or(default_dest);
                        match unpack_haybale(&index_path_clone, &dest) {
                            Ok(n) => self.inspect_status = format!("Unpacked {n} tile(s) to {}", dest.display()),
                            Err(e) => self.inspect_status = format!("Unpack failed: {e}"),
                        }
                    }

                    if ui.button("Save Notes").clicked() {
                        index.tags = tags_text
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        match save_haybale_index(&index_path_clone, index) {
                            Ok(()) => self.inspect_status = "Saved Haybale notes.".to_string(),
                            Err(e) => self.inspect_status = format!("Save failed: {e}"),
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.label("Batch Note:");
                    ui.text_edit_singleline(&mut index.note);
                    ui.label("Tags:");
                    ui.text_edit_singleline(tags_text);
                });

                ui.horizontal(|ui| {
                    ui.label("Filter tiles:");
                    ui.text_edit_singleline(&mut self.search_query);
                });

                let q = self.search_query.to_ascii_lowercase();
                egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                    for tile in &mut index.tiles {
                        if !q.is_empty()
                            && !tile.original_rel_path.to_ascii_lowercase().contains(&q)
                            && !tile.note.to_ascii_lowercase().contains(&q)
                        {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            ui.label(format!(
                                "[r{},c{}] {} ({}x{}, {} KB)",
                                tile.row,
                                tile.col,
                                tile.original_rel_path,
                                tile.orig_width,
                                tile.orig_height,
                                tile.orig_bytes / 1024
                            ));
                            ui.add(
                                egui::TextEdit::singleline(&mut tile.note)
                                    .hint_text("tile note...")
                                    .desired_width(180.0),
                            );
                        });
                    }
                });
            }
        }
    }
}

pub fn is_inspectable_file(p: &Path) -> bool {
    let name = p
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    name.ends_with(".scube") || name.ends_with(".sugarcube.json") || name.ends_with(".haybale.json")
}

pub fn execute_batch(
    inputs: &[PathBuf],
    opts: &PackOptions,
    progress_tx: Option<&mpsc::Sender<ProgressUpdate>>,
) -> BatchReport {
    let mut report = BatchReport::default();
    let (accepted, skipped) = classify_inputs(inputs, opts);
    report.skipped = skipped;

    let images: Vec<DiscoveredFile> = accepted
        .iter()
        .filter(|f| f.kind == FileKind::Image)
        .cloned()
        .collect();
    let texts: Vec<DiscoveredFile> = accepted
        .iter()
        .filter(|f| f.kind != FileKind::Image)
        .cloned()
        .collect();

    let out_dir = resolve_output_dir(inputs, opts.output_dir.as_ref());
    let mut all_processed = Vec::new();

    if !images.is_empty() && opts.mode != ProcessMode::Sugarcube {
        match run_haybale_batch(&images, &out_dir, opts, progress_tx) {
            Ok(hb) => {
                report.images_packed = hb.processed_originals.len();
                report.images_orig_bytes = hb.orig_bytes;
                report.images_avif_bytes = hb.avif_bytes;
                report.haybale_outputs = hb.created_files;
                report.skipped.extend(hb.skipped);
                report.errors.extend(hb.errors);
                all_processed.extend(hb.processed_originals);
            }
            Err(e) => {
                report.errors.push((out_dir.clone(), format!("Haybale failed: {e}")));
            }
        }
    }

    if !texts.is_empty() && opts.mode != ProcessMode::Haybale {
        match run_sugarcube_batch(&texts, &out_dir, opts, progress_tx) {
            Ok(sc) => {
                report.text_files_packed = sc.processed_originals.len();
                report.text_orig_bytes = sc.orig_bytes;
                report.text_cube_bytes = sc.cube_bytes;
                report.sugarcube_outputs = sc.created_files;
                report.errors.extend(sc.errors);
                all_processed.extend(sc.processed_originals);
            }
            Err(e) => {
                report.errors.push((out_dir.clone(), format!("Sugarcube failed: {e}")));
            }
        }
    }

    if opts.send_to_trash && !all_processed.is_empty() {
        if let Some(tx) = progress_tx {
            let _ = tx.send(ProgressUpdate::Stage(format!(
                "Sending {} original file(s) to Recycle Bin...",
                all_processed.len()
            )));
        }
        let (ok, trash_errs) = move_to_trash(&all_processed);
        report.trashed_count = ok;
        report.errors.extend(trash_errs);
    }

    report
}
