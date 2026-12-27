pub mod chunker;
pub mod config;
pub mod error;
pub mod glossary;
pub mod html_packer;
pub mod layout_ir;
pub mod llm_client;
pub mod models;
pub mod pdf_engine;
pub mod pdf_export;
pub mod pipeline;
pub mod prompts;

pub use config::{AppConfig, LayoutMode, LlmProvider};
pub use error::{Result, TranslateError};
pub use models::{
    ChunkEntry, ChunkManifest, ChunkPlan, FigureAsset, Manifest, PipelineEvent, PipelineStage,
    QaReport,
};
pub use pipeline::TranslationPipeline;
