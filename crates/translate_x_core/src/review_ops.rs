//! Operations behind the review screen. Each takes a snapshot of the page(s) it works on and
//! returns the result; the caller applies it to the `ReviewSession`.

use std::path::{Path, PathBuf};

use crate::config::{AppConfig, LayoutMode};
use crate::error::{Result, TranslateError};
use crate::html_packer::{pack_and_qa, PackOptions};
use crate::layout_ir::{
    build_batch_translation_prompt, extract_layout_ir, parse_batch_translation_reply,
    render_backgrounds, translation_batches, TransBatchItem,
};
use crate::llm_client::{ImageInput, LlmClient};
use crate::models::{QaReport, MAX_PAGES_LIMIT};
use crate::overlay::background_rel;
use crate::pdf_engine::{DefaultPdfEngine, PdfEngine};
use crate::pdf_export::export_html_to_pdf;
use crate::prompts::{layout_system_prompt, translation_system_prompt};
use crate::review::{content_hash, document_slug, ChatEntry, PageContent, ReviewPage, ReviewSession};
use crate::review_chat::{
    chat_system_prompt, chat_user_prompt, extract_page_section, parse_chat_reply, ChatOutcome,
};

const ORIGINAL_SCALE: f32 = 2.0;

/// Opens a PDF for review, resuming the saved session of the same document if there is one.
/// Blocking (PDFium + disk); costs no tokens.
pub fn open_session(pdf_path: &Path, output_dir: &Path) -> Result<ReviewSession> {
    let bytes = std::fs::read(pdf_path)
        .map_err(|_| TranslateError::PdfNotFound(pdf_path.to_path_buf()))?;
    let hash = content_hash(&bytes);
    drop(bytes);
    let pdf_path = std::path::absolute(pdf_path)?;
    let output_dir = std::path::absolute(output_dir)?;

    let (dir, existing, older) = ReviewSession::find_or_reserve(&output_dir, &pdf_path, &hash);
    if let Some(session) = existing {
        return Ok(session);
    }
    let count = DefaultPdfEngine::page_count(&pdf_path)?;
    if count > MAX_PAGES_LIMIT {
        return Err(TranslateError::SafetyLimit(format!(
            "PDF có {count} trang, vượt giới hạn {MAX_PAGES_LIMIT} trang. Hãy tách theo chương trước."
        )));
    }
    let ir = extract_layout_ir(&pdf_path, &dir.join("assets"))?;
    let mut session = ReviewSession::new(pdf_path, hash, dir, ir);
    if let Some(older) = older {
        session.adopt(older);
    }
    session.save()?;
    Ok(session)
}

/// Renders the original page unless it was rendered before.
pub async fn ensure_original_image(pdf_path: &Path, session_dir: &Path, page: u32) -> Result<PathBuf> {
    let path = session_dir.join(ReviewSession::original_image_rel(page));
    if path.exists() {
        return Ok(path);
    }
    let pages_dir = session_dir.join("pages");
    DefaultPdfEngine::new()
        .render_pages(pdf_path, &pages_dir, &[page], ORIGINAL_SCALE)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| TranslateError::PdfEngine(format!("Không tìm thấy trang {page} trong PDF.")))
}

/// Renders the background a translated page is drawn on, unless it was rendered before.
pub async fn ensure_background(pdf_path: &Path, session_dir: &Path, page: u32) -> Result<()> {
    if session_dir.join(background_rel(page)).exists() {
        return Ok(());
    }
    let (pdf, dir) = (pdf_path.to_path_buf(), session_dir.to_path_buf());
    tokio::task::spawn_blocking(move || render_backgrounds(&pdf, &dir, &[page]))
        .await
        .map_err(|e| TranslateError::PdfEngine(format!("Task join error: {e}")))?
}

#[derive(Debug, Clone, PartialEq)]
pub struct TranslatedPage {
    pub content: PageContent,
    /// Blocks the LLM left out even after a second attempt; they keep the source text.
    pub missing_blocks: Vec<u32>,
}

/// Translates one page from scratch with the configured layout mode.
pub async fn translate_page(
    cfg: &AppConfig,
    page: &ReviewPage,
    glossary_md: &str,
    pdf_path: &Path,
    session_dir: &Path,
) -> Result<TranslatedPage> {
    cfg.validate()?;
    let llm = LlmClient::new(cfg.clone())?;
    match cfg.layout_mode {
        LayoutMode::TokenSaver => translate_blocks(&llm, page, glossary_md).await,
        LayoutMode::VisionLukaLoop => {
            let png = ensure_original_image(pdf_path, session_dir, page.number()).await?;
            translate_vision(&llm, page, glossary_md, ImageInput::from_file(&png)?).await
        }
    }
}

async fn translate_blocks(
    llm: &LlmClient,
    page: &ReviewPage,
    glossary_md: &str,
) -> Result<TranslatedPage> {
    if page.source.blocks.is_empty() {
        return Err(TranslateError::PdfEngine(format!(
            "Trang {} không có lớp chữ (có thể là trang scan hoặc chỉ có hình). \
            Hãy chọn \"Giữ nguyên gốc\" hoặc chuyển sang chế độ Vision.",
            page.number()
        )));
    }
    let mut content = PageContent {
        keep_blocks: page.content.keep_blocks.clone(),
        ..Default::default()
    };
    let mut todo: Vec<TransBatchItem> = page
        .source
        .blocks
        .iter()
        .enumerate()
        .map(|(i, b)| TransBatchItem {
            id: i as u32 + 1,
            text: b.text.clone(),
        })
        .filter(|item| !content.keep_blocks.contains(&item.id))
        .collect();

    // The second round only asks for blocks the first one left out.
    for _ in 0..2 {
        for batch in translation_batches(&todo) {
            let raw = llm
                .generate(
                    "Bạn là chuyên gia dịch thuật Anh–Việt học thuật. Chỉ trả về JSON mảng hợp lệ.",
                    &build_batch_translation_prompt(batch, glossary_md),
                    &[],
                )
                .await?;
            for reply in parse_batch_translation_reply(&raw)? {
                let vi = reply.vi.trim();
                if !vi.is_empty() && batch.iter().any(|item| item.id == reply.id) {
                    content.translations.insert(reply.id, vi.to_string());
                }
            }
        }
        todo.retain(|item| !content.translations.contains_key(&item.id));
        if todo.is_empty() {
            break;
        }
    }
    if content.translations.is_empty() && !todo.is_empty() {
        return Err(TranslateError::LlmApi(format!(
            "LLM không trả về bản dịch nào cho trang {}.",
            page.number()
        )));
    }
    let missing_blocks: Vec<u32> = todo.iter().map(|item| item.id).collect();
    // Storing the source text also marks a page whose blocks are all kept as translated.
    for (i, block) in page.source.blocks.iter().enumerate() {
        content
            .translations
            .entry(i as u32 + 1)
            .or_insert_with(|| block.text.clone());
    }
    Ok(TranslatedPage {
        content,
        missing_blocks,
    })
}

async fn translate_vision(
    llm: &LlmClient,
    page: &ReviewPage,
    glossary_md: &str,
    image: ImageInput,
) -> Result<TranslatedPage> {
    let n = page.number();
    let figures = serde_json::to_string_pretty(&page.source.figures)?;
    let images = [image];
    let markdown = llm
        .generate(
            &translation_system_prompt(),
            &format!(
                "Hãy dịch chính xác 100% trang {n} sang tiếng Việt theo đúng si_translation.md.\n\
                Bảng thuật ngữ hiện tại (bám sát, không đổi nghĩa):\n{glossary_md}\n\n\
                Danh sách hình đã tách trong trang:\n{figures}"
            ),
            &images,
        )
        .await?;
    let raw = llm
        .generate(
            &layout_system_prompt(),
            &format!(
                "Hãy đối chiếu trực tiếp ảnh trang gốc {n} và chuyển bản dịch Markdown dưới đây \
                thành đúng một khối <section id=\"pdf-page-{n}\" class=\"pdf-page\" data-page=\"{n}\">...</section>.\n\
                BẮT BUỘC: \n\
                - Đường dẫn ảnh dùng src=\"assets/<ten_file>.png\" (KHÔNG viết work/assets/...).\n\
                - Xóa sạch mọi thẻ trung gian ([HEADER], [FOOTER], [FIG:], [FIG-LABELS], [DIAGRAM-A], [CALLOUT], [FN], <!-- cont -->).\n\
                - Dải chỉ có chữ dùng .multi-column-flow; dải có hình/bảng dùng .col-grid.\n\n\
                === BẢN DỊCH MARKDOWN ===\n{markdown}"
            ),
            &images,
        )
        .await?;
    Ok(TranslatedPage {
        content: PageContent {
            vision_html: Some(extract_page_section(&raw, n)?),
            ..Default::default()
        },
        missing_blocks: Vec::new(),
    })
}

/// Sends one chat request about one page (or, with `page = None`, about no page in particular).
/// `page_image` is only worth passing for Vision models.
pub async fn run_chat(
    cfg: &AppConfig,
    page: Option<&ReviewPage>,
    glossary_md: &str,
    history: &[ChatEntry],
    request: &str,
    page_image: Option<&Path>,
) -> Result<ChatOutcome> {
    cfg.validate()?;
    let images = match page_image {
        Some(path) => vec![ImageInput::from_file(path)?],
        None => Vec::new(),
    };
    let raw = LlmClient::new(cfg.clone())?
        .generate(
            &chat_system_prompt(page),
            &chat_user_prompt(page, glossary_md, history, request),
            &images,
        )
        .await?;
    parse_chat_reply(page, &raw)
}

/// Writes the reviewed document to `output_dir` as HTML (and PDF if configured) without calling
/// the LLM. An existing export is never overwritten.
pub async fn export_session(
    cfg: &AppConfig,
    session: &ReviewSession,
    output_dir: &Path,
) -> Result<QaReport> {
    for page in &session.pages {
        let n = page.number();
        if !page.exports_translation() {
            ensure_original_image(&session.pdf_path, &session.dir, n).await?;
        } else if page.uses_background() {
            ensure_background(&session.pdf_path, &session.dir, n).await?;
        }
    }
    let output_dir = std::path::absolute(output_dir)?;
    let slug = document_slug(&session.pdf_path);
    let draft = session.dir.join("draft.html");
    tokio::fs::write(&draft, session.document_html(&slug)).await?;

    let out_html = output_dir.join(format!("{slug}_layout_vi.html"));
    let opts = PackOptions {
        jpeg_quality: cfg.jpeg_quality,
        max_image_width: cfg.max_image_width,
        clean_work_dir: None,
    };
    let draft_owned = draft.clone();
    let mut report = tokio::task::spawn_blocking(move || pack_and_qa(&draft_owned, &out_html, &opts))
        .await
        .map_err(|e| TranslateError::PdfEngine(format!("Task join error: {e}")))??;
    let _ = tokio::fs::remove_file(&draft).await;

    if cfg.export_pdf {
        if let Some(html) = &report.output_html {
            report.output_pdf = Some(export_html_to_pdf(html, &html.with_extension("pdf")).await?);
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use crate::config::LlmProvider;
    use crate::review::tests::{session, source_page, temp_dir, translated};
    use crate::review::PageDecision;

    /// OpenAI-compatible server answering each request with the next canned reply.
    /// Returns its config and the request bodies it received.
    fn mock_llm(replies: &[&str]) -> (AppConfig, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let replies: Vec<String> = replies.iter().map(|r| r.to_string()).collect();
        std::thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = stream.read(&mut buf).unwrap();
                    data.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&data).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(|v| v.trim().parse().unwrap()))
                            .unwrap_or(0);
                        if body.len() >= len {
                            log.lock().unwrap().push(body.to_string());
                            break;
                        }
                    }
                }
                let body = serde_json::json!({"choices": [{"message": {"content": reply}}]}).to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let cfg = AppConfig {
            provider: LlmProvider::OpenAiCompatible,
            base_url: format!("http://127.0.0.1:{port}"),
            model: "mock".into(),
            max_retries: 0,
            export_pdf: false,
            ..Default::default()
        };
        (cfg, seen)
    }

    /// Stands in for PDFium, which the tests do not need.
    fn fake_backgrounds(s: &ReviewSession) {
        std::fs::create_dir_all(s.dir.join("pages")).unwrap();
        for page in &s.pages {
            image::RgbImage::new(8, 8).save(s.dir.join(background_rel(page.number()))).unwrap();
        }
    }

    #[tokio::test]
    async fn translate_page_retries_only_missing_blocks_and_skips_kept_ones() {
        let mut page = ReviewPage::new(source_page(2, &["One", "Two", "Three"]));
        page.content.keep_blocks.insert(3);
        let (cfg, seen) = mock_llm(&[r#"[{"id":1,"vi":"Một"},{"id":99,"vi":"rác"}]"#, r#"[{"id":2,"vi":"Hai"}]"#]);
        let out = translate_page(&cfg, &page, "- one → một\n", Path::new("x"), Path::new("x"))
            .await
            .unwrap();
        page.content = out.content;
        assert_eq!(page.block_text(1), Some("Một"));
        assert_eq!(page.block_text(2), Some("Hai"));
        assert_eq!(page.block_text(3), Some("Three"));
        assert!(!page.content.translations.contains_key(&99));
        assert!(out.missing_blocks.is_empty());
        let seen = seen.lock().unwrap();
        assert!(seen[0].contains("one → một") && !seen[0].contains("Three"));
        assert!(seen[1].contains("Two") && !seen[1].contains("One"));
    }

    #[tokio::test]
    async fn blocks_never_translated_are_reported_and_keep_source_text() {
        let page = ReviewPage::new(source_page(1, &["One", "Two"]));
        let (cfg, _) = mock_llm(&[r#"[{"id":1,"vi":"Một"}]"#, "[]"]);
        let out = translate_page(&cfg, &page, "", Path::new("x"), Path::new("x")).await.unwrap();
        assert_eq!(out.missing_blocks, vec![2]);
        assert_eq!(out.content.translations[&2], "Two");
    }

    #[tokio::test]
    async fn page_without_text_is_refused_before_calling_the_llm() {
        let page = ReviewPage::new(source_page(1, &[]));
        let (cfg, seen) = mock_llm(&[]);
        let err = translate_page(&cfg, &page, "", Path::new("x"), Path::new("x")).await.unwrap_err();
        assert!(err.to_string().contains("Giữ nguyên gốc"));
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn chat_edit_reaches_the_exported_file_and_undo_removes_it() {
        let out_dir = temp_dir("export");
        let mut s = session(&out_dir.join("demo_review"));
        for (n, text) in [(1, "Mẫu chạy."), (2, "Mẫu khác."), (3, "Tham khảo")] {
            s.page_mut(n).unwrap().content = translated(&[(1, text)]);
        }
        s.save().unwrap();
        fake_backgrounds(&s);
        let (cfg, _) = mock_llm(&[
            r#"{"reply":"Đã sửa đoạn 1.","edits":[{"id":1,"vi":"Mô hình chạy."}],"keep":[],"terms":[{"en":"model","vi":"mô hình"}]}"#,
        ]);
        let page = s.page(1).unwrap().clone();
        let out = run_chat(&cfg, Some(&page), "", &s.chat, "model là mô hình", None).await.unwrap();
        assert_eq!(out.diffs[0].after, "Mô hình chạy.");
        s.apply_change("chat", vec![(1, out.content.unwrap())], &out.terms).unwrap();
        assert_eq!(s.glossary_markdown(), "- model → mô hình\n");

        let report = export_session(&cfg, &s, &out_dir).await.unwrap();
        let first = report.output_html.unwrap();
        let html = std::fs::read_to_string(&first).unwrap();
        assert!(html.contains("Mô hình chạy.") && !html.contains("Mẫu chạy."));

        s.undo_last().unwrap();
        let second = export_session(&cfg, &s, &out_dir).await.unwrap().output_html.unwrap();
        assert_ne!(first, second);
        assert!(std::fs::read_to_string(&second).unwrap().contains("Mẫu chạy."));
        std::fs::remove_dir_all(&out_dir).unwrap();
    }

    #[tokio::test]
    async fn kept_page_is_exported_as_embedded_image() {
        let out_dir = temp_dir("export_kept");
        let mut s = session(&out_dir.join("demo_review"));
        for n in 1..=3 {
            s.page_mut(n).unwrap().content = translated(&[(1, "Dịch rồi")]);
        }
        s.page_mut(2).unwrap().decision = PageDecision::KeepOriginal;
        fake_backgrounds(&s);
        image::RgbImage::new(8, 8).save(s.original_image_path(2)).unwrap();
        let (cfg, _) = mock_llm(&[]);
        let report = export_session(&cfg, &s, &out_dir).await.unwrap();
        // Two page backgrounds and the picture of the kept page.
        assert_eq!(report.embedded_images, 3);
        std::fs::remove_dir_all(&out_dir).unwrap();
    }
}
