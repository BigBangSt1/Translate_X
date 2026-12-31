//! One page as a web page: the original beside the translation, to be read in the user's browser.
//! It lives in the session directory and points at the pictures there, so nothing is exported.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::Result;
use crate::overlay;
use crate::preview::MARKER_STYLE;
use crate::review::{wrap_document, PageDecision, ReviewPage, ReviewSession};
use crate::review_ops::{ensure_background, ensure_original_image};

const VIEW_FILE: &str = "view.html";

/// Each page gets half of the window when it opens; the browser's own zoom works from there.
const VIEW_STYLE: &str = r#"<style>
body { margin: 0 !important; padding: 12px !important; max-width: none !important; background: #e5e7eb !important; }
.tx-view { display: flex; gap: 16px; align-items: flex-start; width: max-content; }
.tx-view h2 { margin: 0 0 8px; font: 600 15px 'Segoe UI', sans-serif; color: #111827; }
.tx-view .pdf-page { margin: 0 !important; box-shadow: 0 1px 4px rgba(0,0,0,0.25) !important; }
.tx-note { width: 420px; padding: 24px; background: #fff; font: 15px 'Segoe UI', sans-serif; color: #374151; }
</style>
"#;

/// Scales both columns once, so that zooming with Ctrl +/- afterwards enlarges them.
const FIT_SCRIPT: &str = r#"
const columns = [...document.querySelectorAll('.tx-view > div')];
const width = Number(document.querySelector('.tx-view section').dataset.w) || 780;
const zoom = (document.documentElement.clientWidth - 40) / columns.length / width;
for (const column of columns) column.lastElementChild.style.zoom = zoom;
"#;

/// Writes `view.html` for `page` into the session directory, rendering the pictures it needs.
pub async fn write_view(page: &ReviewPage, pdf_path: &Path, session_dir: &Path) -> Result<PathBuf> {
    let number = page.number();
    ensure_original_image(pdf_path, session_dir, number).await?;
    if page.exports_translation() && page.uses_background() {
        ensure_background(pdf_path, session_dir, number).await?;
    }
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    tokio::fs::create_dir_all(session_dir).await?;
    let path = session_dir.join(VIEW_FILE);
    tokio::fs::write(&path, view_html(page, &nonce.to_string())).await?;
    Ok(path)
}

fn view_html(page: &ReviewPage, nonce: &str) -> String {
    let number = page.number();
    let original = overlay::original_section(&page.source, &ReviewSession::original_image_rel(number));
    let translated = if page.exports_translation() {
        page.translated_section(true)
    } else if page.decision == PageDecision::KeepOriginal {
        "<p class=\"tx-note\">Trang này giữ nguyên gốc.</p>\n".to_string()
    } else {
        "<p class=\"tx-note\">Trang này chưa dịch.</p>\n".to_string()
    };
    let body = format!(
        "<main class=\"tx-view\">\n<div><h2>Bản gốc — trang {number}</h2><div>{original}</div></div>\n\
         <div><h2>Bản dịch</h2><div>{translated}</div></div>\n</main>\n\
         <script nonce=\"{nonce}\">{FIT_SCRIPT}</script>\n"
    );
    // A translation is written by a language model: nothing in it may run or call out.
    let policy = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data: file:; \
         style-src 'unsafe-inline' https://fonts.googleapis.com; \
         font-src https://fonts.gstatic.com https://cdn.jsdelivr.net/npm/mathjax@3.2.2/ data:; \
         script-src 'nonce-{nonce}' https://cdn.jsdelivr.net/npm/mathjax@3.2.2/;\">\n"
    );
    wrap_document(&format!("Trang {number} - goc va dich"), &body).replacen(
        "</head>",
        &format!("{policy}{MARKER_STYLE}{VIEW_STYLE}</head>"),
        1,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::background_rel;
    use crate::review::tests::{source_page, temp_dir, translated};
    use crate::review::PageDecision;

    fn translated_page() -> ReviewPage {
        let mut page = ReviewPage::new(source_page(2, &["Another model."]));
        page.content = translated(&[(1, "Mô hình khác.")]);
        page
    }

    #[test]
    fn original_and_numbered_translation_stand_side_by_side() {
        let html = view_html(&translated_page(), "n1");
        let original = html.find("src=\"pages/page_2.png\"").expect("original picture");
        let translation = html.find("Mô hình khác.").expect("translated text");
        assert!(original < translation, "the original comes first");
        assert!(html.contains(&format!("src=\"{}\"", background_rel(2))));
        assert!(html.contains("<span class=\"rv-n\">1</span>"), "paragraph number");
        // Only our own script may run, whatever a translation contains.
        assert!(html.contains("'nonce-n1'") && html.contains("<script nonce=\"n1\">"));
        assert!(!html.contains("'unsafe-inline' 'nonce") && html.contains("default-src 'none'"));
    }

    #[test]
    fn a_page_without_a_translation_says_so() {
        let mut page = ReviewPage::new(source_page(1, &["The model works."]));
        let html = view_html(&page, "n");
        assert!(html.contains("src=\"pages/page_1.png\"") && html.contains("Trang này chưa dịch"));
        assert!(!html.contains("<span class=\"rv-n"));
        page.content = translated(&[(1, "Mô hình chạy.")]);
        page.decision = PageDecision::KeepOriginal;
        let html = view_html(&page, "n");
        assert!(html.contains("giữ nguyên gốc") && !html.contains("Mô hình chạy."));
    }

    #[tokio::test]
    async fn the_view_is_written_beside_the_pictures() {
        let dir = temp_dir("web_view");
        std::fs::create_dir_all(dir.join("pages")).unwrap();
        for rel in ["pages/page_2.png".to_string(), background_rel(2)] {
            image::RgbImage::new(8, 8).save(dir.join(rel)).unwrap();
        }
        // The pictures exist, so the PDF is not needed.
        let path = write_view(&translated_page(), Path::new("missing.pdf"), &dir).await.unwrap();
        assert_eq!(path, dir.join("view.html"));
        assert!(std::fs::read_to_string(&path).unwrap().contains("Mô hình khác."));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
