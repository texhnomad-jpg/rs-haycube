use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessMode {
    /// Automatically route images -> Haybale and text/tiny files -> Sugarcube
    Auto,
    /// Only pack images into 5x5 / 10x10 256x256 AVIF Haybale grids
    Haybale,
    /// Only pack text/tiny files into solid-compressed .scube Sugarcubes
    Sugarcube,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GridSize {
    Grid5x5,
    Grid10x10,
}

impl GridSize {
    pub fn cols_rows(self) -> (u32, u32) {
        match self {
            GridSize::Grid5x5 => (5, 5),
            GridSize::Grid10x10 => (10, 10),
        }
    }

    pub fn capacity(self) -> usize {
        let (c, r) = self.cols_rows();
        (c * r) as usize
    }

    pub fn label(self) -> &'static str {
        match self {
            GridSize::Grid5x5 => "5x5 (25 tiles)",
            GridSize::Grid10x10 => "10x10 (100 tiles)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackOptions {
    pub mode: ProcessMode,
    pub grid: GridSize,
    pub tile_size: u32,
    pub crop_fill: bool,
    pub trim_tolerance: u8,
    pub margin_fraction: f32,
    pub avif_quality: u8,
    pub avif_speed: u8,
    pub skip_animated: bool,
    pub sugarcube_max_files: usize,
    pub sugarcube_max_raw_bytes: u64,
    pub sugarcube_include_any_tiny: bool,
    pub sugarcube_tiny_threshold_bytes: u64,
    pub send_to_trash: bool,
    pub batch_note: String,
    pub batch_tags: Vec<String>,
    pub output_dir: Option<PathBuf>,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            mode: ProcessMode::Auto,
            grid: GridSize::Grid5x5,
            tile_size: 256,
            crop_fill: false,
            trim_tolerance: 18,
            margin_fraction: 0.04,
            avif_quality: 50,
            avif_speed: 5,
            skip_animated: true,
            sugarcube_max_files: 300,
            sugarcube_max_raw_bytes: 8 * 1024 * 1024, // 8 MiB raw text per cube
            sugarcube_include_any_tiny: false,
            sugarcube_tiny_threshold_bytes: 64 * 1024, // 64 KiB
            send_to_trash: false,
            batch_note: String::new(),
            batch_tags: Vec::new(),
            output_dir: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HaybaleIndex {
    pub version: u32,
    pub created_utc: String,
    pub atlas_file: String,
    pub grid_cols: u32,
    pub grid_rows: u32,
    pub tile_size: u32,
    pub total_tiles: usize,
    pub note: String,
    pub tags: Vec<String>,
    pub stats: HaybaleStats,
    pub tiles: Vec<HaybaleTile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HaybaleStats {
    pub original_count: usize,
    pub original_bytes: u64,
    pub avif_bytes: u64,
    pub savings_percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HaybaleTile {
    pub index: usize,
    pub row: u32,
    pub col: u32,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub original_name: String,
    pub original_rel_path: String,
    pub orig_width: u32,
    pub orig_height: u32,
    pub orig_bytes: u64,
    pub sha256_short: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SugarcubeManifest {
    pub version: u32,
    pub created_utc: String,
    pub cube_note: String,
    pub tags: Vec<String>,
    pub total_files: usize,
    pub total_raw_bytes: u64,
    pub unique_stream_bytes: u64,
    pub compressed_payload_bytes: u64,
    pub deduplicated_count: usize,
    pub entries: Vec<SugarcubeEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SugarcubeEntry {
    pub id: usize,
    pub name: String,
    pub rel_path: String,
    pub ext: String,
    pub raw_size: u64,
    pub offset: u64,
    pub sha256: String,
    pub modified_utc: Option<String>,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Default)]
pub struct BatchReport {
    pub haybale_outputs: Vec<PathBuf>,
    pub sugarcube_outputs: Vec<PathBuf>,
    pub images_packed: usize,
    pub images_orig_bytes: u64,
    pub images_avif_bytes: u64,
    pub text_files_packed: usize,
    pub text_orig_bytes: u64,
    pub text_cube_bytes: u64,
    pub trashed_count: usize,
    pub skipped: Vec<(PathBuf, String)>,
    pub errors: Vec<(PathBuf, String)>,
}

#[derive(Debug, Clone)]
pub enum ProgressUpdate {
    Stage(String),
    Progress { done: usize, total: usize, detail: String },
    Log(String),
    Finished(BatchReport),
}
