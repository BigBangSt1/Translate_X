use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Maximum pages allowed per single PDF translation run (matches skill-luka-loop safety limit).
pub const MAX_PAGES_LIMIT: u32 = 1500;
/// Maximum extracted figures allowed per single PDF translation run.
pub const MAX_FIGURES_LIMIT: usize = 1000;
/// Threshold above which documents are automatically processed in chunks (<= 20 pages each).
pub const LONG_DOC_THRESHOLD_PAGES: u32 = 35;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FigureAsset {
    pub file: String,
    pub page: u32,
    /// "raster" | "vector" | "hybrid"
    pub source: String,
    pub drawings: u32,
    /// "figure" | "table_cell"
    pub placement: String,
    /// Normalized [x0, y0, x1, y1] in 0.0..=1.0
    pub box_norm: [f32; 4],
    pub width_px: u32,
    pub height_px: u32,
    #[serde(default)]
    pub caption: String,
    #[serde(default)]
    pub context: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub pdf: String,
    pub dpi: u32,
    pub total_pages: u32,
    #[serde(default)]
    pub scanned_pages: Vec<u32>,
    #[serde(default)]
    pub manual_crop_pages: Vec<u32>,
    #[serde(default)]
    pub figures: Vec<FigureAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkEntry {
    pub id: String,
    pub start_page: u32,
    pub end_page: u32,
    pub lookahead_page: Option<u32>,
    pub manifest_file: String,
    pub md_file: String,
    pub html_file: String,
    pub prev_md_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkPlan {
    pub pdf: String,
    pub total_pages: u32,
    pub max_pages: u32,
    pub chunks: Vec<ChunkEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkManifest {
    pub id: String,
    pub start_page: u32,
    pub end_page: u32,
    pub lookahead_page: Option<u32>,
    pub scanned_pages: Vec<u32>,
    pub manual_crop_pages: Vec<u32>,
    pub figures: Vec<FigureAsset>,
    pub md_file: String,
    pub html_file: String,
    pub prev_md_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkCheckReport {
    pub total_chunks: usize,
    pub ok_chunks: usize,
    pub total_pages: u32,
    pub covered_pages: u32,
    pub missing_pages: Vec<u32>,
    pub has_latex: bool,
    pub fig_label_blocks: usize,
    pub glossary_entries: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QaReport {
    pub passed: bool,
    pub embedded_images: usize,
    pub tables: usize,
    pub has_latex: bool,
    pub broken_anchors: usize,
    pub leftover_tags: Vec<String>,
    pub issues: Vec<String>,
    pub saved_bytes: usize,
    pub output_html: Option<PathBuf>,
    pub output_pdf: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PipelineStage {
    Extracting,
    Chunking,
    Translating,
    TranslatingFigures,
    BuildingLayout,
    PackingAndQa,
    ExportingPdf,
    Done,
}

#[derive(Debug, Clone)]
pub struct PipelineEvent {
    pub stage: PipelineStage,
    pub progress: f32,
    pub message: String,
}

impl PipelineEvent {
    pub fn new(stage: PipelineStage, progress: f32, message: impl Into<String>) -> Self {
        Self {
            stage,
            progress: progress.clamp(0.0, 1.0),
            message: message.into(),
        }
    }
}
