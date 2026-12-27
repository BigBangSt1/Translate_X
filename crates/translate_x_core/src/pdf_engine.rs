use std::path::{Path, PathBuf};

use pdfium_render::prelude::*;

use crate::error::{Result, TranslateError};
use crate::models::{FigureAsset, Manifest, MAX_FIGURES_LIMIT, MAX_PAGES_LIMIT};

/// Abstraction over the native PDF engine used to inspect, extract figures, and render pages.
pub trait PdfEngine: Send + Sync {
    fn inspect_and_extract<'a>(
        &'a self,
        pdf_path: &'a Path,
        assets_dir: &'a Path,
        dpi: u32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Manifest>> + Send + 'a>>;

    fn render_pages<'a>(
        &'a self,
        pdf_path: &'a Path,
        out_dir: &'a Path,
        pages: &'a [u32],
        scale: f32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<PathBuf>>> + Send + 'a>>;
}

/// 100% Native Rust PDF engine powered by PDFium (`pdfium.dll` on Windows, `libpdfium.so` on Linux).
/// Zero Python dependency.
#[derive(Debug, Clone, Default)]
pub struct DefaultPdfEngine;

impl DefaultPdfEngine {
    pub fn new() -> Self {
        Self
    }

    /// Exposes PDFium binding for `layout_ir` deterministic extraction.
    pub(crate) fn bind_pdfium_public() -> Result<Pdfium> {
        Self::bind_pdfium()
    }

    /// Reads total page count quickly using native PDFium without extracting images.
    pub fn page_count(pdf_path: &Path) -> Result<u32> {
        let pdfium = Self::bind_pdfium()?;
        let doc = pdfium
            .load_pdf_from_file(pdf_path, None)
            .map_err(|e| TranslateError::PdfEngine(format!("Không mở được PDF: {e}")))?;
        Ok(doc.pages().len() as u32)
    }

    /// Returns the path where `pdfium.dll` / `libpdfium.so` is expected if present next to the exe.
    pub fn find_pdfium_dir() -> Option<PathBuf> {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                if dir.join(Self::lib_filename()).exists() {
                    return Some(dir.to_path_buf());
                }
            }
        }
        let cwd = PathBuf::from(".");
        if cwd.join(Self::lib_filename()).exists() {
            return Some(cwd);
        }
        None
    }

    #[cfg(target_os = "windows")]
    fn lib_filename() -> &'static str {
        "pdfium.dll"
    }

    #[cfg(not(target_os = "windows"))]
    fn lib_filename() -> &'static str {
        "libpdfium.so"
    }

    fn bind_pdfium() -> Result<Pdfium> {
        let mut attempts: Vec<String> = Vec::new();

        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let candidate = Pdfium::pdfium_platform_library_name_at_path(dir);
                match Pdfium::bind_to_library(&candidate) {
                    Ok(bindings) => return Ok(Pdfium::new(bindings)),
                    Err(e) => attempts.push(format!("{}: {e}", candidate.display())),
                }
            }
        }

        let local = Pdfium::pdfium_platform_library_name_at_path("./");
        match Pdfium::bind_to_library(&local) {
            Ok(bindings) => return Ok(Pdfium::new(bindings)),
            Err(e) => attempts.push(format!("{}: {e}", local.display())),
        }

        match Pdfium::bind_to_system_library() {
            Ok(bindings) => Ok(Pdfium::new(bindings)),
            Err(e) => {
                attempts.push(format!("system: {e}"));
                Err(TranslateError::PdfEngine(format!(
                    "Không tìm thấy {} cạnh tệp thực thi hoặc trong PATH. Chi tiết: {}",
                    Self::lib_filename(),
                    attempts.join(" | ")
                )))
            }
        }
    }

    fn validate_limits(manifest: &Manifest) -> Result<()> {
        if manifest.total_pages > MAX_PAGES_LIMIT {
            return Err(TranslateError::SafetyLimit(format!(
                "PDF có {} trang, vượt giới hạn an toàn {} trang. Hãy tách theo chương trước.",
                manifest.total_pages, MAX_PAGES_LIMIT
            )));
        }
        if manifest.figures.len() > MAX_FIGURES_LIMIT {
            return Err(TranslateError::SafetyLimit(format!(
                "PDF có {} hình trích xuất, vượt giới hạn an toàn {}.",
                manifest.figures.len(),
                MAX_FIGURES_LIMIT
            )));
        }
        Ok(())
    }

    fn inspect_and_extract_sync(pdf_path: &Path, assets_dir: &Path, dpi: u32) -> Result<Manifest> {
        let pdfium = Self::bind_pdfium()?;
        let doc = pdfium
            .load_pdf_from_file(pdf_path, None)
            .map_err(|e| TranslateError::PdfEngine(format!("Không mở được PDF: {e}")))?;

        let total = doc.pages().len() as u32;
        let mut scanned = Vec::new();
        let mut figures = Vec::new();

        for idx in 0..doc.pages().len() {
            let page_num = idx as u32 + 1;
            let page = doc
                .pages()
                .get(idx)
                .map_err(|e| TranslateError::PdfEngine(e.to_string()))?;

            let text_len = page
                .text()
                .map(|t| t.all().trim().len())
                .unwrap_or(0);

            let pw = page.width().value.max(1.0);
            let ph = page.height().value.max(1.0);
            let mut has_image = false;
            let mut fig_idx = 0u32;

            for obj in page.objects().iter() {
                if let Some(img_obj) = obj.as_image_object() {
                    has_image = true;
                    if let Ok(bounds) = img_obj.bounds() {
                        let bw = (bounds.right().value - bounds.left().value).abs();
                        let bh = (bounds.top().value - bounds.bottom().value).abs();
                        if bw < 40.0 || bh < 40.0 {
                            continue;
                        }
                        if let Ok(img) = img_obj.get_raw_image() {
                            fig_idx += 1;
                            let fname = format!("fig_p{page_num}_{fig_idx}.png");
                            let fpath = assets_dir.join(&fname);
                            img.save(&fpath).map_err(|e| {
                                TranslateError::PdfEngine(format!("Lưu hình thất bại: {e}"))
                            })?;
                            figures.push(FigureAsset {
                                file: fname,
                                page: page_num,
                                source: "raster".to_string(),
                                drawings: 0,
                                placement: "figure".to_string(),
                                box_norm: [
                                    (bounds.left().value / pw).clamp(0.0, 1.0),
                                    (1.0 - bounds.top().value / ph).clamp(0.0, 1.0),
                                    (bounds.right().value / pw).clamp(0.0, 1.0),
                                    (1.0 - bounds.bottom().value / ph).clamp(0.0, 1.0),
                                ],
                                width_px: img.width(),
                                height_px: img.height(),
                                caption: String::new(),
                                context: String::new(),
                            });
                        }
                    }
                }
            }

            if text_len < 25 && has_image {
                scanned.push(page_num);
            }
        }

        let manifest = Manifest {
            pdf: pdf_path.to_string_lossy().to_string(),
            dpi,
            total_pages: total,
            scanned_pages: scanned,
            manual_crop_pages: Vec::new(),
            figures,
        };
        Self::validate_limits(&manifest)?;
        Ok(manifest)
    }

    fn render_pages_sync(
        pdf_path: &Path,
        out_dir: &Path,
        pages: &[u32],
        scale: f32,
    ) -> Result<Vec<PathBuf>> {
        let pdfium = Self::bind_pdfium()?;
        let doc = pdfium
            .load_pdf_from_file(pdf_path, None)
            .map_err(|e| TranslateError::PdfEngine(format!("Không mở được PDF: {e}")))?;

        let mut results = Vec::new();
        for &p in pages {
            if p == 0 || p > doc.pages().len() as u32 {
                continue;
            }
            let page = doc
                .pages()
                .get((p - 1) as u16)
                .map_err(|e| TranslateError::PdfEngine(e.to_string()))?;
            let width = ((page.width().value * scale).round() as i32).max(800);
            let bitmap = page
                .render_with_config(&PdfRenderConfig::new().set_target_width(width))
                .map_err(|e| TranslateError::PdfEngine(e.to_string()))?;
            let out_path = out_dir.join(format!("page_{p}.png"));
            // Pages are opaque: without the alpha channel they can be packed as JPEG later.
            bitmap
                .as_image()
                .into_rgb8()
                .save(&out_path)
                .map_err(|e| TranslateError::PdfEngine(e.to_string()))?;
            results.push(out_path);
        }
        Ok(results)
    }
}

impl PdfEngine for DefaultPdfEngine {
    fn inspect_and_extract<'a>(
        &'a self,
        pdf_path: &'a Path,
        assets_dir: &'a Path,
        dpi: u32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Manifest>> + Send + 'a>> {
        Box::pin(async move {
            if !pdf_path.exists() {
                return Err(TranslateError::PdfNotFound(pdf_path.to_path_buf()));
            }
            tokio::fs::create_dir_all(assets_dir).await?;

            let pdf_owned = pdf_path.to_path_buf();
            let assets_owned = assets_dir.to_path_buf();
            let manifest = tokio::task::spawn_blocking(move || {
                Self::inspect_and_extract_sync(&pdf_owned, &assets_owned, dpi)
            })
            .await
            .map_err(|e| TranslateError::PdfEngine(format!("Task join error: {e}")))??;

            let manifest_path = assets_dir.join("manifest.json");
            tokio::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest)?).await?;
            Ok(manifest)
        })
    }

    fn render_pages<'a>(
        &'a self,
        pdf_path: &'a Path,
        out_dir: &'a Path,
        pages: &'a [u32],
        scale: f32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<PathBuf>>> + Send + 'a>> {
        Box::pin(async move {
            if !pdf_path.exists() {
                return Err(TranslateError::PdfNotFound(pdf_path.to_path_buf()));
            }
            tokio::fs::create_dir_all(out_dir).await?;

            let pdf_owned = pdf_path.to_path_buf();
            let out_owned = out_dir.to_path_buf();
            let pages_owned = pages.to_vec();
            tokio::task::spawn_blocking(move || {
                Self::render_pages_sync(&pdf_owned, &out_owned, &pages_owned, scale)
            })
            .await
            .map_err(|e| TranslateError::PdfEngine(format!("Task join error: {e}")))?
        })
    }
}
