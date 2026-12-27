//! Reads a PDF with PDFium into translatable text blocks (0 LLM tokens), renders page
//! backgrounds without that text, and holds the prompt and reply format of the text translation.

use std::collections::HashSet;
use std::path::Path;

use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};

use crate::error::{Result, TranslateError};
use crate::models::FigureAsset;
use crate::overlay;
use crate::page_layout::{layout_page, BlockGeometry, FontFamily, Glyph, Piece, Rect, Shape, TextStyle};
use crate::pdf_engine::DefaultPdfEngine;
use crate::review::wrap_document;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextBlock {
    pub id: u32,
    pub page: u32,
    pub text: String,
    #[serde(default)]
    pub translated: String,
    /// Missing in sessions of version 1.
    #[serde(default)]
    pub geometry: BlockGeometry,
    /// Background colour to paint over the original, for text that is part of a scanned picture.
    #[serde(default)]
    pub cover: Option<[u8; 3]>,
}

impl TextBlock {
    /// The translation, or the source text while there is none.
    pub fn shown_text(&self) -> &str {
        if self.translated.trim().is_empty() {
            &self.text
        } else {
            &self.translated
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageLayoutIR {
    pub page: u32,
    pub width_pt: f32,
    pub height_pt: f32,
    /// Text to translate, in reading order.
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

fn pdf_error(e: impl std::fmt::Display) -> TranslateError {
    TranslateError::PdfEngine(e.to_string())
}

fn open<'a>(pdfium: &'a Pdfium, pdf_path: &'a Path) -> Result<PdfDocument<'a>> {
    pdfium
        .load_pdf_from_file(pdf_path, None)
        .map_err(|e| TranslateError::PdfEngine(format!("Không mở được PDF: {e}")))
}

/// Extracts the text blocks and figures of every page using native PDFium.
/// Costs **0 LLM tokens** and requires **0 Python**.
pub fn extract_layout_ir(pdf_path: &Path, assets_dir: &Path) -> Result<DocumentLayoutIR> {
    std::fs::create_dir_all(assets_dir)?;
    let pdfium = DefaultPdfEngine::bind_pdfium_public()?;
    let doc = open(&pdfium, pdf_path)?;

    let mut next_id = 1u32;
    let mut pages = Vec::with_capacity(doc.pages().len() as usize);
    for idx in 0..doc.pages().len() {
        let number = u32::from(idx) + 1;
        let page = load(&doc, idx)?;
        let figures = extract_figures(&page, number, assets_dir);
        let lifted = lift_text(&page)?;
        let to_block = |(piece, cover): (Piece, Option<[u8; 3]>)| {
            next_id += 1;
            TextBlock {
                id: next_id - 1,
                page: number,
                text: piece.text,
                translated: String::new(),
                geometry: piece.geometry,
                cover,
            }
        };
        pages.push(PageLayoutIR {
            page: number,
            width_pt: page.width().value.max(1.0),
            height_pt: page.height().value.max(1.0),
            blocks: lifted.blocks.into_iter().map(to_block).collect(),
            figures,
        });
    }
    Ok(DocumentLayoutIR {
        pdf: pdf_path.to_string_lossy().to_string(),
        total_pages: pages.len() as u32,
        pages,
    })
}

fn load<'a>(doc: &PdfDocument<'a>, index: u16) -> Result<PdfPage<'a>> {
    let mut page = doc.pages().get(index).map_err(pdf_error)?;
    // `lift_text` changes objects only for the next rendering; rewriting the page content each
    // time would be slow and can fail on unusual files.
    page.set_content_regeneration_strategy(PdfPageContentRegenerationStrategy::Manual);
    Ok(page)
}

/// Raster images of the page, for the Vision prompts.
fn extract_figures(page: &PdfPage, number: u32, assets_dir: &Path) -> Vec<FigureAsset> {
    let (pw, ph) = (page.width().value.max(1.0), page.height().value.max(1.0));
    let mut figures = Vec::new();
    for obj in page.objects().iter() {
        let Some(img_obj) = obj.as_image_object() else { continue };
        let Ok(b) = img_obj.bounds() else { continue };
        let (left, right) = (b.left().value, b.right().value);
        let (top, bottom) = (b.top().value, b.bottom().value);
        if (right - left).abs() < 40.0 || (top - bottom).abs() < 40.0 {
            continue;
        }
        let Ok(img) = img_obj.get_raw_image() else { continue };
        let file = format!("fig_p{number}_{}.png", figures.len() + 1);
        if img.save(assets_dir.join(&file)).is_err() {
            continue;
        }
        figures.push(FigureAsset {
            file,
            page: number,
            source: "raster".to_string(),
            drawings: 0,
            placement: "figure".to_string(),
            box_norm: [
                (left / pw).clamp(0.0, 1.0),
                (1.0 - top / ph).clamp(0.0, 1.0),
                (right / pw).clamp(0.0, 1.0),
                (1.0 - bottom / ph).clamp(0.0, 1.0),
            ],
            width_px: img.width(),
            height_px: img.height(),
            caption: String::new(),
            context: String::new(),
        });
    }
    figures
}

/// Writes `overlay::background_rel` for each page under `base_dir`: the page as printed, minus
/// the text that `extract_layout_ir` returns as blocks. Blocking.
pub fn render_backgrounds(pdf_path: &Path, base_dir: &Path, pages: &[u32]) -> Result<()> {
    std::fs::create_dir_all(base_dir.join("pages"))?;
    let pdfium = DefaultPdfEngine::bind_pdfium_public()?;
    let doc = open(&pdfium, pdf_path)?;
    for &number in pages {
        let index = u16::try_from(number.saturating_sub(1)).map_err(pdf_error)?;
        let page = load(&doc, index)?;
        let lifted = lift_text(&page)?;
        let width = (page.width().value * 2.5).clamp(1400.0, 2400.0) as i32;
        let mut image = render_rgb(&page, width)?;
        if !lifted.restore.is_empty() {
            let original = render_rgb(&load(&doc, index)?, width)?;
            let scale = width as f32 / page.width().value.max(1.0);
            lifted.restore.iter().for_each(|r| copy_area(&original, &mut image, r, scale));
        }
        let path = base_dir.join(overlay::background_rel(number));
        // A half-written file would be taken for a finished one next time.
        let tmp = path.with_extension("tmp.png");
        image.save(&tmp)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(())
}

/// Copies `rect` (in points) from one rendering of a page to another.
fn copy_area(from: &image::RgbImage, to: &mut image::RgbImage, rect: &Rect, scale: f32) {
    let to_px = |v: f32, max: u32| (v.max(0.0) as u32).min(max);
    let (x0, x1) = (to_px((rect.x0 * scale).floor() - 1.0, to.width()), to_px((rect.x1 * scale).ceil() + 1.0, to.width()));
    let (y0, y1) = (to_px((rect.y0 * scale).floor() - 1.0, to.height()), to_px((rect.y1 * scale).ceil() + 1.0, to.height()));
    for y in y0..y1.min(from.height()) {
        for x in x0..x1.min(from.width()) {
            to.put_pixel(x, y, *from.get_pixel(x, y));
        }
    }
}

fn render_rgb(page: &PdfPage, width: i32) -> Result<image::RgbImage> {
    let config = PdfRenderConfig::new().set_target_width(width);
    Ok(page.render_with_config(&config).map_err(pdf_error)?.as_image().into_rgb8())
}

/// PDF user space to points from the top-left corner of the displayed page, which covers rotated
/// pages and crop boxes.
struct ToDisplay {
    origin: (f32, f32),
    x_axis: (f32, f32),
    y_axis: (f32, f32),
}

impl ToDisplay {
    fn new(page: &PdfPage) -> Result<Self> {
        // PDFium converts to whole pixels, so measure on a very large virtual bitmap.
        const SCALE: f32 = 50.0;
        const SPAN: f32 = 1000.0;
        let config = PdfRenderConfig::new()
            .set_target_width((page.width().value * SCALE) as i32)
            .set_target_height((page.height().value * SCALE) as i32);
        let at = |x: f32, y: f32| -> Result<(f32, f32)> {
            let (px, py) = page
                .points_to_pixels(PdfPoints::new(x), PdfPoints::new(y), &config)
                .map_err(pdf_error)?;
            Ok((px as f32 / SCALE, py as f32 / SCALE))
        };
        let (o, x, y) = (at(0.0, 0.0)?, at(SPAN, 0.0)?, at(0.0, SPAN)?);
        Ok(Self {
            origin: o,
            x_axis: ((x.0 - o.0) / SPAN, (x.1 - o.1) / SPAN),
            y_axis: ((y.0 - o.0) / SPAN, (y.1 - o.1) / SPAN),
        })
    }

    fn direction(&self, x: f32, y: f32) -> (f32, f32) {
        (x * self.x_axis.0 + y * self.y_axis.0, x * self.x_axis.1 + y * self.y_axis.1)
    }

    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        let d = self.direction(x, y);
        (self.origin.0 + d.0, self.origin.1 + d.1)
    }

    fn rect(&self, left: f32, bottom: f32, right: f32, top: f32) -> Rect {
        let (a, b) = (self.point(left, bottom), self.point(right, top));
        Rect::new(a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1))
    }
}

#[derive(Default)]
struct Lifted {
    /// Text to translate, with a cover colour if it is part of a scan.
    blocks: Vec<(Piece, Option<[u8; 3]>)>,
    /// Where untranslated characters became invisible too, because the PDF stores them in one
    /// object with translated text (such as the "1." of a heading).
    restore: Vec<Rect>,
}

/// Finds the text blocks of a page and makes them invisible in the loaded page (the file is not
/// touched), so rendering it afterwards gives the background.
fn lift_text(page: &PdfPage) -> Result<Lifted> {
    let to_display = ToDisplay::new(page)?;
    let Ok(text) = page.text() else { return Ok(Default::default()) };
    let chars = text.chars();
    let size = (page.width().value, page.height().value);
    // Letters of formulas often lie beyond U+FFFF, where PDFium reports two halves.
    let mut first_half = None;
    let mut glyphs: Vec<Glyph> = Vec::new();
    for (index, c) in chars.iter().enumerate() {
        let value = c.unicode_value();
        let ch = match (value, first_half.take()) {
            (0xd800..=0xdbff, _) => {
                first_half = Some((value, glyphs.len()));
                '\u{fffd}'
            }
            (0xdc00..=0xdfff, Some((high, at))) => {
                if let Some(first) = glyphs.get_mut(at) {
                    first.ch = char::from_u32(0x10000 + ((high - 0xd800) << 10) + (value - 0xdc00)).unwrap_or('\u{fffd}');
                }
                continue;
            }
            _ => char::from_u32(value).unwrap_or('\u{fffd}'),
        };
        glyphs.extend(read_glyph(index, ch, &c, &to_display, size));
    }
    let mut layout = layout_page(&glyphs, &read_shapes(page, &to_display), size);

    let is_hidden = |index: usize| {
        chars.get(index).is_ok_and(|c| c.render_mode().is_ok_and(|m| m == PdfPageTextRenderMode::Invisible))
    };
    let hide = |piece: &Piece| {
        for &index in &piece.glyphs {
            if let Ok(c) = chars.get(index) {
                if let Ok(mut object) = c.text_object() {
                    // Failing leaves the original visible below the translation; nothing to do.
                    let _ = object.set_render_mode(PdfPageTextRenderMode::Invisible);
                }
            }
        }
    };
    // Invisible from the start: the recognised text of a scan.
    let scanned: HashSet<usize> = glyphs.iter().map(|g| g.index).filter(|i| is_hidden(*i)).collect();
    let is_scan = |p: &Piece| p.glyphs.iter().filter(|i| scanned.contains(i)).count() * 2 > p.glyphs.len();

    // Invisible text without a scan belongs to letters drawn as lines, as CAD programs do. They
    // cannot be taken out of the drawing, so they stay.
    if !is_scanned_page(page) {
        layout.blocks.retain(|p| !is_scan(p));
    }
    let page_image = if layout.blocks.iter().any(is_scan) { Some(render_rgb(page, size.0 as i32)?) } else { None };
    let blocks: Vec<(Piece, Option<[u8; 3]>)> = layout
        .blocks
        .into_iter()
        .map(|p| {
            let cover = page_image.as_ref().filter(|_| is_scan(&p)).map(|img| paper_color(img, &p.geometry.rect));
            (p, cover)
        })
        .collect();
    blocks.iter().filter(|(_, cover)| cover.is_none()).for_each(|(p, _)| hide(p));
    let areas: Vec<Rect> = blocks.iter().filter(|(p, _)| p.geometry.lines > 1).map(|(p, _)| p.geometry.rect).collect();
    hide_inner_lines(page, &to_display, &areas);

    // One text object can hold translated and untranslated lines. Hiding the rest of such a line
    // may in turn hide others, so repeat until nothing changes.
    let mut kept = layout.kept;
    let mut restore = Vec::new();
    loop {
        let (lost, rest): (Vec<Piece>, Vec<Piece>) = kept
            .into_iter()
            .partition(|p| p.glyphs.iter().any(|i| !scanned.contains(i) && is_hidden(*i)));
        kept = rest;
        if lost.is_empty() {
            return Ok(Lifted { blocks, restore });
        }
        lost.iter().for_each(&hide);
        let areas = lost.iter().flat_map(|p| &p.glyphs).filter_map(|&i| {
            let b = chars.get(i).ok()?.tight_bounds().ok()?;
            Some(to_display.rect(b.left().value, b.bottom().value, b.right().value, b.top().value))
        });
        restore.extend(areas);
    }
}

/// Most of the page is covered by pictures.
fn is_scanned_page(page: &PdfPage) -> bool {
    let area = |r: PdfRect| (r.right().value - r.left().value).abs() * (r.top().value - r.bottom().value).abs();
    let images = page.objects().iter().filter(|o| o.as_image_object().is_some());
    let covered: f32 = images.filter_map(|o| o.bounds().ok()).map(|b| area(b.to_rect())).sum();
    covered > 0.5 * page.width().value * page.height().value
}

/// Fraction bars and underlines inside a paragraph would strike through its translation, where the
/// words have moved.
fn hide_inner_lines(page: &PdfPage, to_display: &ToDisplay, paragraphs: &[Rect]) {
    for mut object in page.objects().iter() {
        let Ok(b) = object.bounds() else { continue };
        let Some(path) = object.as_path_object_mut() else { continue };
        let r = to_display.rect(b.left().value, b.bottom().value, b.right().value, b.top().value);
        let inside = |p: &Rect| r.x0 > p.x0 - 1.0 && r.x1 < p.x1 + 1.0 && r.y0 > p.y0 + 4.0 && r.y1 < p.y1;
        if r.height() < 2.5 && r.width() > r.height() && paragraphs.iter().any(inside) {
            let _ = path.set_fill_and_stroke_mode(PdfPathFillMode::None, false);
        }
    }
}

fn read_glyph(index: usize, ch: char, c: &PdfPageTextChar, to_display: &ToDisplay, page: (f32, f32)) -> Option<Glyph> {
    let blank = |ch: char| Glyph {
        index,
        ch,
        rect: Rect::default(),
        baseline: 0.0,
        size: 1.0,
        style: TextStyle::default(),
        math: false,
        upright: true,
    };
    if ch.is_whitespace() || ch == '\0' {
        return Some(blank(' '));
    }
    let b = c.loose_bounds().ok()?;
    let rect = to_display.rect(b.left().value, b.bottom().value, b.right().value, b.top().value);
    let (ox, oy) = c.origin().ok()?;
    let baseline = to_display.point(ox.value, oy.value).1;
    let on_page = rect.x1 > 0.0 && rect.x0 < page.0 && rect.y1 > 0.0 && rect.y0 < page.1;
    if rect.width() <= 0.0 || !on_page {
        return None;
    }
    // `scaled_font_size` is wrong for turned text, which this page may consist of.
    let (dx, dy, scale) = match c.matrix() {
        Ok(m) => {
            let (dx, dy) = to_display.direction(m.a(), m.b());
            (dx, dy, m.c().hypot(m.d()))
        }
        Err(_) => (1.0, 0.0, 1.0),
    };
    let size = c.unscaled_font_size().value.abs() * scale;
    let name = c.font_name().to_lowercase();
    let has = |parts: &[&str]| parts.iter().any(|p| name.contains(p));
    let mono = has(&["courier", "mono", "consol", "cmtt", "menlo"]) || c.font_is_fixed_pitch();
    let sans = has(&["sans", "arial", "helvetica", "calibri", "segoe", "verdana", "roboto", "inter"]);
    let serif = has(&["times", "serif", "roman", "georgia", "cambria", "garamond", "palatino", "cmr", "cmbx", "cmti", "sfrm", "book"])
        || c.font_is_serif();
    let color = c.fill_color().map(|c| [c.red(), c.green(), c.blue()]).unwrap_or_default();
    Some(Glyph {
        index,
        ch,
        rect,
        baseline,
        size: size.max(1.0),
        style: TextStyle {
            family: if mono {
                FontFamily::Mono
            } else if serif && !sans {
                FontFamily::Serif
            } else {
                FontFamily::Sans
            },
            bold: has(&["bold", "black", "heavy", "cmbx", "sfbx"]) || c.font_is_bold_reenforced(),
            italic: has(&["italic", "oblique", "cmti", "sfti"]) || c.font_is_italic(),
            color,
        },
        math: has(&["cmmi", "cmsy", "cmex", "msam", "msbm", "math", "mt extra", "mtextra", "symbol"]),
        upright: dx > 0.0 && dy.abs() < 0.05 * dx,
    })
}

fn read_shapes(page: &PdfPage, to_display: &ToDisplay) -> Vec<Shape> {
    let (pw, ph) = (page.width().value, page.height().value);
    page.objects()
        .iter()
        .filter_map(|obj| {
            let image = match &obj {
                PdfPageObject::Path(path) => {
                    // White fills are erasers behind the text, not visible boxes.
                    let white = path.fill_color().is_ok_and(|c| c.red() > 250 && c.green() > 250 && c.blue() > 250);
                    if white && !path.is_stroked().unwrap_or(false) {
                        return None;
                    }
                    false
                }
                PdfPageObject::Image(_) | PdfPageObject::XObjectForm(_) => true,
                _ => return None,
            };
            let b = obj.bounds().ok()?;
            let rect = to_display.rect(b.left().value, b.bottom().value, b.right().value, b.top().value);
            // Page-sized pictures (scans, slide backgrounds) and forms are what the text is on.
            let backdrop = rect.width() * rect.height() > 0.5 * pw * ph;
            (!(image && backdrop)).then_some(Shape { rect, image })
        })
        .collect()
}

/// Most common light colour around the text of a scan.
fn paper_color(page: &image::RgbImage, rect: &Rect) -> [u8; 3] {
    let clamp = |v: f32, max: u32| (v.max(0.0) as u32).min(max.saturating_sub(1));
    let (x0, x1) = (clamp(rect.x0 - 2.0, page.width()), clamp(rect.x1 + 2.0, page.width()));
    let (y0, y1) = (clamp(rect.y0 - 1.0, page.height()), clamp(rect.y1 + 1.0, page.height()));
    let mut pixels: Vec<[u8; 3]> = (y0..=y1).flat_map(|y| (x0..=x1).map(move |x| page.get_pixel(x, y).0)).collect();
    pixels.sort_by_key(|p| p.iter().map(|v| u32::from(*v)).sum::<u32>());
    // Ink covers well under half of a text line, so this is paper rather than letters.
    pixels[pixels.len() * 7 / 10]
}

/// Builds a compact JSON translation prompt for Token-Saver mode (0 layout tokens!).
pub fn build_batch_translation_prompt(items: &[TransBatchItem], glossary_md: &str) -> String {
    let json_in = serde_json::to_string_pretty(items).unwrap_or_else(|_| "[]".to_string());
    format!(
        "Bạn là chuyên gia dịch thuật học thuật song ngữ Anh–Việt.\n\
        Dịch SÁT NGHĨA 100%, giữ nguyên mức độ khẳng định, tương quan vs nhân quả, công thức LaTeX, \
        số liệu, tên riêng và trích dẫn. Không tóm tắt, không thêm bớt. \
        Diễn đạt gọn: bản dịch được đặt vào đúng khung chữ của bản gốc.\n\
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

/// Splits the blocks of a page into LLM calls. Tables have many tiny blocks, so the limit is
/// mostly the amount of text.
pub fn translation_batches(items: &[TransBatchItem]) -> Vec<&[TransBatchItem]> {
    const MAX_ITEMS: usize = 60;
    const MAX_CHARS: usize = 6000;
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = 0;
    for (i, item) in items.iter().enumerate() {
        let len = item.text.chars().count();
        if i > start && (i - start == MAX_ITEMS || chars + len > MAX_CHARS) {
            out.push(&items[start..i]);
            start = i;
            chars = 0;
        }
        chars += len;
    }
    if start < items.len() {
        out.push(&items[start..]);
    }
    out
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
            if let Ok(list) =
                serde_json::from_str::<Vec<TransBatchReply>>(&escape_invalid_json_backslashes(slice))
            {
                return Ok(list);
            }
        }
    }
    Err(TranslateError::LlmApi(
        "LLM không trả về đúng mảng JSON [{\"id\": ..., \"vi\": ...}].".to_string(),
    ))
}

/// LLMs often emit LaTeX such as `\(x\)` inside JSON strings without escaping the backslash.
/// Doubles every backslash that does not start a valid JSON escape.
pub(crate) fn escape_invalid_json_backslashes(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c != '\\' {
            continue;
        }
        match chars.peek() {
            Some(&n) if matches!(n, '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' | 'u') => {
                out.push(n);
                chars.next();
            }
            _ => out.push('\\'),
        }
    }
    out
}

/// Renders the document as HTML with the original layout (**0 LLM tokens**). The images it refers
/// to come from `render_backgrounds`.
pub fn render_ir_to_html(ir: &DocumentLayoutIR, title_ascii: &str) -> String {
    let body: String = ir.pages.iter().map(|p| overlay::page_section(p, false)).collect();
    wrap_document(title_ascii, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u32, len: usize) -> TransBatchItem {
        TransBatchItem { id, text: "x".repeat(len) }
    }

    #[test]
    fn batches_are_limited_by_text_and_count_and_lose_nothing() {
        let small: Vec<_> = (0..130).map(|i| item(i, 5)).collect();
        let sizes: Vec<usize> = translation_batches(&small).iter().map(|b| b.len()).collect();
        assert_eq!(sizes, [60, 60, 10]);
        let big = [item(1, 4000), item(2, 4000), item(3, 9000), item(4, 10)];
        let sizes: Vec<usize> = translation_batches(&big).iter().map(|b| b.len()).collect();
        assert_eq!(sizes, [1, 1, 1, 1]);
        assert!(translation_batches(&[]).is_empty());
    }

    #[test]
    fn document_html_passes_auto_qa_once_images_are_embedded() {
        let page = crate::review::tests::source_page(1, &["Hello world.", "The rate is only = 5."]);
        let ir = DocumentLayoutIR { pdf: "demo.pdf".into(), total_pages: 1, pages: vec![page] };
        let html = render_ir_to_html(&ir, "demo").replace("pages/bg_1.png", "data:image/png;base64,AA==");
        let qa = crate::html_packer::run_auto_qa(&html, 0, 0).unwrap();
        assert!(qa.passed, "QA issues: {:?}", qa.issues);
    }

    #[test]
    fn parse_reply_accepts_unescaped_latex_backslashes() {
        let raw = r#"[{"id": 1, "vi": "Cho \(x\) và\n\(y\)"}]"#;
        let parsed = parse_batch_translation_reply(raw).unwrap();
        assert_eq!(parsed[0].vi, "Cho \\(x\\) và\n\\(y\\)");
    }

    #[test]
    fn parse_reply_extracts_embedded_json_array() {
        let raw = "Đây là kết quả:\n[{\"id\": 1, \"vi\": \"Xin chào\"}]\nHết.";
        let parsed = parse_batch_translation_reply(raw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].vi, "Xin chào");
    }
}
