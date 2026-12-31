//! Renders one page of translated HTML to a PNG with headless Edge/Chrome, so the review UI
//! shows the same HTML/CSS that ends up in the exported file.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::Mutex;

use crate::error::{Result, TranslateError};
use crate::overlay::section_size;
use crate::pdf_export::{browser_command, file_url, find_chromium_browser};
use crate::review::{content_hash, wrap_document};

/// CSS width of the page itself (see `prompts/theme_base.css`), without the canvas around it.
fn page_width(section_html: &str) -> u32 {
    if section_html.contains("pdf-page page-landscape") {
        1300
    } else if section_html.contains("pdf-page page-wide") {
        960
    } else {
        780
    }
}

/// Window sizes to try, with the device scale used for each: 2x keeps zoomed text sharp, very
/// large pages use 1x to stay within GPU limits.
fn attempts(section_html: &str) -> Vec<((u32, u32), u32)> {
    if let Some((w, h)) = section_size(section_html) {
        let scale = if w.max(h) > 2500 { 1 } else { 2 };
        return vec![((w, h + 40), scale)];
    }
    let w = page_width(section_html);
    vec![((w, 3600), 2), ((w, 15000), 1)]
}

const TIMEOUT: Duration = Duration::from_secs(40);
const SENTINEL: [u8; 3] = [255, 0, 255];

const PREVIEW_HEAD: &str = r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data: file:; style-src 'unsafe-inline' https://fonts.googleapis.com; font-src https://fonts.gstatic.com https://cdn.jsdelivr.net/npm/mathjax@3.2.2/ data:; script-src https://cdn.jsdelivr.net/npm/mathjax@3.2.2/;">
<style>
body { padding: 0 !important; background: #fff !important; }
.pdf-page { position: relative; margin: 0 !important; border: 0 !important; border-radius: 0 !important; box-shadow: none !important; }
#tx-end { height: 6px; background: #ff00ff; }
</style>
"#;

/// Look of the "đoạn N" numbers beside a translated page.
pub(crate) const MARKER_STYLE: &str = r#"<style>
.rv-n { white-space: nowrap; position: absolute; left: 12px; width: 26px; margin-top: 0.3em; text-align: center; text-indent: 0; font: 600 13px/18px 'Segoe UI', sans-serif; color: #1d4ed8; background: #dbeafe; border-radius: 9px; }
.tx-page .rv-n { left: auto; right: 100%; top: 0; width: auto; min-width: 14px; margin: 0 2px 0 0; padding: 0 2px; font: 600 12px/15px 'Segoe UI', sans-serif; opacity: 0.85; border-radius: 6px; }
.tx-page .rv-n.tx-tight { color: #9a3412; background: #fed7aa; }
</style>
"#;

/// Edge refuses to share a profile between instances, so previews run one at a time.
static BROWSER: Mutex<()> = Mutex::const_new(());

/// Returns the PNG of `section_html`, reusing a cached one if this exact content was rendered
/// before (which makes page switching and undo instant).
pub async fn render_section_preview(
    session_dir: &Path,
    page: u32,
    section_html: &str,
) -> Result<PathBuf> {
    let out_dir = session_dir.join("preview");
    let hash = content_hash(section_html.as_bytes());
    let png = out_dir.join(format!("page_{page}_{hash}.png"));
    if png.exists() {
        return Ok(png);
    }
    tokio::fs::create_dir_all(&out_dir).await?;

    let _guard = BROWSER.lock().await;
    // The HTML sits in the session directory so relative image paths resolve.
    let html_path = session_dir.join("preview.html");
    let html = wrap_document("preview", &format!("{section_html}<div id=\"tx-end\"></div>\n"))
        .replacen("</head>", &format!("{PREVIEW_HEAD}{MARKER_STYLE}</head>"), 1);
    tokio::fs::write(&html_path, &html).await?;

    let shot = out_dir.join("shot.png");
    for (size, scale) in attempts(section_html) {
        let _ = tokio::fs::remove_file(&shot).await;
        screenshot(&html_path, &shot, size, scale, html.contains("MathJax-script")).await?;
        let (shot, png) = (shot.clone(), png.clone());
        let done = tokio::task::spawn_blocking(move || crop_at_sentinel(&shot, &png))
            .await
            .map_err(|e| TranslateError::PdfExport(format!("Task join error: {e}")))??;
        if done {
            break;
        }
    }
    let _ = tokio::fs::remove_file(&shot).await;
    let _ = tokio::fs::remove_file(&html_path).await;
    if png.exists() {
        Ok(png)
    } else {
        Err(TranslateError::PdfExport(format!(
            "Trang {page} quá dài để xem trước. Bản dịch vẫn xuất bình thường."
        )))
    }
}

async fn screenshot(html: &Path, png: &Path, size: (u32, u32), scale: u32, has_math: bool) -> Result<()> {
    let browser = find_chromium_browser().ok_or_else(|| {
        TranslateError::PdfExport(
            "Cần Microsoft Edge hoặc Google Chrome để xem trước trang dịch.".to_string(),
        )
    })?;
    let profile = std::env::temp_dir().join("translate_x_preview_profile");
    // The browser resolves relative output paths against its own directory.
    let png_abs = std::path::absolute(png)?;
    let mut cmd = browser_command(&browser);
    cmd.args(["--headless=new", "--disable-gpu", "--hide-scrollbars", "--no-first-run"])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg(format!("--force-device-scale-factor={scale}"))
        .arg(format!("--window-size={},{}", size.0, size.1))
        .arg(format!("--screenshot={}", png_abs.display()))
        .kill_on_drop(true);
    if has_math {
        // Give MathJax time to load and typeset before the shot is taken.
        cmd.arg("--virtual-time-budget=10000");
    }
    cmd.arg(file_url(html)?);
    let output = tokio::time::timeout(TIMEOUT, cmd.output())
        .await
        .map_err(|_| TranslateError::PdfExport("Edge/Chrome không phản hồi khi xem trước.".to_string()))?
        .map_err(|e| TranslateError::PdfExport(format!("Không chạy được Edge/Chrome: {e}")))?;
    if !png.exists() {
        return Err(TranslateError::PdfExport(format!(
            "Edge/Chrome không tạo được ảnh xem trước: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Cuts the screenshot right above the end marker. `false` if the marker is not in the picture,
/// i.e. the page is taller than the window was.
fn crop_at_sentinel(shot: &Path, out: &Path) -> Result<bool> {
    let img = image::open(shot)?.into_rgb8();
    let x = img.width() / 2;
    let Some(end) = (0..img.height()).find(|&y| img.get_pixel(x, y).0 == SENTINEL) else {
        return Ok(false);
    };
    image::imageops::crop_imm(&img, 0, 0, img.width(), end.max(1))
        .to_image()
        .save(out)?;
    Ok(true)
}

/// Decodes an image to RGBA8 for display: `(width, height, pixels)`, shrunk to fit `max_side`.
pub fn load_rgba(path: &Path, max_side: u32) -> Result<(usize, usize, Vec<u8>)> {
    let mut img = image::open(path)?;
    if img.width().max(img.height()) > max_side {
        img = img.resize(max_side, max_side, image::imageops::FilterType::Triangle);
    }
    let rgba = img.into_rgba8();
    Ok((rgba.width() as usize, rgba.height() as usize, rgba.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::tests::temp_dir;

    #[test]
    fn crop_stops_at_marker_and_reports_when_page_is_cut_off() {
        let dir = temp_dir("crop");
        std::fs::create_dir_all(&dir).unwrap();
        let (shot, out) = (dir.join("shot.png"), dir.join("out.png"));
        let mut img = image::RgbImage::from_pixel(20, 100, image::Rgb([255, 255, 255]));
        img.save(&shot).unwrap();
        assert!(!crop_at_sentinel(&shot, &out).unwrap());
        assert!(!out.exists());

        for x in 0..20 {
            img.put_pixel(x, 60, image::Rgb(SENTINEL));
        }
        img.save(&shot).unwrap();
        assert!(crop_at_sentinel(&shot, &out).unwrap());
        assert_eq!(image::open(&out).unwrap().height(), 60);

        let (w, h, px) = load_rgba(&out, 30).unwrap();
        assert_eq!((w, h, px.len()), (10, 30, 1200));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
