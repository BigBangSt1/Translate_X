use std::collections::HashSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use image::imageops::FilterType;
use image::codecs::jpeg::JpegEncoder;
use image::ImageFormat;
use regex::Regex;

use crate::error::{Result, TranslateError};
use crate::models::{ChunkPlan, QaReport};

const MATHJAX_ALLOWED_URL: &str =
    "https://cdn.jsdelivr.net/npm/mathjax@3.2.2/es5/tex-mml-chtml.js";

const CSP_META: &str = r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline' https://fonts.googleapis.com; font-src https://fonts.gstatic.com data:; script-src 'unsafe-inline' https://cdn.jsdelivr.net/npm/mathjax@3.2.2/; connect-src 'none'; base-uri 'none'; form-action 'none';">"#;

// No `size` here: Chromium would let it win over the page sizes that `overlay` defines.
const PRINT_CSS: &str = r#"<style id="translate-x-print-css">
@media print {
    html, body { background: #ffffff !important; padding: 0 !important; margin: 0 !important; }
    .pdf-page {
        box-shadow: none !important;
        border: none !important;
        border-radius: 0 !important;
        margin: 0 auto !important;
        page-break-after: always;
        break-after: page;
    }
    .pdf-page:last-of-type { page-break-after: auto; break-after: auto; }
}
@page { margin: 0; }
</style>"#;

/// Class of the text layer written by `overlay`, whose content is always escaped.
pub(crate) const RESERVED_TEXT_CLASS: &str = r#"class="tx-t""#;

pub struct PackOptions {
    pub jpeg_quality: u8,
    pub max_image_width: u32,
    pub clean_work_dir: Option<PathBuf>,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            jpeg_quality: 95,
            max_image_width: 1400,
            clean_work_dir: None,
        }
    }
}

/// Converts an arbitrary title or filename stem into a clean ASCII slug (max `max_len` chars).
pub fn sanitize_ascii_slug(input: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut last_sep = true;
    for ch in input.chars() {
        let mapped = match ch {
            'a'..='z' | '0'..='9' => Some(ch),
            'A'..='Z' => Some(ch.to_ascii_lowercase()),
            'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ'
            | 'ấ' | 'ẩ' | 'ẫ' | 'ậ' | 'À' | 'Á' | 'Ả' | 'Ã' | 'Ạ' | 'Ă' | 'Ằ' | 'Ắ'
            | 'Ẳ' | 'Ẵ' | 'Ặ' | 'Â' | 'Ầ' | 'Ấ' | 'Ẩ' | 'Ẫ' | 'Ậ' => Some('a'),
            'đ' | 'Đ' => Some('d'),
            'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' | 'È' | 'É'
            | 'Ẻ' | 'Ẽ' | 'Ẹ' | 'Ê' | 'Ề' | 'Ế' | 'Ể' | 'Ễ' | 'Ệ' => Some('e'),
            'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' | 'Ì' | 'Í' | 'Ỉ' | 'Ĩ' | 'Ị' => Some('i'),
            'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ'
            | 'ớ' | 'ở' | 'ỡ' | 'ợ' | 'Ò' | 'Ó' | 'Ỏ' | 'Õ' | 'Ọ' | 'Ô' | 'Ồ' | 'Ố'
            | 'Ổ' | 'Ỗ' | 'Ộ' | 'Ơ' | 'Ờ' | 'Ớ' | 'Ở' | 'Ỡ' | 'Ợ' => Some('o'),
            'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' | 'Ù' | 'Ú'
            | 'Ủ' | 'Ũ' | 'Ụ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ử' | 'Ữ' | 'Ự' => Some('u'),
            'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' | 'Ỳ' | 'Ý' | 'Ỷ' | 'Ỹ' | 'Ỵ' => Some('y'),
            '_' | '-' | ' ' | '.' => {
                if !last_sep {
                    out.push('_');
                    last_sep = true;
                }
                None
            }
            _ => None,
        };
        if let Some(c) = mapped {
            out.push(c);
            last_sep = false;
        }
        if out.len() >= max_len {
            break;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "document".to_string()
    } else {
        trimmed
    }
}

/// Resolves output path collision by appending `_2`, `_3`, ...
pub fn resolve_non_colliding_path(desired: &Path) -> PathBuf {
    if !desired.exists() {
        return desired.to_path_buf();
    }
    let parent = desired.parent().unwrap_or_else(|| Path::new("."));
    let stem = desired
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let ext = desired
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("html");
    for n in 2..10_000 {
        let cand = parent.join(format!("{stem}_{n}.{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    desired.to_path_buf()
}

/// Assembles `theme_head.html` + all chunk `chunk_XX_sections.html` files into a single draft HTML,
/// hoisting scoped `<style>` blocks into `<head>` and guarding against severe word drop (> 60%).
pub fn assemble_chunks(
    base_dir: &Path,
    head_path: &Path,
    plan: &ChunkPlan,
    draft_out: &Path,
) -> Result<()> {
    let mut head = std::fs::read_to_string(head_path)?;
    let style_re = Regex::new(r"(?is)<style[^>]*>.*?</style>")?;
    let section_re = Regex::new(r#"(?is)<section[^>]*id\s*=\s*["']pdf-page-(\d+)["']"#)?;

    let mut hoisted_styles = Vec::new();
    let mut body_sections = Vec::new();
    let mut seen_pages = HashSet::new();

    for chunk in &plan.chunks {
        let html_path = base_dir.join(&chunk.html_file);
        if !html_path.exists() {
            return Err(TranslateError::ChunkValidation(format!(
                "Missing chunk HTML file: {}",
                html_path.display()
            )));
        }
        let mut raw = std::fs::read_to_string(&html_path)?;

        // Check severe content drop (> 60% fewer words than chunk Markdown)
        let md_path = base_dir.join(&chunk.md_file);
        if md_path.exists() {
            let md_text = std::fs::read_to_string(&md_path)?;
            let md_words = md_text.split_whitespace().count();
            let html_text = Regex::new(r"(?s)<[^>]+>")?.replace_all(&raw, " ");
            let html_words = html_text.split_whitespace().count();
            if md_words >= 40 && (html_words as f64) < (md_words as f64 * 0.4) {
                return Err(TranslateError::ChunkValidation(format!(
                    "Severe content drop in {}: Markdown has {md_words} words, HTML has only {html_words} words.",
                    chunk.id
                )));
            }
        }

        for m in style_re.find_iter(&raw) {
            hoisted_styles.push(m.as_str().to_string());
        }
        raw = style_re.replace_all(&raw, "").replace(RESERVED_TEXT_CLASS, "");

        for cap in section_re.captures_iter(&raw) {
            if let Ok(p) = cap[1].parse::<u32>() {
                seen_pages.insert(p);
            }
        }
        body_sections.push(raw.trim().to_string());
    }

    let missing: Vec<u32> = (1..=plan.total_pages)
        .filter(|p| !seen_pages.contains(p))
        .collect();
    if !missing.is_empty() {
        return Err(TranslateError::ChunkValidation(format!(
            "Assembled HTML is missing page(s): {missing:?}"
        )));
    }

    if !hoisted_styles.is_empty() {
        let joined = hoisted_styles.join("\n");
        if let Some(idx) = head.to_lowercase().rfind("</head>") {
            head.insert_str(idx, &format!("\n{joined}\n"));
        }
    }

    let assembled = format!(
        "{head}\n<body>\n{}\n</body>\n</html>\n",
        body_sections.join("\n\n")
    );
    if let Some(parent) = draft_out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(draft_out, assembled)?;
    Ok(())
}

/// Embeds local images as optimized Base64 data URIs, runs all 9 Auto-QA checks,
/// injects CSP + print CSS, writes the output HTML, and optionally cleans `work/`.
pub fn pack_and_qa(draft_html: &Path, out_html: &Path, opts: &PackOptions) -> Result<QaReport> {
    let base_dir = draft_html.parent().unwrap_or_else(|| Path::new("."));
    let mut html = std::fs::read_to_string(draft_html)?;

    // 1. Embed local images as Base64
    let (embedded_html, embedded_count, saved_bytes) =
        embed_images_base64(&html, base_dir, opts.jpeg_quality, opts.max_image_width)?;
    html = embedded_html;

    // 2. Run 9 Auto-QA gates
    let mut report = run_auto_qa(&html, embedded_count, saved_bytes)?;
    if !report.passed {
        return Err(TranslateError::QaFailed(
            report.issues.len(),
            report.issues.join("\n"),
        ));
    }

    // 3. Inject CSP + Print CSS into <head>
    if !html.to_lowercase().contains("content-security-policy") {
        if let Some(idx) = html.to_lowercase().find("</head>") {
            html.insert_str(idx, &format!("\n    {CSP_META}\n    {PRINT_CSS}\n"));
        }
    }

    // 4. Resolve collision and write output HTML
    if let Some(parent) = out_html.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let final_path = resolve_non_colliding_path(out_html);
    std::fs::write(&final_path, &html)?;
    report.output_html = Some(final_path.clone());

    // 5. Clean temp work directory ONLY after QA pass and successful write
    if let Some(work_dir) = &opts.clean_work_dir {
        if work_dir.exists()
            && work_dir.file_name().and_then(|s| s.to_str()) == Some("work")
            && !final_path.starts_with(work_dir)
        {
            let _ = std::fs::remove_dir_all(work_dir);
        }
    }

    Ok(report)
}

fn embed_images_base64(
    html: &str,
    base_dir: &Path,
    jpeg_quality: u8,
    max_width: u32,
) -> Result<(String, usize, usize)> {
    let src_re = Regex::new(r#"(?i)(<img\b[^>]*?\bsrc\s*=\s*["'])([^"']+)(["'])"#)?;
    let mut embedded_count = 0usize;
    let mut saved_bytes = 0usize;
    let mut out = String::with_capacity(html.len());
    let mut last_end = 0usize;

    for cap in src_re.captures_iter(html) {
        let m = cap.get(0).unwrap();
        out.push_str(&html[last_end..m.start()]);
        last_end = m.end();

        let prefix = &cap[1];
        let src = cap[2].trim();
        let suffix = &cap[3];

        if src.starts_with("data:image/") {
            embedded_count += 1;
            out.push_str(m.as_str());
            continue;
        }
        if src.starts_with("http://") || src.starts_with("https://") {
            out.push_str(m.as_str());
            continue;
        }

        let img_path = base_dir.join(src);
        if img_path.exists() {
            let raw_bytes = std::fs::read(&img_path)?;
            // A page background carries the whole page, so it needs more pixels than a figure.
            let limit = if max_width > 0 && prefix.contains("tx-bg") { max_width.max(2000) } else { max_width };
            let (final_bytes, mime) = optimize_image_bytes(&raw_bytes, &img_path, jpeg_quality, limit);
            if raw_bytes.len() > final_bytes.len() {
                saved_bytes += raw_bytes.len() - final_bytes.len();
            }
            let b64 = BASE64.encode(&final_bytes);
            out.push_str(prefix);
            out.push_str(&format!("data:{mime};base64,{b64}"));
            out.push_str(suffix);
            embedded_count += 1;
        } else {
            out.push_str(m.as_str());
        }
    }
    out.push_str(&html[last_end..]);

    Ok((out, embedded_count, saved_bytes))
}

fn optimize_image_bytes(
    raw: &[u8],
    path: &Path,
    jpeg_quality: u8,
    max_width: u32,
) -> (Vec<u8>, &'static str) {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("png")
        .to_lowercase();
    let default_mime = if ext == "jpg" || ext == "jpeg" {
        "image/jpeg"
    } else {
        "image/png"
    };

    let Ok(mut img) = image::load_from_memory(raw) else {
        return (raw.to_vec(), default_mime);
    };

    let resized = if max_width > 0 && img.width() > max_width {
        let new_h = ((img.height() as f64) * (max_width as f64 / img.width() as f64)).round() as u32;
        img = img.resize_exact(max_width, new_h.max(1), FilterType::Lanczos3);
        true
    } else {
        false
    };

    let has_alpha = img.color().has_alpha();
    if !has_alpha {
        let mut buf = Cursor::new(Vec::new());
        let rgb = img.to_rgb8();
        let mut enc = JpegEncoder::new_with_quality(&mut buf, jpeg_quality.clamp(1, 100));
        if enc.encode_image(&rgb).is_ok() {
            let jpg_bytes = buf.into_inner();
            if resized || jpg_bytes.len() <= (raw.len() * 85 / 100) {
                return (jpg_bytes, "image/jpeg");
            }
        }
    }

    if resized {
        let mut buf = Cursor::new(Vec::new());
        if img.write_to(&mut buf, ImageFormat::Png).is_ok() {
            return (buf.into_inner(), "image/png");
        }
    }

    (raw.to_vec(), default_mime)
}

/// Runs all 9 Auto-QA checks defined in `doc/03_LUKA_LOOP_RULES.md`.
pub fn run_auto_qa(html: &str, embedded_images: usize, saved_bytes: usize) -> Result<QaReport> {
    let mut issues = Vec::new();
    let lower = html.to_lowercase();

    // Check 1: <head> and <body>
    if !lower.contains("<head") || !lower.contains("</head>") {
        issues.push("QA#1: Thiếu thẻ <head>...</head>.".to_string());
    }
    if !lower.contains("<body") || !lower.contains("</body>") {
        issues.push("QA#1: Thiếu thẻ <body>...</body>.".to_string());
    }

    // Check 2: All <img> must be Base64 data URIs and have alt="..."
    let img_re = Regex::new(r"(?is)<img\b([^>]*)>")?;
    let src_attr_re = Regex::new(r#"(?is)\bsrc\s*=\s*["']([^"']*)["']"#)?;
    let alt_attr_re = Regex::new(r#"(?is)\balt\s*=\s*["']([^"']*)["']"#)?;
    for cap in img_re.captures_iter(html) {
        let attrs = &cap[1];
        match src_attr_re.captures(attrs) {
            Some(sc) => {
                let src = sc[1].trim();
                if !src.starts_with("data:image/") {
                    issues.push(format!("QA#2: Ảnh chưa nhúng Base64: `{src}`"));
                }
            }
            None => issues.push("QA#2: Thẻ <img> thiếu thuộc tính src.".to_string()),
        }
        if alt_attr_re.captures(attrs).is_none() {
            issues.push("QA#2: Phát hiện thẻ <img> thiếu thuộc tính alt tiếng Việt.".to_string());
        }
    }

    // Check 3: Count tables (wrapper optional)
    let tables = Regex::new(r"(?i)<table\b")?.find_iter(html).count();

    // Strip code/pre/textarea/script/style/comments for LaTeX & tag checks
    let strip_non_prose = Regex::new(
        r"(?is)<script\b[^>]*>.*?</script>|<style\b[^>]*>.*?</style>|<pre\b[^>]*>.*?</pre>|<code\b[^>]*>.*?</code>|<textarea\b[^>]*>.*?</textarea>|<!--.*?-->",
    )?;
    let prose_only = strip_non_prose.replace_all(html, " ");

    // Check 4: MathJax 3.2.2 if LaTeX exists
    let has_latex = prose_only.contains("\\(") || prose_only.contains("\\[");
    if has_latex && !html.contains(MATHJAX_ALLOWED_URL) {
        issues.push(format!(
            "QA#4: Có công thức LaTeX nhưng thiếu MathJax đúng phiên bản: {MATHJAX_ALLOWED_URL}"
        ));
    }

    // Check 5: Broken internal anchors href="#..."
    let id_re = Regex::new(r#"(?is)\bid\s*=\s*["']([^"']+)["']"#)?;
    let href_re = Regex::new(r#"(?is)\bhref\s*=\s*["']#([^"']+)["']"#)?;
    let ids: HashSet<String> = id_re
        .captures_iter(html)
        .map(|c| c[1].to_string())
        .collect();
    let mut broken_anchors = 0usize;
    for cap in href_re.captures_iter(html) {
        let target = &cap[1];
        if !target.is_empty() && !ids.contains(target) {
            broken_anchors += 1;
            issues.push(format!("QA#5: Liên kết nội bộ bị gãy: `#{target}`"));
        }
    }

    // Check 6: HTML/DOM safety & forbidden tags/macros
    for bad_tag in [
        "<iframe",
        "<object",
        "<embed",
        "<applet",
        "<base",
        "<form",
        "<foreignobject",
        "<noscript",
    ] {
        if lower.contains(bad_tag) {
            issues.push(format!("QA#6: Phát hiện thẻ HTML không an toàn: `{bad_tag}>`"));
        }
    }
    let script_re = Regex::new(r"(?is)<script\b([^>]*)>(.*?)</script>")?;
    for cap in script_re.captures_iter(html) {
        let attrs = &cap[1];
        let body = cap[2].trim();
        let is_mathjax = attrs.contains(MATHJAX_ALLOWED_URL) && body.is_empty();
        if !is_mathjax {
            issues.push("QA#6: Cấm thẻ <script> ngoài MathJax 3.2.2 CDN.".to_string());
        }
    }
    // Our own text layer is escaped plain text, where "only = 5" is not an attribute. Sections
    // written by an LLM may not use its class (see `RESERVED_TEXT_CLASS`).
    let own_text = Regex::new(&format!(r#"(<div {RESERVED_TEXT_CLASS} style="[^"<>]*">)[^<]*</div>"#))?;
    if Regex::new(r"(?i)\son[a-z]+\s*=")?.is_match(&own_text.replace_all(html, "$1</div>")) {
        issues.push("QA#6: Phát hiện thuộc tính sự kiện on* không an toàn.".to_string());
    }
    if has_latex {
        for bad_macro in [
            "\\newcommand",
            "\\renewcommand",
            "\\def\\",
            "\\newenvironment",
            "\\mmlToken",
            "\\bbox",
            "\\require",
        ] {
            if prose_only.contains(bad_macro) {
                issues.push(format!(
                    "QA#6: Phát hiện lệnh LaTeX bị cấm: `{bad_macro}`"
                ));
            }
        }
    }

    // Check 7: Leftover intermediate tags
    let mut leftover_tags = Vec::new();
    let comment_tag_re =
        Regex::new(r"(?i)<!--\s*(/?p:\d+|cont|LUKA-CONTINUE)\s*-->|&lt;!--\s*(/?p:\d+|cont)")?;
    if comment_tag_re.is_match(html) {
        leftover_tags.push("<!-- p:N / cont -->".to_string());
        issues.push("QA#7: Còn sót thẻ comment trung gian (<!-- p:N --> hoặc <!-- cont -->).".to_string());
    }
    let bracket_tag_re = Regex::new(
        r"\[(?:/?(?:HEADER|FOOTER|FIG-LABELS|DIAGRAM-A|CALLOUT|FN|FIG)|FIG:[^\]]*|TBL-IMG:[^\]]*)\]",
    )?;
    for m in bracket_tag_re.find_iter(&prose_only) {
        let tag = m.as_str().to_string();
        if !leftover_tags.contains(&tag) {
            leftover_tags.push(tag.clone());
        }
        issues.push(format!("QA#7: Còn sót thẻ trung gian thô: `{tag}`"));
    }

    // Check 8: No `.col-grid` without any media/table inside
    let col_grid_re = Regex::new(r#"(?is)class\s*=\s*["'][^"']*\bcol-grid\b[^"']*["'][^>]*>(.*?)</div>"#)?;
    for cap in col_grid_re.captures_iter(html) {
        let inner = cap[1].to_lowercase();
        let has_media = inner.contains("<img")
            || inner.contains("<svg")
            || inner.contains("<table")
            || inner.contains("<figure");
        if !has_media {
            issues.push("QA#8: Phát hiện khối .col-grid chỉ chứa chữ (hãy đổi sang .multi-column-flow).".to_string());
        }
    }

    // Check 9: Inter font, html 18px, and section.pdf-page structure
    if !lower.contains("font-size: 18px") && !lower.contains("font-size:18px") {
        issues.push("QA#9: Thiếu khai báo gốc `html { font-size: 18px; }`.".to_string());
    }
    if !lower.contains("'inter'") && !lower.contains("\"inter\"") {
        issues.push("QA#9: Thiếu font chính `'Inter'`.".to_string());
    }
    if !Regex::new(r#"(?is)<section[^>]*class\s*=\s*["'][^"']*\bpdf-page\b"#)?.is_match(html) {
        issues.push("QA#9: Không tìm thấy khung trang `<section class=\"pdf-page\">`.".to_string());
    }

    Ok(QaReport {
        passed: issues.is_empty(),
        embedded_images,
        tables,
        has_latex,
        broken_anchors,
        leftover_tags,
        issues,
        saved_bytes,
        output_html: None,
        output_pdf: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_slug_vietnamese() {
        assert_eq!(
            sanitize_ascii_slug("Điều khiển dự báo Pin Lithium-Ion!", 40),
            "dieu_khien_du_bao_pin_lithium_ion"
        );
    }

    #[test]
    fn qa_passes_valid_html() {
        let html = r#"<!DOCTYPE html>
<html lang="vi">
<head>
<meta charset="UTF-8">
<title>Test</title>
<style>
html { font-size: 18px; }
:root { --font-sans: 'Inter', sans-serif; }
body { font-family: var(--font-sans); }
</style>
</head>
<body>
<section id="pdf-page-1" class="pdf-page" data-page="1">
<h1>Xin chào</h1>
<p>Nội dung dịch sát nghĩa.</p>
</section>
</body>
</html>"#;
        let report = run_auto_qa(html, 0, 0).unwrap();
        assert!(report.passed, "Issues: {:?}", report.issues);
    }

    #[test]
    fn event_attributes_are_caught_but_translated_prose_is_not() {
        let page = |inner: &str| {
            format!(
                "<html><head><style>html {{ font-size: 18px; }} body {{ font-family: 'Inter'; }}</style></head>\
                 <body><section id=\"pdf-page-1\" class=\"pdf-page\">{inner}</section></body></html>"
            )
        };
        let issues = |inner: &str| run_auto_qa(&page(inner), 0, 0).unwrap().issues;
        assert!(issues(r#"<div class="tx-t" style="left:1pt">rate only = 5</div>"#).is_empty());
        assert!(!issues(r#"<p onclick="x()">a</p>"#).is_empty());
        assert!(!issues(r#"<div class="tx-t" style="left:1pt"><b onclick="x()">a</b></div>"#).is_empty());
        assert!(!issues(r#"<div class="tx-t" onclick="x()">a</div>"#).is_empty());
    }

    #[test]
    fn qa_catches_leftover_tags_and_missing_mathjax() {
        let html = r#"<html><head><style>html { font-size: 18px; } body { font-family: 'Inter'; }</style></head>
<body><section id="pdf-page-1" class="pdf-page">
[HEADER] Test [/HEADER]
<!-- cont -->
\( x < y \)
</section></body></html>"#;
        let report = run_auto_qa(html, 0, 0).unwrap();
        assert!(!report.passed);
        assert!(report.has_latex);
        assert!(!report.leftover_tags.is_empty());
    }
}
