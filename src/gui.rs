use crate::models::{BatchReport, GridSize, PackOptions, ProcessMode, ProgressUpdate};
use crate::pipeline::{self, summarize};
use crate::sugarcube;
use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

pub struct HayCubeApp {
    inputs: Vec<PathBuf>,
    opts: PackOptions,
    tags_text: String,
    rx: Option<Receiver<ProgressUpdate>>,
    running: bool,
    stage: String,
    progress: Option<(usize, usize, String)>,
    log: Vec<String>,
    report: Option<BatchReport>,
    auto_process: bool,
    run_count: usize,
    rerun: bool,
    elevated: bool,
    hover_events: usize,
    drop_batches: usize,
    drop_items: usize,
    was_hovering: bool,
}

impl HayCubeApp {
    pub fn new(initial: Vec<PathBuf>) -> Self {
        Self {
            inputs: initial,
            opts: PackOptions::default(),
            tags_text: String::new(),
            rx: None,
            running: false,
            stage: String::new(),
            progress: None,
            log: Vec::new(),
            report: None,
            auto_process: true,
            run_count: 0,
            rerun: false,
            elevated: crate::is_elevated(),
            hover_events: 0,
            drop_batches: 0,
            drop_items: 0,
            was_hovering: false,
        }
    }

    fn add_inputs(&mut self, paths: Vec<PathBuf>) {
        for p in paths {
            if !self.inputs.contains(&p) {
                self.inputs.push(p);
            }
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.opts.batch_tags = self
            .tags_text
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let (tx, rx) = mpsc::channel();
        let inputs = self.inputs.clone();
        let opts = self.opts.clone();
        let ctx2 = ctx.clone();

        self.rx = Some(rx);
        self.running = true;
        self.report = None;
        self.progress = None;
        self.run_count = inputs.len();
        self.stage = "Starting...".into();

        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                pipeline::run_batch(&inputs, &opts, Some(&tx))
            }));
            let report = result.unwrap_or_else(|_| {
                let mut r = BatchReport::default();
                r.errors
                    .push((PathBuf::new(), "Internal error while processing".to_string()));
                r
            });
            let _ = tx.send(ProgressUpdate::Finished(report));
            ctx2.request_repaint();
        });
    }

    fn poll(&mut self) {
        let mut finished = None;
        if let Some(rx) = &self.rx {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    ProgressUpdate::Stage(s) => {
                        self.log.push(s.clone());
                        self.stage = s;
                    }
                    ProgressUpdate::Progress { done, total, detail } => {
                        self.progress = Some((done, total, detail));
                    }
                    ProgressUpdate::Log(s) => self.log.push(s),
                    ProgressUpdate::Finished(r) => finished = Some(r),
                }
            }
        }
        if let Some(r) = finished {
            self.running = false;
            self.rx = None;
            self.progress = None;
            self.log.push("---- Done ----".into());
            self.log.extend(summarize(&r));
            self.report = Some(r);
            let n = self.run_count.min(self.inputs.len());
            self.inputs.drain(..n);
            if self.auto_process && !self.inputs.is_empty() {
                self.rerun = true;
            }
        }
    }

    fn sugarcube_tools(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Extract .scube...").clicked() {
                if let Some(f) = rfd::FileDialog::new()
                    .add_filter("Sugarcube", &["scube"])
                    .pick_file()
                {
                    if let Some(dest) = rfd::FileDialog::new()
                        .set_title("Extract into folder")
                        .pick_folder()
                    {
                        match sugarcube::extract_sugarcube(&f, &dest, None) {
                            Ok(n) => self
                                .log
                                .push(format!("Extracted {n} file(s) to {}", dest.display())),
                            Err(e) => self.log.push(format!("Extract failed: {e:#}")),
                        }
                    }
                }
            }
            if ui.button("Export .scube to ZIP...").clicked() {
                if let Some(f) = rfd::FileDialog::new()
                    .add_filter("Sugarcube", &["scube"])
                    .pick_file()
                {
                    let default = f.with_extension("zip");
                    if let Some(z) = rfd::FileDialog::new()
                        .add_filter("ZIP", &["zip"])
                        .set_file_name(
                            default
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("export.zip"),
                        )
                        .save_file()
                    {
                        match sugarcube::export_sugarcube_to_zip(&f, &z) {
                            Ok(()) => self.log.push(format!("Exported {}", z.display())),
                            Err(e) => self.log.push(format!("Export failed: {e:#}")),
                        }
                    }
                }
            }
        });
    }
}

impl eframe::App for HayCubeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.ui_frame(ctx);
    }
}

impl HayCubeApp {
    pub fn ui_frame(&mut self, ctx: &egui::Context) {
        self.poll();
        if self.rerun && !self.running {
            self.rerun = false;
            self.log.push("---- Next batch ----".into());
            self.start(ctx);
        }
        if self.running {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            let n = dropped.len();
            self.drop_batches += 1;
            self.drop_items += n;
            self.add_inputs(dropped);
            if self.auto_process && !self.running {
                if !self.log.is_empty() {
                    self.log.push("---- New batch ----".into());
                }
                self.start(ctx);
            }
            self.log.push(format!("Added {n} dropped item(s)."));
        }
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering && !self.was_hovering {
            self.hover_events += 1;
        }
        self.was_hovering = hovering;

        egui::TopBottomPanel::bottom("log_panel")
            .resizable(true)
            .min_height(90.0)
            .default_height(200.0)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.weak(format!(
                    "Drag events seen: hovered {}x, dropped {} batch(es) / {} item(s)",
                    self.hover_events, self.drop_batches, self.drop_items
                ));
                if self.log.is_empty() {
                    ui.weak("Log: nothing yet. Drop files above, or use Add files.../Add folder...");
                }
                egui::ScrollArea::vertical()
                    .id_salt("log")
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for line in &self.log {
                            ui.monospace(line);
                        }
                    });
            });

        egui::CentralPanel::default().show(ctx, |ui| {
          egui::ScrollArea::vertical().id_salt("main").auto_shrink([false, false]).show(ui, |ui| {
            ui.heading("HayCube");
            ui.label("Haybale packs images into AVIF grids. Sugarcube packs text and tiny files.");
            if self.elevated {
                ui.colored_label(
                    egui::Color32::from_rgb(230, 120, 40),
                    "Running as administrator: Windows blocks drag and drop from normal windows \
                     (you'll see a \"no\" cursor). Restart HayCube without admin rights, or use \
                     the Add buttons.",
                );
            }
            ui.add_space(6.0);

            // Drop zone
            let zone = egui::Frame::group(ui.style())
                .fill(if hovering {
                    ui.visuals().selection.bg_fill.gamma_multiply(0.4)
                } else {
                    ui.visuals().extreme_bg_color
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(70.0);
                    ui.centered_and_justified(|ui| {
                        ui.label(if hovering {
                            "Release to add"
                        } else {
                            if self.auto_process {
                                "Drop files or folders here (packed automatically)"
                            } else {
                                "Drop files or folders here (then press Process)"
                            }
                        });
                    });
                });
            let _ = zone;

            ui.add_enabled_ui(!self.running, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Add files...").clicked() {
                        if let Some(f) = rfd::FileDialog::new().pick_files() {
                            self.add_inputs(f);
                        }
                    }
                    if ui.button("Add folder...").clicked() {
                        if let Some(f) = rfd::FileDialog::new().pick_folder() {
                            self.add_inputs(vec![f]);
                        }
                    }
                    if ui.button("Clear").clicked() {
                        self.inputs.clear();
                    }
                });
            });

            ui.label(format!("{} item(s) queued", self.inputs.len()));
            egui::ScrollArea::vertical()
                .id_salt("inputs")
                .max_height(90.0)
                .show(ui, |ui| {
                    for p in &self.inputs {
                        ui.monospace(p.display().to_string());
                    }
                });

            ui.separator();

            ui.add_enabled_ui(!self.running, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Mode:");
                    egui::ComboBox::from_id_salt("mode")
                        .selected_text(match self.opts.mode {
                            ProcessMode::Auto => "Auto (images + text)",
                            ProcessMode::Haybale => "Haybale only (images)",
                            ProcessMode::Sugarcube => "Sugarcube only (text/tiny)",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.opts.mode, ProcessMode::Auto, "Auto (images + text)");
                            ui.selectable_value(&mut self.opts.mode, ProcessMode::Haybale, "Haybale only (images)");
                            ui.selectable_value(&mut self.opts.mode, ProcessMode::Sugarcube, "Sugarcube only (text/tiny)");
                        });
                    ui.label("Grid:");
                    ui.selectable_value(&mut self.opts.grid, GridSize::Grid5x5, GridSize::Grid5x5.label());
                    ui.selectable_value(&mut self.opts.grid, GridSize::Grid10x10, GridSize::Grid10x10.label());
                });

                ui.checkbox(&mut self.auto_process, "Start packing as soon as files are dropped");
                ui.checkbox(
                    &mut self.opts.send_to_trash,
                    "Send originals to the Recycle Bin after packing",
                );

                ui.horizontal(|ui| {
                    ui.label("Note:");
                    ui.text_edit_singleline(&mut self.opts.batch_note);
                });
                ui.horizontal(|ui| {
                    ui.label("Tags (comma separated):");
                    ui.text_edit_singleline(&mut self.tags_text);
                });

                ui.horizontal(|ui| {
                    ui.label("Output folder:");
                    let label = self
                        .opts
                        .output_dir
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "next to the dropped files".into());
                    ui.monospace(label);
                    if ui.button("Choose...").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            self.opts.output_dir = Some(d);
                        }
                    }
                    if self.opts.output_dir.is_some() && ui.button("Reset").clicked() {
                        self.opts.output_dir = None;
                    }
                });

                egui::CollapsingHeader::new("Advanced").show(ui, |ui| {
                    ui.add(egui::Slider::new(&mut self.opts.avif_quality, 1..=100).text("AVIF quality"));
                    ui.add(egui::Slider::new(&mut self.opts.avif_speed, 1..=10).text("AVIF speed"));
                    ui.checkbox(&mut self.opts.crop_fill, "Crop to fill tiles (instead of fitting)");
                    ui.checkbox(&mut self.opts.skip_animated, "Skip animated GIFs");
                    ui.add(egui::Slider::new(&mut self.opts.sugarcube_max_files, 10..=5000).text("Max files per cube"));
                    let mut mib = (self.opts.sugarcube_max_raw_bytes / (1024 * 1024)).max(1) as u32;
                    if ui.add(egui::Slider::new(&mut mib, 1..=256).text("Max MiB per cube")).changed() {
                        self.opts.sugarcube_max_raw_bytes = mib as u64 * 1024 * 1024;
                    }
                    ui.checkbox(
                        &mut self.opts.sugarcube_include_any_tiny,
                        "Also pack any other tiny file (up to 64 KiB)",
                    );
                });

                ui.collapsing("Sugarcube tools", |ui| self.sugarcube_tools(ui));
            });

            ui.separator();

            ui.horizontal(|ui| {
                let can_go = !self.running && !self.inputs.is_empty();
                if ui
                    .add_enabled(can_go, egui::Button::new("Process"))
                    .clicked()
                {
                    self.log.clear();
                    self.start(ctx);
                }
                if self.running {
                    ui.spinner();
                    ui.label(&self.stage);
                }
            });

            if let Some((done, total, detail)) = &self.progress {
                let frac = if *total == 0 { 0.0 } else { *done as f32 / *total as f32 };
                ui.add(egui::ProgressBar::new(frac).text(detail.clone()));
            }

          });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_a_folder_queues_and_packs_it() {
        let dir = std::env::temp_dir().join(format!("haycube_gui_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.ahk"), "#NoEnv\n".repeat(50)).unwrap();
        std::fs::write(dir.join("sub/b.txt"), "hello\n".repeat(50)).unwrap();
        {
            use image::codecs::avif::AvifEncoder;
            use image::{ExtendedColorType, ImageEncoder};
            let px = vec![200u8; 64 * 64 * 3];
            let mut out = Vec::new();
            AvifEncoder::new_with_speed_quality(&mut out, 10, 80)
                .write_image(&px, 64, 64, ExtendedColorType::Rgb8)
                .unwrap();
            std::fs::write(dir.join("c.avif"), out).unwrap();
        }

        let mut app = HayCubeApp::new(vec![]);
        let ctx = egui::Context::default();

        let drop = egui::RawInput {
            dropped_files: vec![egui::DroppedFile {
                path: Some(dir.clone()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let _ = ctx.run(drop, |ctx| app.ui_frame(ctx));
        assert!(app.running || app.report.is_some(), "drop should start a batch");

        for _ in 0..1200 {
            let _ = ctx.run(egui::RawInput::default(), |ctx| app.ui_frame(ctx));
            if app.report.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let r = app.report.as_ref().expect("batch should finish");
        assert_eq!(r.text_files_packed, 2, "log: {:?}", app.log);
        assert_eq!(r.sugarcube_outputs.len(), 1);
        assert_eq!(r.images_packed, 1, "existing AVIF should be packed into a Haybale: {:?}", app.log);
        assert!(!r.haybale_outputs.is_empty());
        assert!(app.inputs.is_empty(), "processed items leave the queue");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
