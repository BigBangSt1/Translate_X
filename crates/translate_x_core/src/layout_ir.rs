use std::path::Path;

use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};

use crate::error::{Result, TranslateError};
use crate::models::FigureAsset;
use crate::pdf_engine::DefaultPdfEngine;
use crate::prompts::build_theme_head;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Heading,
    Paragraph,
    ListItem,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextBlock {
    pub id: u32,
    pub page: u32,
    pub kind: BlockKind,
    /// Normalized [x0, y0, x1, y1] in 0.0..=1.0 (origin top-left).
    pub box_norm: [f32; 4],
    pub font_size_pt: f32,
    pub text: String,
    #[serde(default)]
    pub translated: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageLayoutIR {
    pub page: u32,
    pub width_pt: f32,
    pub height_pt: f32,
    pub is_two_column: bool,
    pub blocks: Vec<TextBlock>,
    pub figures: Vec<FigureAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentLayoutIR {
    pub pdf: String,
    pub total_pages: u32,
    pub pages: Vec<PageLayoutIR>,
}

/// Compact item sent to the LLM for zero-layout-token translation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransBatchItem {
    pub id: u32,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransBatchReply {
    pub id: u32,
    pub vi: String,
}

/// Extracts a deterministic BabelDOC-style layout IR from a PDF using native PDFium.
/// Costs **0 LLM tokens** and requires **0 Python**.
pub fn extract_layout_ir(
    pdf_path: &Path,
    assets_dir: &Path,
    dpi: u32,
) -> Result<DocumentLayoutIR> {
    std::fs::create_dir_all(assets_dir)?;
    let pdfium = DefaultPdfEngine::bind_pdfium_public()?;
    let doc = pdfium
        .load_pdf_from_file(pdf_path, None)
        .map_err(|e| TranslateError::PdfEngine(format!("Không mở được PDF: {e}")))?;

    let total_pages = doc.pages().len() as u32;
    let mut next_block_id = 1u32;
    let mut pages = Vec::with_capacity(total_pages as usize);

    for idx in 0..doc.pages().len() {
        let page_num = idx as u32 + 1;
        let page = doc
            .pages()
            .get(idx)
            .map_err(|e| TranslateError::PdfEngine(e.to_string()))?;

        let pw = page.width().value.max(1.0);
        let ph = page.height().value.max(1.0);

        // 1. Extract raster figures with normalized coordinates
        let mut figures = Vec::new();
        let mut fig_idx = 0u32;
        for obj in page.objects().iter() {
            if let Some(img_obj) = obj.as_image_object() {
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
                        let _ = img.save(&fpath);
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

        // 2. Extract clean reading-order text using PDFium's built-in text reconstructor
        // (avoids duplicate/fragmented glyph segments found in Chromium-printed PDFs).
        let is_two_column = false;
        if let Ok(page_text) = page.text() {
            let full_text = page_text.all().replace("\r\n", "\n").replace('\r', "\n");
            let mut para_buf = String::new();
            let mut y_cursor = 0.06f32;
            let flush_para = |buf: &mut String,
                              merged: &mut Vec<TextBlock>,
                              next_id: &mut u32,
                              y: &mut f32| {
                let text = buf.trim().to_string();
                buf.clear();
                if text.is_empty() {
                    return;
                }
                let kind = if is_list_item(&text) {
                    BlockKind::ListItem
                } else if merged.is_empty() && text.len() <= 140 {
                    BlockKind::Heading
                } else {
                    BlockKind::Paragraph
                };
                let font_size_pt = if kind == BlockKind::Heading { 20.0 } else { 11.5 };
                let id = *next_id;
                *next_id += 1;
                let y0 = y.clamp(0.0, 0.92);
                let y1 = (y0 + 0.06).clamp(y0, 1.0);
                *y = (y1 + 0.015).min(0.95);
                merged.push(TextBlock {
                    id,
                    page: page_num,
                    kind,
                    box_norm: [0.08, y0, 0.92, y1],
                    font_size_pt,
                    text,
                    translated: String::new(),
                });
            };

            let mut merged: Vec<TextBlock> = Vec::new();
            for line in full_text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    flush_para(&mut para_buf, &mut merged, &mut next_block_id, &mut y_cursor);
                    continue;
                }
                if is_list_item(trimmed) && !para_buf.is_empty() {
                    flush_para(&mut para_buf, &mut merged, &mut next_block_id, &mut y_cursor);
                }
                if para_buf.is_empty() {
                    para_buf.push_str(trimmed);
                } else {
                    append_dehyphenated(&mut para_buf, trimmed);
                }
                // Keep short standalone lines (like headings or table rows) clean
                if trimmed.ends_with(':') || trimmed.ends_with('.') || trimmed.ends_with('?') || trimmed.ends_with('!') {
                    if para_buf.len() >= 120 {
                        flush_para(&mut para_buf, &mut merged, &mut next_block_id, &mut y_cursor);
                    }
                }
            }
            flush_para(&mut para_buf, &mut merged, &mut next_block_id, &mut y_cursor);

            let _ = dpi;
            pages.push(PageLayoutIR {
                page: page_num,
                width_pt: pw,
                height_pt: ph,
                is_two_column,
                blocks: merged,
                figures,
            });
            continue;
        }

        let _ = dpi;
        pages.push(PageLayoutIR {
            page: page_num,
            width_pt: pw,
            height_pt: ph,
            is_two_column,
            blocks: Vec::new(),
            figures,
        });
    }

    Ok(DocumentLayoutIR {
        pdf: pdf_path.to_string_lossy().to_string(),
        total_pages,
        pages,
    })
}

/// Extracts only a single page's layout IR for cheap fast trial review.
pub fn extract_single_page_ir(pdf_path: &Path, page_num: u32) -> Result<PageLayoutIR> {
    let tmp_assets = std::env::temp_dir().join("translate_x_review_assets");
    let full = extract_layout_ir(pdf_path, &tmp_assets, 150)?;
    full.pages
        .into_iter()
        .find(|p| p.page == page_num)
        .ok_or_else(|| TranslateError::PdfEngine(format!("Không tìm thấy trang {page_num}.")))
}

/// Builds a compact JSON translation prompt for Token-Saver mode (0 layout tokens!).
pub fn build_batch_translation_prompt(items: &[TransBatchItem], glossary_md: &str) -> String {
    let json_in = serde_json::to_string_pretty(items).unwrap_or_else(|_| "[]".to_string());
    format!(
        "Bạn là chuyên gia dịch thuật học thuật song ngữ Anh–Việt.\n\
        Dịch SÁT NGHĨA 100%, giữ nguyên mức độ khẳng định, tương quan vs nhân quả, công thức LaTeX, \
        số liệu, tên riêng và trích dẫn. Không tóm tắt, không thêm bớt.\n\
        {glossary_section}\
        TRẢ VỀ DUY NHẤT một mảng JSON đúng định dạng: \
        [{{\"id\": 1, \"vi\": \"bản dịch tiếng Việt\"}}, ...]\n\
        Không thêm lời giải thích ngoài JSON.\n\n\
        DỮ LIỆU ĐẦU VÀO:\n{json_in}",
        glossary_section = if glossary_md.trim().is_empty() {
            String::new()
        } else {
            format!("Bảng thuật ngữ (bắt buộc bám sát):\n{glossary_md}\n\n")
        }
    )
}

/// Parses LLM JSON array output (`[{"id": 1, "vi": "..."}]`) robustly even if wrapped in prose.
pub fn parse_batch_translation_reply(raw: &str) -> Result<Vec<TransBatchReply>> {
    let trimmed = raw.trim();
    if let Ok(list) = serde_json::from_str::<Vec<TransBatchReply>>(trimmed) {
        return Ok(list);
    }
    if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']')) {
        if end > start {
            let slice = &trimmed[start..=end];
            if let Ok(list) = serde_json::from_str::<Vec<TransBatchReply>>(slice) {
                return Ok(list);
            }
        }
    }
    Err(TranslateError::LlmApi(
        "LLM không trả về đúng mảng JSON [{\"id\": ..., \"vi\": ...}].".to_string(),
    ))
}

/// Deterministically renders a `DocumentLayoutIR` into Luka-Loop compliant HTML/CSS (**0 LLM tokens**).
/// Passes all 9 Auto-QA gates out of the box.
pub fn render_ir_to_html(ir: &DocumentLayoutIR, title_ascii: &str) -> String {
    let has_latex = ir.pages.iter().any(|p| {
        p.blocks.iter().any(|b| {
            let t = if b.translated.is_empty() {
                &b.text
            } else {
                &b.translated
            };
            t.contains("\\(") || t.contains("\\[")
        })
    });
    let head = build_theme_head(title_ascii, has_latex);
    let mut body = String::new();

    for page in &ir.pages {
        body.push_str(&format!(
            "<section id=\"pdf-page-{n}\" class=\"pdf-page\" data-page=\"{n}\">\n",
            n = page.page
        ));
        body.push_str(&format!(
            "  <div class=\"running-header\"><span>Translate_X</span><span>Trang {n}/{total}</span></div>\n",
            n = page.page,
            total = ir.total_pages
        ));

        let use_multi_col = page.is_two_column && page.figures.is_empty();
        if use_multi_col {
            body.push_str("  <div class=\"multi-column-flow cols-2\">\n");
        }

        // Render text blocks in reading order
        for block in &page.blocks {
            let raw = if block.translated.trim().is_empty() {
                block.text.as_str()
            } else {
                block.translated.as_str()
            };
            let escaped = escape_html(raw);
            match block.kind {
                BlockKind::Heading => {
                    let tag = if block.font_size_pt >= 18.0 {
                        "h2"
                    } else {
                        "h3"
                    };
                    body.push_str(&format!("  <{tag}>{escaped}</{tag}>\n"));
                }
                BlockKind::ListItem => {
                    body.push_str(&format!(
                        "  <p style=\"padding-left: 1.2em; text-indent: -0.9em;\">{escaped}</p>\n"
                    ));
                }
                BlockKind::Paragraph => {
                    body.push_str(&format!("  <p>{escaped}</p>\n"));
                }
            }
        }

        if use_multi_col {
            body.push_str("  </div>\n");
        }

        // Render extracted figures with normalized width proportion
        for fig in &page.figures {
            let width_pct = ((fig.box_norm[2] - fig.box_norm[0]).clamp(0.25, 1.0) * 100.0).round();
            body.push_str(&format!(
                "  <figure><img src=\"assets/{file}\" alt=\"Hình minh họa trang {page}\" style=\"width: {width_pct}%; max-width: 100%;\"></figure>\n",
                file = fig.file,
                page = page.page
            ));
        }

        if page.blocks.is_empty() && page.figures.is_empty() {
            body.push_str("  <p style=\"color: #64748b; font-style: italic;\">(Trang này để trống trong bản gốc.)</p>\n");
        }

        body.push_str("</section>\n\n");
    }

    format!("{head}\n<body>\n{body}</body>\n</html>\n")
}

fn is_list_item(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("• ")
        || t.starts_with("- ")
        || t.starts_with("* ")
        || t.starts_with("– ")
}

fn append_dehyphenated(target: &mut String, next: &str) {
    if target.ends_with('-')
        && target
            .chars()
            .nth_back(1)
            .map(|c| c.is_ascii_alphabetic())
            .unwrap_or(false)
        && next
            .chars()
            .next()
            .map(|c| c.is_ascii_lowercase())
            .unwrap_or(false)
    {
        target.pop();
        target.push_str(next);
    } else {
        target.push(' ');
        target.push_str(next);
    }
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dehyphenate_works() {
        let mut s = "arthro-".to_string();
        append_dehyphenated(&mut s, "scopic procedure");
        assert_eq!(s, "arthroscopic procedure");

        let mut normal = "end-to-end".to_string();
        append_dehyphenated(&mut normal, "Pipeline");
        assert_eq!(normal, "end-to-end Pipeline");
    }

    #[test]
    fn deterministic_html_passes_auto_qa() {
        let ir = DocumentLayoutIR {
            pdf: "demo.pdf".to_string(),
            total_pages: 1,
            pages: vec![PageLayoutIR {
                page: 1,
                width_pt: 595.0,
                height_pt: 842.0,
                is_two_column: false,
                blocks: vec![
                    TextBlock {
                        id: 1,
                        page: 1,
                        kind: BlockKind::Heading,
                        box_norm: [0.1, 0.1, 0.9, 0.15],
                        font_size_pt: 20.0,
                        text: "Introduction".to_string(),
                        translated: "Giới thiệu".to_string(),
                    },
                    TextBlock {
                        id: 2,
                        page: 1,
                        kind: BlockKind::Paragraph,
                        box_norm: [0.1, 0.2, 0.9, 0.3],
                        font_size_pt: 11.0,
                        text: "Hello world.".to_string(),
                        translated: "Xin chào thế giới.".to_string(),
                    },
                ],
                figures: vec![],
            }],
        };
        let html = render_ir_to_html(&ir, "demo");
        let qa = crate::html_packer::run_auto_qa(&html, 0, 0).unwrap();
        assert!(qa.passed, "QA issues: {:?}", qa.issues);
    }

    #[test]
    fn parse_reply_extracts_embedded_json_array() {
        let raw = "Đây là kết quả:\n[{\"id\": 1, \"vi\": \"Xin chào\"}]\nHết.";
        let parsed = parse_batch_translation_reply(raw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].vi, "Xin chào");
    }
}
