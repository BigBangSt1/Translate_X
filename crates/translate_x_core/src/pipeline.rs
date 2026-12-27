use std::path::{Path, PathBuf};

use tokio::sync::mpsc;

use crate::chunker::{check_chunks, extract_last_page_block, plan_chunks};
use crate::config::{AppConfig, LayoutMode};
use crate::error::Result;
use crate::glossary::Glossary;
use crate::html_packer::{assemble_chunks, pack_and_qa, sanitize_ascii_slug, PackOptions};
use crate::layout_ir::{
    build_batch_translation_prompt, extract_layout_ir, parse_batch_translation_reply,
    render_backgrounds, render_ir_to_html, translation_batches, TransBatchItem,
};
use crate::llm_client::{ImageInput, LlmClient};
use crate::models::{PipelineEvent, PipelineStage, QaReport, LONG_DOC_THRESHOLD_PAGES};
use crate::pdf_engine::{DefaultPdfEngine, PdfEngine};
use crate::pdf_export::export_html_to_pdf;
use crate::prompts::{build_theme_head, layout_system_prompt, translation_system_prompt};

pub struct TranslationPipeline {
    cfg: AppConfig,
    pdf_engine: Box<dyn PdfEngine>,
}

impl TranslationPipeline {
    pub fn new(cfg: AppConfig) -> Self {
        Self {
            cfg,
            pdf_engine: Box::new(DefaultPdfEngine::new()),
        }
    }

    pub fn with_engine(cfg: AppConfig, pdf_engine: Box<dyn PdfEngine>) -> Self {
        Self { cfg, pdf_engine }
    }

    fn emit(tx: &Option<mpsc::UnboundedSender<PipelineEvent>>, event: PipelineEvent) {
        if let Some(sender) = tx {
            let _ = sender.send(event);
        }
    }

    /// Runs the configured pipeline on a PDF file:
    /// - `LayoutMode::TokenSaver` (default): BabelDOC-style native IR (0 layout tokens, 70-90% cheaper).
    /// - `LayoutMode::VisionLukaLoop`: full multimodal Vision pipeline for scanned/complex PDFs.
    pub async fn run(
        &self,
        pdf_path: &Path,
        output_dir: &Path,
        progress_tx: Option<mpsc::UnboundedSender<PipelineEvent>>,
    ) -> Result<QaReport> {
        self.cfg.validate()?;
        match self.cfg.layout_mode {
            LayoutMode::TokenSaver => self.run_token_saver(pdf_path, output_dir, progress_tx).await,
            LayoutMode::VisionLukaLoop => self.run_vision_luka(pdf_path, output_dir, progress_tx).await,
        }
    }

    async fn run_token_saver(
        &self,
        pdf_path: &Path,
        output_dir: &Path,
        progress_tx: Option<mpsc::UnboundedSender<PipelineEvent>>,
    ) -> Result<QaReport> {
        use std::collections::HashMap;

        let llm = LlmClient::new(self.cfg.clone())?;
        let base_work = output_dir.join("work");
        let assets_dir = base_work.join("assets");
        let glossary_path = base_work.join("glossary.md");
        tokio::fs::create_dir_all(&assets_dir).await?;

        Self::emit(
            &progress_tx,
            PipelineEvent::new(
                PipelineStage::Extracting,
                0.08,
                "Pha 1 (0 token): PDFium đang tách khối chữ, tọa độ & hình...",
            ),
        );

        let pdf_owned = pdf_path.to_path_buf();
        let assets_owned = assets_dir.clone();
        let mut ir = tokio::task::spawn_blocking(move || extract_layout_ir(&pdf_owned, &assets_owned))
            .await
            .map_err(|e| crate::error::TranslateError::PdfEngine(format!("Task join error: {e}")))??;

        let total_blocks: usize = ir.pages.iter().map(|p| p.blocks.len()).sum();
        let total_figs: usize = ir.pages.iter().map(|p| p.figures.len()).sum();
        Self::emit(
            &progress_tx,
            PipelineEvent::new(
                PipelineStage::Extracting,
                0.20,
                format!(
                    "Đã tách {} trang, {} khối text, {} hình (0 token LLM).",
                    ir.total_pages, total_blocks, total_figs
                ),
            ),
        );

        let glossary = Glossary::load_or_empty(&glossary_path)?;
        let total_pages = ir.pages.len().max(1);

        // Translate pure text blocks page-by-page (or small batches) in compact JSON
        for (p_idx, page) in ir.pages.iter_mut().enumerate() {
            if page.blocks.is_empty() {
                continue;
            }
            let pct = 0.22 + 0.58 * (p_idx as f32 / total_pages as f32);
            Self::emit(
                &progress_tx,
                PipelineEvent::new(
                    PipelineStage::Translating,
                    pct,
                    format!(
                        "Pha 2 (Tiết kiệm token): Đang dịch text trang {}/{} ({} khối)...",
                        page.page,
                        ir.total_pages,
                        page.blocks.len()
                    ),
                ),
            );

            let items: Vec<TransBatchItem> = page
                .blocks
                .iter()
                .map(|b| TransBatchItem {
                    id: b.id,
                    text: b.text.clone(),
                })
                .collect();

            for chunk in translation_batches(&items) {
                let prompt = build_batch_translation_prompt(chunk, &glossary.to_markdown());
                let raw = llm
                    .generate(
                        "Bạn là chuyên gia dịch thuật Anh–Việt học thuật. Chỉ trả về JSON mảng hợp lệ.",
                        &prompt,
                        &[],
                    )
                    .await?;
                let replies = parse_batch_translation_reply(&raw)?;
                let map: HashMap<u32, String> =
                    replies.into_iter().map(|r| (r.id, r.vi)).collect();
                for block in page.blocks.iter_mut() {
                    if let Some(vi) = map.get(&block.id) {
                        block.translated = vi.clone();
                    }
                }
            }
        }

        // Phase 3: Deterministic Rust HTML build (**0 tokens**)
        Self::emit(
            &progress_tx,
            PipelineEvent::new(
                PipelineStage::BuildingLayout,
                0.84,
                "Pha 3 (0 token): Đang đặt bản dịch vào đúng vị trí trên nền trang gốc...",
            ),
        );
        let stem = pdf_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("document");
        let slug = sanitize_ascii_slug(stem, 55);
        let draft_html = base_work.join("draft.html");
        let (pdf_owned, base_owned) = (pdf_path.to_path_buf(), base_work.clone());
        let numbers: Vec<u32> = ir.pages.iter().map(|p| p.page).collect();
        tokio::task::spawn_blocking(move || render_backgrounds(&pdf_owned, &base_owned, &numbers))
            .await
            .map_err(|e| crate::error::TranslateError::PdfEngine(format!("Task join error: {e}")))??;
        let html = render_ir_to_html(&ir, &slug);
        tokio::fs::write(&draft_html, html).await?;

        // Phase 4: Pack Base64 + 9 Auto-QA gates
        Self::emit(
            &progress_tx,
            PipelineEvent::new(
                PipelineStage::PackingAndQa,
                0.90,
                "Pha 4: Đang đóng gói Base64 & chạy 9 cổng Auto-QA...",
            ),
        );
        let out_html_path = output_dir.join(format!("{slug}_layout_vi.html"));
        let pack_opts = PackOptions {
            jpeg_quality: self.cfg.jpeg_quality,
            max_image_width: self.cfg.max_image_width,
            clean_work_dir: if self.cfg.clean_work_dir {
                Some(base_work.clone())
            } else {
                None
            },
        };
        let mut report = pack_and_qa(&draft_html, &out_html_path, &pack_opts)?;

        // Phase 5: Optional Edge headless PDF export
        if self.cfg.export_pdf {
            if let Some(final_html) = &report.output_html {
                let pdf_out_path = final_html.with_extension("pdf");
                Self::emit(
                    &progress_tx,
                    PipelineEvent::new(
                        PipelineStage::ExportingPdf,
                        0.96,
                        format!("Pha 5: Đang xuất PDF -> {}...", pdf_out_path.display()),
                    ),
                );
                let pdf_result: PathBuf = export_html_to_pdf(final_html, &pdf_out_path).await?;
                report.output_pdf = Some(pdf_result);
            }
        }

        let _ = glossary.save(&glossary_path);
        Self::emit(
            &progress_tx,
            PipelineEvent::new(PipelineStage::Done, 1.0, "Hoàn tất dịch tài liệu (Tiết kiệm token)!"),
        );
        Ok(report)
    }

    async fn run_vision_luka(
        &self,
        pdf_path: &Path,
        output_dir: &Path,
        progress_tx: Option<mpsc::UnboundedSender<PipelineEvent>>,
    ) -> Result<QaReport> {
        let llm = LlmClient::new(self.cfg.clone())?;

        let base_work = output_dir.join("work");
        let assets_dir = base_work.join("assets");
        let pages_dir = base_work.join("pages");
        let chunks_dir = base_work.join("chunks");
        let glossary_path = base_work.join("glossary.md");

        // Phase 1: Extract PDF assets & manifest
        Self::emit(
            &progress_tx,
            PipelineEvent::new(
                PipelineStage::Extracting,
                0.05,
                format!("Pha 1: Đang tách hình & phân tích {}...", pdf_path.display()),
            ),
        );
        let manifest = self
            .pdf_engine
            .inspect_and_extract(pdf_path, &assets_dir, self.cfg.dpi)
            .await?;
        let total_pages = manifest.total_pages;

        Self::emit(
            &progress_tx,
            PipelineEvent::new(
                PipelineStage::Extracting,
                0.15,
                format!(
                    "Đã phân tích {} trang, tách được {} hình.",
                    total_pages,
                    manifest.figures.len()
                ),
            ),
        );

        // Phase 1.5: Plan chunks (always uniform even for short docs so the pipeline is consistent)
        let chunk_max = if total_pages > LONG_DOC_THRESHOLD_PAGES {
            self.cfg.max_chunk_pages
        } else {
            total_pages.clamp(5, 50)
        };
        Self::emit(
            &progress_tx,
            PipelineEvent::new(
                PipelineStage::Chunking,
                0.20,
                format!("Pha 1.5: Đang chia khúc tài liệu (tối đa {chunk_max} trang/khúc)..."),
            ),
        );
        let plan = plan_chunks(&manifest, &chunks_dir, chunk_max)?;

        // Phase 2: Sequential semantic translation with cumulative glossary
        let mut glossary = Glossary::load_or_empty(&glossary_path)?;
        let trans_sys = translation_system_prompt();
        let total_chunks = plan.chunks.len().max(1);

        for (idx, chunk) in plan.chunks.iter().enumerate() {
            let pct = 0.22 + 0.35 * (idx as f32 / total_chunks as f32);
            Self::emit(
                &progress_tx,
                PipelineEvent::new(
                    PipelineStage::Translating,
                    pct,
                    format!(
                        "Pha 2: Đang dịch khúc {}/{} (trang {}-{})...",
                        idx + 1,
                        total_chunks,
                        chunk.start_page,
                        chunk.end_page
                    ),
                ),
            );

            let mut pages_to_render: Vec<u32> = (chunk.start_page..=chunk.end_page).collect();
            if let Some(la) = chunk.lookahead_page {
                pages_to_render.push(la);
            }
            let rendered_paths = self
                .pdf_engine
                .render_pages(pdf_path, &pages_dir, &pages_to_render, 2.0)
                .await?;

            let mut images = Vec::new();
            for p in &rendered_paths {
                images.push(ImageInput::from_file(p)?);
            }

            let prev_tail = if let Some(prev_md_rel) = &chunk.prev_md_file {
                let prev_path = output_dir.join(prev_md_rel);
                if prev_path.exists() {
                    let prev_text = tokio::fs::read_to_string(&prev_path).await?;
                    extract_last_page_block(&prev_text, chunk.start_page.saturating_sub(1))
                        .unwrap_or_default()
                } else {
                    String::new()
                }
            } else {
                String::new()
            };

            let lookahead_note = match chunk.lookahead_page {
                Some(la) => format!(
                    "Ảnh cuối cùng là trang nhìn trước (lookahead) số {la}: CHỈ ĐỌC để hiểu trọn câu vắt trang, KHÔNG dịch và KHÔNG ghi <!-- p:{la} -->."
                ),
                None => String::new(),
            };

            let user_prompt = format!(
                "Hãy dịch chính xác 100% các trang {start}..{end} sang tiếng Việt theo đúng si_translation.md.\n\
                {lookahead_note}\n\
                Bảng thuật ngữ hiện tại (bám sát, không đổi nghĩa):\n{glossary_md}\n\n\
                Khối trang cuối của khúc trước (để nối mạch câu nếu có <!-- cont -->):\n{prev_tail}\n\n\
                Danh sách hình đã tách trong khúc:\n{figs}",
                start = chunk.start_page,
                end = chunk.end_page,
                glossary_md = glossary.to_markdown(),
                figs = serde_json::to_string_pretty(
                    &manifest
                        .figures
                        .iter()
                        .filter(|f| (chunk.start_page..=chunk.end_page).contains(&f.page))
                        .collect::<Vec<_>>()
                )?
            );

            let translated_md = llm.generate(&trans_sys, &user_prompt, &images).await?;
            let md_path = output_dir.join(&chunk.md_file);
            tokio::fs::write(&md_path, &translated_md).await?;

            // Optional incremental glossary extraction via compact second pass on long docs
            if total_pages > LONG_DOC_THRESHOLD_PAGES {
                let g_prompt = format!(
                    "Liệt kê TỐI ĐA 15 thuật ngữ chuyên ngành hoặc tiêu đề lặp mới cần khóa nhất quán từ bản dịch sau. \
                    Mỗi dòng đúng mẫu `- English term → thuật ngữ tiếng Việt`. Nếu không có mục mới, trả về rỗng.\n\n{translated_md}"
                );
                if let Ok(new_terms) = llm
                    .generate("Bạn là chuyên gia quản lý thuật ngữ song ngữ Anh-Việt.", &g_prompt, &[])
                    .await
                {
                    glossary.merge_markdown(&new_terms);
                    glossary.save(&glossary_path)?;
                }
            }
        }

        let check = check_chunks(output_dir, &plan, Some(&glossary_path))?;

        // Phase 2.5: Optional figure label translation notice
        if self.cfg.translate_figures && check.fig_label_blocks > 0 {
            Self::emit(
                &progress_tx,
                PipelineEvent::new(
                    PipelineStage::TranslatingFigures,
                    0.60,
                    format!(
                        "Pha 2.5: Phát hiện {} khối nhãn ảnh ([FIG-LABELS]). Chế độ tự động sẽ đưa vào chú thích <span class=\"fig-labels\"> (tích hợp OCR vẽ đè sẽ mở rộng ở bản tiếp theo).",
                        check.fig_label_blocks
                    ),
                ),
            );
        }

        // Phase 3: Layout reconstruction per chunk
        let stem = pdf_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("document");
        let slug = sanitize_ascii_slug(stem, 55);
        let theme_head_path = base_work.join("theme_head.html");
        tokio::fs::write(&theme_head_path, build_theme_head(&slug, check.has_latex)).await?;

        let layout_sys = layout_system_prompt();
        for (idx, chunk) in plan.chunks.iter().enumerate() {
            let pct = 0.62 + 0.25 * (idx as f32 / total_chunks as f32);
            Self::emit(
                &progress_tx,
                PipelineEvent::new(
                    PipelineStage::BuildingLayout,
                    pct,
                    format!(
                        "Pha 3: Đang dựng bố cục HTML/CSS khúc {}/{} (trang {}-{})...",
                        idx + 1,
                        total_chunks,
                        chunk.start_page,
                        chunk.end_page
                    ),
                ),
            );

            let md_text = tokio::fs::read_to_string(output_dir.join(&chunk.md_file)).await?;
            let mut images = Vec::new();
            for p in chunk.start_page..=chunk.end_page {
                let page_png = pages_dir.join(format!("page_{p}.png"));
                if page_png.exists() {
                    images.push(ImageInput::from_file(&page_png)?);
                }
            }

            let user_prompt = format!(
                "Hãy đối chiếu trực tiếp ảnh các trang gốc {start}..{end} và chuyển bản dịch Markdown dưới đây \
                thành các khối <section id=\"pdf-page-N\" class=\"pdf-page\" data-page=\"N\">...</section>.\n\
                BẮT BUỘC: \n\
                - Đường dẫn ảnh dùng src=\"assets/<ten_file>.png\" (KHÔNG viết work/assets/...).\n\
                - Xóa sạch mọi thẻ trung gian ([HEADER], [FOOTER], [FIG:], [FIG-LABELS], [DIAGRAM-A], [CALLOUT], [FN], <!-- cont -->).\n\
                - Dải chỉ có chữ dùng .multi-column-flow; dải có hình/bảng dùng .col-grid.\n\n\
                === BẢN DỊCH MARKDOWN ===\n{md_text}",
                start = chunk.start_page,
                end = chunk.end_page,
            );

            let sections_html = llm.generate(&layout_sys, &user_prompt, &images).await?;
            let html_path = output_dir.join(&chunk.html_file);
            tokio::fs::write(&html_path, sections_html).await?;
        }

        // Phase 4: Assemble, Base64 pack, 9 Auto-QA gates, clean work/
        Self::emit(
            &progress_tx,
            PipelineEvent::new(
                PipelineStage::PackingAndQa,
                0.90,
                "Pha 4: Đang đóng gói Base64 & chạy 9 cổng Auto-QA...",
            ),
        );
        let draft_html = base_work.join("draft.html");
        assemble_chunks(output_dir, &theme_head_path, &plan, &draft_html)?;

        let out_html_name = format!("{slug}_layout_vi.html");
        let out_html_path = output_dir.join(&out_html_name);
        let pack_opts = PackOptions {
            jpeg_quality: self.cfg.jpeg_quality,
            max_image_width: self.cfg.max_image_width,
            clean_work_dir: if self.cfg.clean_work_dir {
                Some(base_work.clone())
            } else {
                None
            },
        };
        let mut report = pack_and_qa(&draft_html, &out_html_path, &pack_opts)?;

        // Phase 5: Optional PDF export via Microsoft Edge headless
        if self.cfg.export_pdf {
            if let Some(final_html) = &report.output_html {
                let pdf_out_path = final_html.with_extension("pdf");
                Self::emit(
                    &progress_tx,
                    PipelineEvent::new(
                        PipelineStage::ExportingPdf,
                        0.96,
                        format!("Pha 5: Đang xuất PDF -> {}...", pdf_out_path.display()),
                    ),
                );
                let pdf_result: PathBuf = export_html_to_pdf(final_html, &pdf_out_path).await?;
                report.output_pdf = Some(pdf_result);
            }
        }

        Self::emit(
            &progress_tx,
            PipelineEvent::new(PipelineStage::Done, 1.0, "Hoàn tất dịch tài liệu!"),
        );
        Ok(report)
    }
}
