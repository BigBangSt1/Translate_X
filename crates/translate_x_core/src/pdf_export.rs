use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pdfium_render::prelude::*;
use tokio::process::Command;

use crate::error::{Result, TranslateError};
use crate::pdf_engine::DefaultPdfEngine;

/// Finds Microsoft Edge or Google Chrome on Windows for headless HTML -> PDF printing.
pub fn find_chromium_browser() -> Option<PathBuf> {
    let candidates = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// A headless run of the browser at `browser`.
pub(crate) fn browser_command(browser: &Path) -> Command {
    let mut cmd = Command::new(browser);
    // Windows runs some programs started from Explorer with a compatibility setting. Edge then
    // restarts itself, and the process we wait for ends before the file is written.
    cmd.arg("--edge-skip-compat-layer-relaunch");
    cmd
}

/// Most page HTML the browser prints in one run. It needs roughly ten times as much memory.
const PRINT_PART_BYTES: usize = 100 * 1024 * 1024;

/// A document cut between its pages, so that it can be printed piece by piece.
pub(crate) struct PrintParts<'a> {
    pub head: &'a str,
    pub pages: Vec<&'a str>,
    pub tail: &'a str,
}

/// Cuts `html` into runs of whole pages of at most `max_bytes` each. A larger page stays alone.
pub(crate) fn print_parts(html: &str, max_bytes: usize) -> PrintParts<'_> {
    // Where each page section starts. Sections written by the LLM may hold other sections.
    let starts: Vec<usize> = html
        .match_indices("<section")
        .filter(|(at, _)| {
            let tag = &html[*at..];
            tag[..tag.find('>').unwrap_or(tag.len())].contains("pdf-page")
        })
        .map(|(at, _)| at)
        .collect();
    let Some(&first) = starts.first() else {
        return PrintParts { head: "", pages: vec![html], tail: "" };
    };
    let end = html.rfind("</body>").unwrap_or(html.len());
    let mut pages = Vec::new();
    let mut from = first;
    for (i, &start) in starts.iter().enumerate() {
        let next = starts.get(i + 1).copied().unwrap_or(end);
        if next - from > max_bytes && start > from {
            pages.push(&html[from..start]);
            from = start;
        }
    }
    pages.push(&html[from..end]);
    PrintParts { head: &html[..first], pages, tail: &html[end..] }
}

/// Browser profile for one export. A second browser on a profile in use exits at once without
/// writing anything, so two exports must not share one.
fn profile_dir() -> PathBuf {
    static EXPORTS: AtomicU32 = AtomicU32::new(0);
    let export = EXPORTS.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("translate_x_export_{}_{export}", std::process::id()))
}

/// What to tell the user when the browser ended with `code` without writing the PDF.
fn failure_message(code: Option<i32>, stderr: &str) -> String {
    // Chromium's own exit code for running out of memory. What it logs then is unrelated.
    if code == Some(0xE000_0008_u32 as i32) {
        return "Edge/Chrome hết bộ nhớ khi in PDF. Hãy đóng bớt chương trình hoặc xuất ít trang hơn."
            .to_string();
    }
    let code = code.map_or_else(|| "?".to_string(), |c| c.to_string());
    format!("Edge/Chrome headless PDF export failed (mã thoát {code}): {stderr}")
}

/// Writes the pages of the PDFs `parts`, in order, into one PDF.
fn join_pdfs(parts: &[PathBuf], out: &Path) -> Result<()> {
    let failed = |e: PdfiumError| TranslateError::PdfExport(format!("không ghép được PDF: {e}"));
    let pdfium = DefaultPdfEngine::bind_pdfium_public()?;
    let mut joined = pdfium.create_new_pdf().map_err(failed)?;
    for part in parts {
        let part = pdfium.load_pdf_from_file(part, None).map_err(failed)?;
        joined.pages_mut().append(&part).map_err(failed)?;
    }
    joined.save_to_file(out).map_err(failed)
}

/// `file:///` URL of an existing file. Characters with a meaning in URLs are escaped, so folders
/// such as `C# notes` or `100%` work too.
pub(crate) fn file_url(path: &Path) -> Result<String> {
    let abs = std::fs::canonicalize(path)?;
    let abs = abs.to_string_lossy();
    let clean = abs.strip_prefix(r"\\?\").unwrap_or(&abs);
    let escaped = clean
        .replace('\\', "/")
        .replace('%', "%25")
        .replace('#', "%23")
        .replace('?', "%3F");
    Ok(format!("file:///{}", escaped.trim_start_matches('/')))
}

/// Exports a self-contained HTML file to PDF using Edge/Chrome headless printing
/// so that each `.pdf-page` renders at its exact on-screen size.
pub async fn export_html_to_pdf(html_path: &Path, pdf_out: &Path) -> Result<PathBuf> {
    if !html_path.exists() {
        return Err(TranslateError::PdfExport(format!(
            "HTML file not found: {}",
            html_path.display()
        )));
    }
    let browser = find_chromium_browser().ok_or_else(|| {
        TranslateError::PdfExport(
            "Không tìm thấy Microsoft Edge hoặc Google Chrome trên Windows để xuất PDF.".to_string(),
        )
    })?;

    if let Some(parent) = pdf_out.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }

    // The browser resolves relative paths against its own directory, not ours.
    let pdf_abs = std::path::absolute(pdf_out)?;
    let html = tokio::fs::read_to_string(html_path).await?;
    let parts = print_parts(&html, PRINT_PART_BYTES);
    let profile = profile_dir();
    if parts.pages.len() == 1 {
        drop(html);
        let printed = print_to_pdf(&browser, &profile, html_path, &pdf_abs).await;
        let _ = tokio::fs::remove_dir_all(&profile).await;
        return printed.map(|()| pdf_out.to_path_buf());
    }

    // The browser runs out of memory on a whole book, so each part is printed on its own.
    let work = pdf_abs.with_extension("parts");
    tokio::fs::create_dir_all(&work).await?;
    let printed = async {
        let mut pdfs = Vec::new();
        for (i, pages) in parts.pages.iter().enumerate() {
            let part_html = work.join(format!("{i}.html"));
            let part_pdf = work.join(format!("{i}.pdf"));
            tokio::fs::write(&part_html, [parts.head, pages, parts.tail].concat()).await?;
            print_to_pdf(&browser, &profile, &part_html, &part_pdf).await?;
            tokio::fs::remove_file(&part_html).await?;
            pdfs.push(part_pdf);
        }
        let out = pdf_abs.clone();
        tokio::task::spawn_blocking(move || join_pdfs(&pdfs, &out))
            .await
            .map_err(|e| TranslateError::PdfExport(format!("Task join error: {e}")))?
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&work).await;
    let _ = tokio::fs::remove_dir_all(&profile).await;
    printed.map(|()| pdf_out.to_path_buf())
}

/// Prints one HTML file with the browser. `pdf_abs` is an absolute path.
async fn print_to_pdf(browser: &Path, profile: &Path, html_path: &Path, pdf_abs: &Path) -> Result<()> {
    let file_url = file_url(html_path)?;
    let pdf_arg = format!("--print-to-pdf={}", pdf_abs.to_string_lossy());
    // A profile of our own: works while the user's browser is open and leaves their data alone.
    let profile_arg = format!("--user-data-dir={}", profile.display());
    // Success is judged by the file, so one left by an earlier run must not be there.
    match tokio::fs::remove_file(pdf_abs).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let output = browser_command(browser)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-pdf-header-footer",
            "--no-first-run",
            &profile_arg,
            &pdf_arg,
            &file_url,
        ])
        .output()
        .await
        .map_err(|e| TranslateError::PdfExport(format!("Failed to launch browser: {e}")))?;

    if !output.status.success() || !pdf_abs.exists() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(TranslateError::PdfExport(failure_message(output.status.code(), &stderr)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(n: u32) -> String {
        format!("<section id=\"pdf-page-{n}\" class=\"pdf-page tx-page\">\n<section>nested</section>{n}\n</section>\n\n")
    }

    #[test]
    fn a_large_document_is_cut_between_pages() {
        let html = format!("<head></head>\n<body>\n{}{}{}</body>\n</html>\n", page(1), page(2), page(3));
        let parts = print_parts(&html, page(1).len() * 2);
        assert_eq!(parts.head, "<head></head>\n<body>\n");
        assert_eq!(parts.pages, [format!("{}{}", page(1), page(2)), page(3)]);
        assert_eq!(parts.tail, "</body>\n</html>\n");
        assert_eq!(print_parts(&html, html.len()).pages.len(), 1);
        assert_eq!(print_parts(&html, 1).pages.len(), 3);
    }

    #[test]
    fn each_export_gets_its_own_browser_profile() {
        assert_ne!(profile_dir(), profile_dir());
    }

    #[test]
    fn a_browser_out_of_memory_is_named() {
        let message = failure_message(Some(0xE000_0008_u32 as i32), "pipe noise");
        assert!(message.contains("hết bộ nhớ") && !message.contains("pipe noise"), "{message}");
        let other = failure_message(Some(21), "bad flag");
        assert!(other.contains("21") && other.contains("bad flag"), "{other}");
    }

    #[test]
    #[ignore = "needs the PDFium library; run it where pdfium is available"]
    fn parts_are_joined_in_order() {
        let dir = std::env::temp_dir().join(format!("tx_join_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Only one PDFium may be open at a time: a second one waits for the first to close.
        let pdfium = DefaultPdfEngine::bind_pdfium_public().unwrap();
        let make = |name: &str, widths: &[f32]| {
            let mut doc = pdfium.create_new_pdf().unwrap();
            for w in widths {
                let size = PdfPagePaperSize::Custom(PdfPoints::new(*w), PdfPoints::new(300.0));
                doc.pages_mut().create_page_at_end(size).unwrap();
            }
            let path = dir.join(name);
            doc.save_to_file(&path).unwrap();
            path
        };
        let parts = [make("a.pdf", &[100.0, 110.0]), make("b.pdf", &[120.0])];
        let out = dir.join("joined.pdf");
        drop(pdfium);
        join_pdfs(&parts, &out).unwrap();
        let pdfium = DefaultPdfEngine::bind_pdfium_public().unwrap();
        let joined = pdfium.load_pdf_from_file(&out, None).unwrap();
        let widths: Vec<f32> = joined.pages().iter().map(|p| p.width().value.round()).collect();
        assert_eq!(widths, [100.0, 110.0, 120.0]);
        drop(joined);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_browser_is_told_not_to_restart_itself() {
        let cmd = browser_command(Path::new("msedge"));
        assert!(cmd.as_std().get_args().any(|a| a == "--edge-skip-compat-layer-relaunch"));
    }
}
