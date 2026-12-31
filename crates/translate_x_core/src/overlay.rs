//! Puts translated text back at its original place: chooses a font size at which it fits, and
//! writes the page as HTML over a picture of the original without its text.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::layout_ir::{PageLayoutIR, TextBlock};
use crate::page_layout::{Align, BlockGeometry, FontFamily, Rect, TextStyle};

/// Text is never made smaller than this share of its original size; beyond it, it overflows.
const MIN_SCALE: f32 = 0.6;
/// Below this share the reader notices, so the review screen points the block out.
const TIGHT_SCALE: f32 = 0.8;
/// Tightest line spacing that keeps stacked Vietnamese accents apart.
const MIN_LINE_HEIGHT: f32 = 1.15;
/// Browsers round glyph positions, so leave a little air on each line.
const WIDTH_SAFETY: f32 = 1.015;

/// Marks a section made by `page_section`; `styles_for` looks for it.
const PAGE_CLASS: &str = "tx-page";

pub fn background_rel(page: u32) -> String {
    format!("pages/bg_{page}.png")
}

// ---- Font metrics ----

struct Face {
    ascent: f32,
    descent: f32,
    /// Advance widths in em for every character up to U+20FF that the font has.
    widths: HashMap<char, f32>,
}

/// File name on Windows and of the metric-compatible Linux font.
fn font_files(style: &TextStyle) -> (&'static str, &'static str) {
    use FontFamily::{Mono, Sans, Serif};
    match (style.family, style.bold, style.italic) {
        (Sans, false, false) => ("arial.ttf", "LiberationSans-Regular.ttf"),
        (Sans, true, false) => ("arialbd.ttf", "LiberationSans-Bold.ttf"),
        (Sans, false, true) => ("ariali.ttf", "LiberationSans-Italic.ttf"),
        (Sans, true, true) => ("arialbi.ttf", "LiberationSans-BoldItalic.ttf"),
        (Serif, false, false) => ("times.ttf", "LiberationSerif-Regular.ttf"),
        (Serif, true, false) => ("timesbd.ttf", "LiberationSerif-Bold.ttf"),
        (Serif, false, true) => ("timesi.ttf", "LiberationSerif-Italic.ttf"),
        (Serif, true, true) => ("timesbi.ttf", "LiberationSerif-BoldItalic.ttf"),
        (Mono, _, _) => ("cour.ttf", "LiberationMono-Regular.ttf"),
    }
}

fn css_font(family: FontFamily) -> &'static str {
    match family {
        FontFamily::Sans => "Arial,'Liberation Sans',sans-serif",
        FontFamily::Serif => "'Times New Roman','Liberation Serif',serif",
        FontFamily::Mono => "'Courier New','Liberation Mono',monospace",
    }
}

fn load_face(files: (&str, &str)) -> Option<Face> {
    let windows = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let candidates = [
        windows.join("Fonts").join(files.0),
        PathBuf::from("/usr/share/fonts/truetype/liberation").join(files.1),
    ];
    let data = candidates.iter().find_map(|p| std::fs::read(p).ok())?;
    let face = ttf_parser::Face::parse(&data, 0).ok()?;
    let em = f32::from(face.units_per_em());
    let widths = ('\u{20}'..='\u{20ff}')
        .filter_map(|c| Some((c, f32::from(face.glyph_hor_advance(face.glyph_index(c)?)?) / em)))
        .collect();
    Some(Face {
        ascent: f32::from(face.ascender()) / em,
        descent: -f32::from(face.descender()) / em,
        widths,
    })
}

/// Rough widths for the case that the font file is missing.
fn estimated_width(c: char) -> f32 {
    match c {
        ' ' | '.' | ',' | ';' | ':' | '\'' | '|' | '!' | 'i' | 'j' | 'l' | 'I' | 't' | 'f' | 'r' | '(' | ')' => 0.33,
        'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.9,
        c if c.is_uppercase() => 0.72,
        c if (c as u32) >= 0x2e80 => 1.0,
        _ => 0.56,
    }
}

fn face(style: &TextStyle) -> &'static Face {
    static FACES: OnceLock<HashMap<(FontFamily, bool, bool), Face>> = OnceLock::new();
    let faces = FACES.get_or_init(|| {
        let mut map = HashMap::new();
        for family in [FontFamily::Sans, FontFamily::Serif, FontFamily::Mono] {
            for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
                let style = TextStyle { family, bold, italic, ..Default::default() };
                let face = load_face(font_files(&style)).unwrap_or(Face {
                    ascent: 0.9,
                    descent: 0.21,
                    widths: HashMap::new(),
                });
                map.insert((family, bold, italic), face);
            }
        }
        map
    });
    &faces[&(style.family, style.bold, style.italic)]
}

impl Face {
    fn text_width(&self, text: &str) -> f32 {
        text.chars()
            .map(|c| self.widths.get(&c).copied().unwrap_or_else(|| estimated_width(c)))
            .sum::<f32>()
            * WIDTH_SAFETY
    }
}

// ---- Fitting ----

#[derive(Debug, Clone, PartialEq)]
struct Fit {
    area: Rect,
    size: f32,
    line_height: f32,
    /// Font size relative to the original.
    scale: f32,
}

/// Number of lines the words need in a line of `width` em.
fn count_lines(words: &[f32], space: f32, width: f32) -> usize {
    let mut lines = 1;
    let mut used = 0.0;
    for &w in words {
        if used > 0.0 && used + space + w > width {
            lines += 1;
            used = 0.0;
        }
        used += if used > 0.0 { space + w } else { w };
        // Words wider than the line are broken anywhere.
        while used > width {
            lines += 1;
            used -= width;
        }
    }
    lines
}

/// Horizontal space for the text: its own width, or everything free around it.
fn horizontal(g: &BlockGeometry, wide: bool) -> (f32, f32) {
    if !wide {
        return (g.rect.x0, g.rect.x1);
    }
    match g.align {
        Align::Center => {
            let c = g.rect.center_x();
            let half = (c - g.room.x0).min(g.room.x1 - c).max(g.rect.width() / 2.0);
            (c - half, c + half)
        }
        Align::Right => (g.room.x0, g.rect.x1),
        Align::Left | Align::Justify => (g.rect.x0, g.room.x1),
    }
}

fn fit(text: &str, g: &BlockGeometry) -> Fit {
    let face = face(&g.style);
    let words: Vec<f32> = text.split_whitespace().map(|w| face.text_width(w)).collect();
    let space = face.text_width(" ");
    let one_line = words.iter().sum::<f32>() + space * words.len().saturating_sub(1) as f32;

    // Chromium centres the font's ascent + descent within the line height.
    let top = |size: f32, line_height: f32| {
        g.first_baseline - size * (face.ascent + (line_height - face.ascent - face.descent) / 2.0)
    };
    let place = |scale: f32, line_height: f32, wide: bool, lines: usize| {
        let size = g.size * scale;
        let (x0, x1) = horizontal(g, wide);
        let y0 = top(size, line_height);
        Fit {
            area: Rect::new(x0, y0, x1, y0 + lines as f32 * size * line_height),
            size,
            line_height,
            scale,
        }
    };
    let steps = |from: f32, to: f32| {
        let n = ((from - to) / 0.025).round() as i32;
        (0..=n).map(move |i| from - i as f32 * 0.025)
    };

    // A single line stays a single line if that takes only a little shrinking.
    if g.lines <= 1 {
        for scale in steps(1.0, 0.85) {
            for wide in [false, true] {
                let (x0, x1) = horizontal(g, wide);
                if one_line * g.size * scale <= x1 - x0 {
                    return place(scale, g.line_height, true, 1);
                }
            }
        }
    }
    let bottom = g.room.y1.max(g.rect.y1);
    // Wide paragraphs keep their column; short texts may use the free space next to them.
    let widths: &[bool] = if g.lines > 2 { &[false] } else { &[false, true] };
    for scale in steps(1.0, MIN_SCALE) {
        for &wide in widths {
            let (x0, x1) = horizontal(g, wide);
            let lines = count_lines(&words, space, (x1 - x0) / (g.size * scale));
            for line_height in [g.line_height, g.line_height.min(MIN_LINE_HEIGHT)] {
                let fit = place(scale, line_height, wide, lines);
                // The last line needs room for its descenders, not for its full spacing.
                let spare = fit.size * (line_height - face.ascent - face.descent).max(0.0) / 2.0;
                if fit.area.y1 - spare <= bottom + 0.1 * g.size {
                    return fit;
                }
            }
        }
    }
    let wide = g.lines <= 2;
    let (x0, x1) = horizontal(g, wide);
    let lines = count_lines(&words, space, (x1 - x0) / (g.size * MIN_SCALE));
    place(MIN_SCALE * 0.999, MIN_LINE_HEIGHT.min(g.line_height), wide, lines)
}

/// Whether the text had to be made so small that a shorter wording would read better.
pub fn is_tight(text: &str, geometry: &BlockGeometry) -> bool {
    fit(text, geometry).scale < TIGHT_SCALE
}

// ---- HTML ----

fn px(pt: f32) -> u32 {
    (pt * 96.0 / 72.0).ceil() as u32
}

/// CSS size in pixels of a section made by `page_section`.
pub fn section_size(html: &str) -> Option<(u32, u32)> {
    let attr = |name: &str| -> Option<u32> {
        let rest = html.split_once(&format!("{name}=\""))?.1;
        rest.split_once('"')?.0.parse().ok()
    };
    html.contains(PAGE_CLASS).then_some(())?;
    Some((attr("data-w")?, attr("data-h")?))
}

/// Named page of the print layout, e.g. `tx59528x84189` for A4 (hundredths of a point).
fn print_page(width: f32, height: f32) -> String {
    format!("tx{}x{}", (width * 100.0).round(), (height * 100.0).round())
}

/// Page as `<section>`: a picture filling it, and `inner` on top.
fn frame(page: &PageLayoutIR, image: &str, alt: &str, inner: &str) -> String {
    let (n, w, h) = (page.page, page.width_pt, page.height_pt);
    format!(
        "<section id=\"pdf-page-{n}\" class=\"pdf-page {PAGE_CLASS}\" data-page=\"{n}\" data-w=\"{}\" data-h=\"{}\" \
         style=\"width:{w:.2}pt;height:{h:.2}pt;page:{}\">\n\
         <img class=\"tx-bg\" src=\"{image}\" alt=\"{alt}\">\n{inner}</section>\n\n",
        px(w),
        px(h),
        print_page(w, h),
    )
}

/// The original page as one picture.
pub fn original_section(page: &PageLayoutIR, image: &str) -> String {
    frame(page, image, &format!("Trang {} giữ nguyên bản gốc", page.page), "")
}

/// Translated page. With `numbered`, every block carries its 1-based number so that the review
/// chat can refer to "đoạn N"; exported files must use `numbered = false`.
pub fn page_section(page: &PageLayoutIR, numbered: bool) -> String {
    let mut inner = String::new();
    for (i, block) in page.blocks.iter().enumerate() {
        inner.push_str(&text_div(block, numbered.then_some(i + 1)));
    }
    frame(page, &background_rel(page.page), &format!("Nền trang {}", page.page), &inner)
}

fn text_div(block: &TextBlock, number: Option<usize>) -> String {
    let text = block.shown_text();
    let g = &block.geometry;
    let f = fit(text, g);
    let align = match g.align {
        Align::Left => "left",
        Align::Center => "center",
        Align::Right => "right",
        Align::Justify => "justify",
    };
    let [r, gr, b] = g.style.color;
    let mut css = format!(
        "left:{:.2}pt;top:{:.2}pt;width:{:.2}pt;font:{}{}{:.2}pt/{:.3} {};text-align:{align};color:#{r:02x}{gr:02x}{b:02x}",
        f.area.x0,
        f.area.y0,
        f.area.width(),
        if g.style.italic { "italic " } else { "" },
        if g.style.bold { "bold " } else { "" },
        f.size,
        f.line_height,
        css_font(g.style.family),
    );
    let marker = number.map_or(String::new(), |n| {
        let tight = if f.scale < TIGHT_SCALE { " tx-tight" } else { "" };
        format!("<span class=\"rv-n{tight}\">{n}</span>")
    });
    // Scanned text that was not changed (formulas, symbols) is already in the picture, drawn
    // better than its recognised text can be typeset.
    if block.cover.is_some() && text.trim() == block.text.trim() {
        return match number {
            Some(_) => format!("<div class=\"tx-t\" style=\"{css}\">{marker}</div>\n"),
            None => String::new(),
        };
    }
    let mut out = String::new();
    if let Some([r, gr, b]) = block.cover {
        // The original text is part of a scanned picture: paint over it.
        let bottom = f.area.y1.max(g.rect.y1);
        out.push_str(&format!(
            "<div class=\"tx-c\" style=\"left:{:.2}pt;top:{:.2}pt;width:{:.2}pt;height:{:.2}pt;background:#{r:02x}{gr:02x}{b:02x}\"></div>\n",
            g.rect.x0 - 1.0,
            g.rect.y0.min(f.area.y0),
            f.area.x1.max(g.rect.x1) - g.rect.x0 + 2.0,
            bottom - g.rect.y0.min(f.area.y0),
        ));
        css.push_str(";z-index:1");
    }
    out.push_str(&format!("<div class=\"tx-t\" style=\"{css}\">{marker}{}</div>\n", text_html(text)));
    out
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Text as HTML; `x_i` and `x^T` with a single letter in front are set as in formulas.
fn text_html(s: &str) -> String {
    static INDEX: OnceLock<regex::Regex> = OnceLock::new();
    let index = INDEX.get_or_init(|| regex::Regex::new(r"\b(\p{L})([_^])([\p{L}\p{N}]{1,3})\b").expect("valid pattern"));
    index
        .replace_all(&escape(s), |c: &regex::Captures| {
            let tag = if &c[2] == "_" { "sub" } else { "sup" };
            format!("{}<{tag}>{}</{tag}>", &c[1], &c[3])
        })
        .into_owned()
}

/// `<style>` needed by the sections in `body`, or nothing if there are none of ours.
/// Every page size in the document gets its own print page.
pub fn styles_for(body: &str) -> String {
    if !body.contains(PAGE_CLASS) {
        return String::new();
    }
    let sizes: BTreeSet<(u32, u32)> = body
        .match_indices(";page:tx")
        .filter_map(|(at, m)| {
            let rest = &body[at + m.len()..];
            let (w, h) = rest.split_once('"')?.0.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .collect();
    let pages: String = sizes
        .iter()
        .map(|(w, h)| {
            let (wpt, hpt) = (*w as f32 / 100.0, *h as f32 / 100.0);
            format!("@page tx{w}x{h} {{ size: {wpt}pt {hpt}pt; margin: 0; }}\n")
        })
        .collect();
    format!(
        "<style>\n\
         .pdf-page.tx-page {{ position: relative; max-width: none; min-height: 0; padding: 0; border: 0; border-radius: 0; overflow: hidden; background: #fff; }}\n\
         .tx-page > .tx-bg {{ position: absolute; left: 0; top: 0; width: 100%; height: 100%; max-width: none; margin: 0; }}\n\
         .tx-t, .tx-c {{ position: absolute; margin: 0; }}\n\
         .tx-t {{ overflow-wrap: anywhere; hyphens: none; }}\n\
         .tx-t sub, .tx-t sup {{ font-size: 70%; line-height: 0; }}\n\
         {pages}</style>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry(width: f32, lines: u32) -> BlockGeometry {
        let rect = Rect::new(100.0, 91.0, 100.0 + width, 91.0 + 12.0 * lines as f32);
        BlockGeometry {
            rect,
            room: rect,
            first_baseline: 100.0,
            size: 10.0,
            line_height: 1.2,
            lines,
            align: Align::Left,
            style: TextStyle::default(),
        }
    }

    fn block(text: &str, geometry: BlockGeometry) -> TextBlock {
        TextBlock { id: 1, page: 1, text: "source".into(), translated: text.into(), geometry, cover: None }
    }

    fn page(blocks: Vec<TextBlock>) -> PageLayoutIR {
        PageLayoutIR { page: 1, width_pt: 595.28, height_pt: 841.89, blocks, figures: vec![] }
    }

    #[test]
    fn text_that_fits_keeps_its_size_and_baseline() {
        let f = fit("Ngắn", &geometry(200.0, 1));
        assert_eq!(f.scale, 1.0);
        let face = face(&TextStyle::default());
        let baseline = f.area.y0 + 10.0 * (face.ascent + (1.2 - face.ascent - face.descent) / 2.0);
        assert!((baseline - 100.0).abs() < 0.01);
    }

    #[test]
    fn longer_line_uses_free_space_before_it_shrinks() {
        let text = "Một dòng chữ dài hơn bản gốc";
        let mut g = geometry(60.0, 1);
        assert!(fit(text, &g).scale < 1.0);
        g.room.x1 = 400.0;
        let f = fit(text, &g);
        assert_eq!((f.scale, f.area.x0, f.area.x1), (1.0, 100.0, 400.0));
    }

    #[test]
    fn centred_text_grows_to_both_sides() {
        let mut g = geometry(40.0, 1);
        g.align = Align::Center;
        g.room = Rect::new(50.0, 91.0, 500.0, 103.0);
        let f = fit("Một tiêu đề dài", &g);
        assert_eq!((f.area.x0, f.area.x1), (50.0, 190.0));
    }

    #[test]
    fn paragraph_shrinks_until_it_fits_and_is_reported_when_too_small() {
        let g = geometry(200.0, 3);
        let sentence = "Đây là một câu tiếng Việt khá dài. ";
        let ok = fit(&sentence.repeat(3), &g);
        assert!(ok.scale > 0.9, "{ok:?}");
        let long = sentence.repeat(6);
        let f = fit(&long, &g);
        assert!(f.scale < TIGHT_SCALE && f.scale >= MIN_SCALE - 0.01, "{f:?}");
        assert!(is_tight(&long, &g) && !is_tight(&sentence.repeat(3), &g));
    }

    #[test]
    fn line_count_handles_words_wider_than_the_line() {
        assert_eq!(count_lines(&[], 0.3, 5.0), 1);
        assert_eq!(count_lines(&[2.0, 2.0, 2.0], 0.5, 5.0), 2);
        assert_eq!(count_lines(&[12.0], 0.5, 5.0), 3);
    }

    #[test]
    fn section_escapes_text_and_numbers_blocks_only_for_review() {
        let p = page(vec![block("a < b & <script>", geometry(200.0, 1)), block("Hai", geometry(200.0, 1))]);
        let html = page_section(&p, false);
        assert!(html.contains("a &lt; b &amp; &lt;script&gt;") && !html.contains("rv-n"));
        assert!(html.contains("src=\"pages/bg_1.png\""));
        assert_eq!(text_html("với x_i và my_var, a^T"), "với x<sub>i</sub> và my_var, a<sup>T</sup>");
        assert!(page_section(&p, true).contains("<span class=\"rv-n\">2</span>Hai"));
        assert_eq!(section_size(&html), Some((794, 1123)));
        assert_eq!(section_size("<section class=\"pdf-page\">"), None);
    }

    #[test]
    fn scanned_text_is_painted_over() {
        let mut p = page(vec![block("Chữ", geometry(200.0, 1))]);
        p.blocks[0].cover = Some([250, 250, 240]);
        let html = page_section(&p, true);
        assert!(html.contains("background:#fafaf0"));
    }

    #[test]
    fn scanned_text_that_comes_back_unchanged_leaves_the_picture_alone() {
        // A formula: the recognised text of a scan is often wrong, the picture is not.
        let mut p = page(vec![block("y(T) = f h(T-t)", geometry(200.0, 1))]);
        p.blocks[0].text = "y(T) = f h(T-t)".into();
        p.blocks[0].cover = Some([250, 250, 240]);
        let html = page_section(&p, true);
        assert!(!html.contains("tx-c") && !html.contains("h(T-t)"), "{html}");
        // The chat can still refer to it by number.
        assert!(html.contains(">1</span>"));
        assert!(!page_section(&p, false).contains("tx-t"));
    }

    #[test]
    fn styles_list_every_page_size_once_and_only_when_needed() {
        let a4 = page_section(&page(vec![]), false);
        let mut slide = page(vec![]);
        (slide.width_pt, slide.height_pt) = (960.0, 540.0);
        let css = styles_for(&format!("{a4}{a4}{}", page_section(&slide, false)));
        assert_eq!(css.matches("@page").count(), 2);
        assert!(css.contains("size: 595.28pt 841.89pt") && css.contains("size: 960pt 540pt"));
        assert!(styles_for("<section class=\"pdf-page\">").is_empty());
    }
}
