use std::path::{Path, PathBuf};
use tokio::process::Command;

use crate::error::{Result, TranslateError};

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

    let file_url = file_url(html_path)?;

    // The browser resolves relative paths against its own directory, not ours.
    let pdf_abs = std::path::absolute(pdf_out)?;
    let pdf_arg = format!("--print-to-pdf={}", pdf_abs.to_string_lossy());
    // A profile of our own: works while the user's browser is open and leaves their data alone.
    let profile = std::env::temp_dir().join("translate_x_export_profile");
    let profile_arg = format!("--user-data-dir={}", profile.display());
    let output = Command::new(&browser)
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

    if !output.status.success() || !pdf_out.exists() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(TranslateError::PdfExport(format!(
            "Edge/Chrome headless PDF export failed: {stderr}"
        )));
    }

    Ok(pdf_out.to_path_buf())
}
