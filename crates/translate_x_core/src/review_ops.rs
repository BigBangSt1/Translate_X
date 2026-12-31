//! Operations behind the review screen. Each takes a snapshot of the page(s) it works on and
//! returns the result; the caller applies it to the `ReviewSession`.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};

use tokio::sync::watch;

use crate::config::{AppConfig, LayoutMode};
use crate::error::{Result, TranslateError};
use crate::html_packer::{pack_and_qa, PackOptions};
use crate::layout_ir::{
    build_batch_translation_prompt, extract_layout_ir, parse_batch_translation_reply,
    render_backgrounds, translation_batches, TransBatchItem, TransBatchReply, TextBlock,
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

/// Where the session of a PDF is, looking in `output_dir` and then in the `earlier_dirs`, newest
/// first: the directory for a new session, the saved session of the current format, and if there
/// is none, one of an older format to take over from.
fn find_session(
    output_dir: &Path,
    earlier_dirs: &[PathBuf],
    pdf_path: &Path,
    hash: &str,
) -> Result<(PathBuf, Option<ReviewSession>, Option<ReviewSession>)> {
    let (dir, existing, mut older) = ReviewSession::find_or_reserve(output_dir, pdf_path, hash);
    if existing.is_some() {
        return Ok((dir, existing, None));
    }
    for earlier in earlier_dirs.iter().rev() {
        let earlier = std::path::absolute(earlier)?;
        let (_, existing, earlier_older) = ReviewSession::find_or_reserve(&earlier, pdf_path, hash);
        if existing.is_some() {
            return Ok((dir, existing, None));
        }
        older = older.or(earlier_older);
    }
    Ok((dir, None, older))
}

/// Opens a PDF for review, resuming the saved session of the same document if there is one, in
/// `output_dir` or else in one of `earlier_dirs`. A new session goes into `output_dir`.
/// Blocking (PDFium + disk); costs no tokens.
pub fn open_session(
    pdf_path: &Path,
    output_dir: &Path,
    earlier_dirs: &[PathBuf],
) -> Result<ReviewSession> {
    let bytes = std::fs::read(pdf_path)
        .map_err(|_| TranslateError::PdfNotFound(pdf_path.to_path_buf()))?;
    let hash = content_hash(&bytes);
    drop(bytes);
    let pdf_path = std::path::absolute(pdf_path)?;
    let output_dir = std::path::absolute(output_dir)?;

    let (dir, existing, older) = find_session(&output_dir, earlier_dirs, &pdf_path, &hash)?;
    if let Some(session) = existing {
        return Ok(session);
    }
    let count = DefaultPdfEngine::page_count(&pdf_path)?;
    check_page_limit(count)?;
    let ir = extract_layout_ir(&pdf_path, &dir.join("assets"))?;
    let mut session = ReviewSession::new(pdf_path, hash, dir, ir);
    if let Some(older) = older {
        session.adopt(older);
    }
    session.save()?;
    Ok(session)
}

/// An equation on a line of its own: it has a relation sign and no word that could be prose.
fn is_formula(text: &str) -> bool {
    text.contains(['=', '≠', '≈', '≤', '≥', '∫', '∑'])
        && text.split(|c: char| !c.is_alphabetic()).all(|word| word.chars().count() < 4)
}

/// Recognised text of a formula is mostly wrong; its picture on the page is not.
pub(crate) fn is_scanned_formula(block: &TextBlock) -> bool {
    block.cover.is_some() && is_formula(&block.text)
}

const SCAN_NOTE: &str = "\n\nẢNH ĐÍNH KÈM là trang gốc. Chữ trong DỮ LIỆU ĐẦU VÀO được nhận dạng từ bản scan nên có thể \
    sai ký tự, nhất là ký hiệu toán (ví dụ ξ thành \";\", ∫ thành \"f\"). Đối chiếu với ảnh và viết đúng ký hiệu trong \
    bản dịch bằng ký tự Unicode (ξ, ∫, ≥, ±, −), chỉ số viết dạng x_i và x^T, không dùng LaTeX. Đoạn chỉ là \
    công thức thì trả lại nguyên văn. Chỉ dịch các id có trong dữ liệu, không thêm đoạn nào từ ảnh.";

/// The page picture to send with the text of `page`: only for scans, and only if wanted.
pub(crate) async fn scan_picture(
    cfg: &AppConfig,
    blocks: &[TextBlock],
    page: u32,
    pdf_path: &Path,
    session_dir: &Path,
) -> Result<Option<ImageInput>> {
    if !cfg.check_scans_with_image || !blocks.iter().any(|b| b.cover.is_some()) {
        return Ok(None);
    }
    let png = ensure_original_image(pdf_path, session_dir, page).await?;
    Ok(Some(ImageInput::from_file(&png)?))
}

/// One call translating a batch of blocks.
pub(crate) async fn request_translations(
    llm: &LlmClient,
    batch: &[TransBatchItem],
    glossary_md: &str,
    picture: Option<&ImageInput>,
) -> Result<Vec<TransBatchReply>> {
    let mut prompt = build_batch_translation_prompt(batch, glossary_md);
    if picture.is_some() {
        prompt.push_str(SCAN_NOTE);
    }
    let raw = llm
        .generate(
            "Bạn là chuyên gia dịch thuật Anh–Việt học thuật. Chỉ trả về JSON mảng hợp lệ.",
            &prompt,
            picture.map_or(&[], std::slice::from_ref),
        )
        .await?;
    parse_batch_translation_reply(&raw)
}

fn check_page_limit(count: u32) -> Result<()> {
    if count > MAX_PAGES_LIMIT {
        return Err(TranslateError::SafetyLimit(format!(
            "PDF có {count} trang, vượt giới hạn {MAX_PAGES_LIMIT} trang. Hãy tách theo chương trước."
        )));
    }
    Ok(())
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
        LayoutMode::TokenSaver => {
            let picture = scan_picture(cfg, &page.source.blocks, page.number(), pdf_path, session_dir).await?;
            translate_blocks(&llm, page, glossary_md, picture.as_ref()).await
        }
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
    picture: Option<&ImageInput>,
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
        .filter(|(_, b)| !is_scanned_formula(b))
        .map(|(i, b)| TransBatchItem {
            id: i as u32 + 1,
            text: b.text.clone(),
        })
        .filter(|item| !content.keep_blocks.contains(&item.id))
        .collect();

    // The second round only asks for blocks the first one left out.
    for _ in 0..2 {
        for batch in translation_batches(&todo) {
            for reply in request_translations(llm, batch, glossary_md, picture).await? {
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

/// Pages named by `text`, such as "5" or "2-4, 9", in ascending order without repeats.
pub fn parse_page_list(text: &str, total: u32) -> std::result::Result<Vec<u32>, String> {
    let mut pages = BTreeSet::new();
    for item in text.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let number = |part: &str| {
            part.trim()
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=total).contains(n))
                .ok_or_else(|| format!("\"{item}\" không phải trang từ 1 đến {total}."))
        };
        let (first, last) = item.split_once('-').unwrap_or((item, item));
        let (first, last) = (number(first)?, number(last)?);
        if first > last {
            return Err(format!("Khoảng \"{item}\" bị ngược."));
        }
        pages.extend(first..=last);
    }
    if pages.is_empty() {
        return Err("Hãy nhập số trang, ví dụ 5 hoặc 8-12, 20.".to_string());
    }
    Ok(pages.into_iter().collect())
}

/// `pages` (ascending) written as ranges, such as "1, 4, 9-11" with `separator` ", ".
pub fn page_ranges(pages: &[u32], separator: &str) -> String {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for &page in pages {
        match ranges.last_mut() {
            Some((_, last)) if *last + 1 == page => *last = page,
            _ => ranges.push((page, page)),
        }
    }
    let written: Vec<String> = ranges
        .into_iter()
        .map(|(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") })
        .collect();
    written.join(separator)
}

/// Runs `job` unless `stop` is or becomes true first: `None` means the job was dropped.
pub async fn unless_stopped<T>(
    stop: &mut watch::Receiver<bool>,
    job: impl Future<Output = T>,
) -> Option<T> {
    let stopped = async {
        // A dropped sender can no longer ask to stop.
        if stop.wait_for(|stop| *stop).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        biased;
        () = stopped => None,
        result = job => Some(result),
    }
}

/// Writes the reviewed document to `output_dir` as HTML (and PDF if configured) without calling
/// the LLM. With `only`, the document holds just those pages (ascending) and its name says which.
/// An existing export is never overwritten.
pub async fn export_session(
    cfg: &AppConfig,
    session: &ReviewSession,
    output_dir: &Path,
    only: Option<&[u32]>,
) -> Result<QaReport> {
    let chosen = |n: u32| only.is_none_or(|pages| pages.contains(&n));
    if !session.pages.iter().any(|p| chosen(p.number())) {
        return Err(TranslateError::PdfEngine("Không có trang nào để xuất.".to_string()));
    }
    for page in session.pages.iter().filter(|p| chosen(p.number())) {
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
    tokio::fs::write(&draft, session.document_html(&slug, only)).await?;

    let mut name = format!("{slug}_layout_vi");
    if let Some(pages) = only {
        let mut which = page_ranges(pages, "_");
        // A long list would not fit in a file name.
        if which.len() > 40 {
            which = format!("chon_{}_trang", pages.len());
        }
        name = format!("{name}_trang_{which}");
    }
    let out_html = output_dir.join(format!("{name}.html"));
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

    #[test]
    fn a_long_book_is_accepted_up_to_1500_pages() {
        assert!(check_page_limit(1225).is_ok());
        assert!(check_page_limit(1500).is_ok());
        let refusal = check_page_limit(1501).unwrap_err().to_string();
        assert!(refusal.contains("1501") && refusal.contains("1500"), "{refusal}");
    }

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

    /// A scanned page whose picture was rendered before, and the folder that holds it.
    fn scanned_page(name: &str, texts: &[&str]) -> (ReviewPage, std::path::PathBuf) {
        let mut source = source_page(1, texts);
        source.blocks.iter_mut().for_each(|b| b.cover = Some([255, 255, 255]));
        let dir = temp_dir(name);
        std::fs::create_dir_all(dir.join("pages")).unwrap();
        image::RgbImage::new(8, 8).save(dir.join(ReviewSession::original_image_rel(1))).unwrap();
        (ReviewPage::new(source), dir)
    }

    #[tokio::test]
    async fn a_scanned_page_is_sent_with_its_picture() {
        let (page, dir) = scanned_page("scan_image", &["The signal ;(t) is bounded."]);
        let (cfg, seen) = mock_llm(&[r#"[{"id":1,"vi":"Tín hiệu ξ(t) bị chặn."}]"#]);
        let out = translate_page(&cfg, &page, "", Path::new("x"), &dir).await.unwrap();
        assert_eq!(out.content.translations[&1], "Tín hiệu ξ(t) bị chặn.");
        let request = seen.lock().unwrap()[0].clone();
        assert!(request.contains("data:image/png;base64,"), "{request}");
        assert!(request.contains("bản scan"), "{request}");
    }

    #[tokio::test]
    async fn no_picture_for_a_text_pdf_or_when_switched_off() {
        let reply = r#"[{"id":1,"vi":"Một"}]"#;
        let (cfg, seen) = mock_llm(&[reply]);
        let text_page = ReviewPage::new(source_page(1, &["One"]));
        translate_page(&cfg, &text_page, "", Path::new("x"), Path::new("x")).await.unwrap();
        assert!(!seen.lock().unwrap()[0].contains("image"));

        let (page, dir) = scanned_page("scan_off", &["One"]);
        let (mut cfg, seen) = mock_llm(&[reply]);
        cfg.check_scans_with_image = false;
        translate_page(&cfg, &page, "", Path::new("x"), &dir).await.unwrap();
        assert!(!seen.lock().unwrap()[0].contains("image"));
    }

    #[tokio::test]
    async fn a_formula_of_a_scan_is_not_sent_and_stays_as_it_is() {
        let formula = "y(T) = f h(T-t);(t)dtT";
        let (page, dir) = scanned_page("scan_formula", &["The output is:", formula]);
        let (cfg, seen) = mock_llm(&[r#"[{"id":1,"vi":"Đầu ra là:"},{"id":2,"vi":"y(T) = ∫ h(T−t)ξ(t) dt"}]"#]);
        let out = translate_page(&cfg, &page, "", Path::new("x"), &dir).await.unwrap();
        assert_eq!(out.content.translations[&2], formula);
        assert!(out.missing_blocks.is_empty());
        assert!(!seen.lock().unwrap()[0].contains("dtT"));
    }

    #[test]
    fn only_wordless_equations_count_as_formulas() {
        for formula in ["y(T) = f h(T-t);(t)dtT", "h(t) ≥ 0", "A sgn(h(T - t)) = |h|"] {
            assert!(is_formula(formula), "{formula}");
        }
        for prose in ["Gain = output / input", "The output is:", "Chapter 1 • Fundamentals", "where R = 50"] {
            assert!(!is_formula(prose), "{prose}");
        }
    }

    #[test]
    fn a_translation_left_in_an_earlier_folder_is_found_again() {
        let root = temp_dir("earlier_folder");
        let (old, new) = (root.join("old"), root.join("new"));
        std::fs::create_dir_all(&root).unwrap();
        let pdf = root.join("book.pdf");
        std::fs::write(&pdf, b"not really a PDF").unwrap();
        let ir = crate::layout_ir::DocumentLayoutIR {
            pdf: pdf.to_string_lossy().to_string(),
            total_pages: 1,
            pages: vec![source_page(1, &["One"])],
        };
        let hash = content_hash(b"not really a PDF");
        ReviewSession::new(pdf.clone(), hash, old.join("book_review"), ir).save().unwrap();

        let found = open_session(&pdf, &new, std::slice::from_ref(&old)).unwrap();
        assert_eq!(found.dir, std::path::absolute(&old).unwrap().join("book_review"));
        assert!(!new.exists());
    }

    #[test]
    fn an_older_session_in_an_earlier_folder_is_taken_over() {
        let root = temp_dir("earlier_older");
        let (old, new) = (root.join("old"), root.join("new"));
        let pdf = Path::new("demo.pdf");
        let saved = old.join("demo_review");
        session(&saved).save().unwrap();
        let file = saved.join("session.json");
        let mut raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        raw["version"] = 2.into();
        std::fs::write(&file, raw.to_string()).unwrap();

        let (dir, current, older) = find_session(&new, std::slice::from_ref(&old), pdf, "h1").unwrap();
        assert_eq!(dir, new.join("demo_review"));
        assert!(current.is_none() && older.is_some());
        std::fs::remove_dir_all(&root).unwrap();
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

        let report = export_session(&cfg, &s, &out_dir, None).await.unwrap();
        let first = report.output_html.unwrap();
        let html = std::fs::read_to_string(&first).unwrap();
        assert!(html.contains("Mô hình chạy.") && !html.contains("Mẫu chạy."));

        s.undo_last().unwrap();
        let second = export_session(&cfg, &s, &out_dir, None).await.unwrap().output_html.unwrap();
        assert_ne!(first, second);
        assert!(std::fs::read_to_string(&second).unwrap().contains("Mẫu chạy."));
        std::fs::remove_dir_all(&out_dir).unwrap();
    }

    #[test]
    fn a_page_list_names_single_pages_and_ranges() {
        assert_eq!(parse_page_list("5", 10).unwrap(), [5]);
        assert_eq!(parse_page_list("8-10, 2 ,9", 10).unwrap(), [2, 8, 9, 10]);
        for wrong in ["", " , ", "0", "11", "3-1", "a", "1-", "2-99999999999"] {
            assert!(parse_page_list(wrong, 10).is_err(), "{wrong:?} was accepted");
        }
    }

    #[test]
    fn page_ranges_are_written_shortly() {
        assert_eq!(page_ranges(&[32], ", "), "32");
        assert_eq!(page_ranges(&[1, 4, 9, 10, 11], ", "), "1, 4, 9-11");
        assert_eq!(page_ranges(&[2, 3], "_"), "2-3");
    }

    #[tokio::test]
    async fn a_stopped_job_is_dropped_without_a_result() {
        let (stop, mut stopped) = watch::channel(false);
        assert_eq!(unless_stopped(&mut stopped, async { 1 }).await, Some(1));
        stop.send(true).unwrap();
        assert_eq!(unless_stopped(&mut stopped, std::future::pending::<u8>()).await, None);
        let mut started = false;
        assert_eq!(unless_stopped(&mut stopped, async { started = true }).await, None);
        assert!(!started);
    }

    #[tokio::test]
    async fn only_the_chosen_pages_are_exported() {
        let out_dir = temp_dir("export_some");
        let mut s = session(&out_dir.join("demo_review"));
        s.page_mut(2).unwrap().content = translated(&[(1, "Mô hình khác.")]);
        fake_backgrounds(&s);
        // There is no picture of page 1: leaving it out must not need one.
        std::fs::create_dir_all(s.original_image_path(3).parent().unwrap()).unwrap();
        image::RgbImage::new(8, 8).save(s.original_image_path(3)).unwrap();
        let (cfg, _) = mock_llm(&[]);
        let report = export_session(&cfg, &s, &out_dir, Some(&[2, 3])).await.unwrap();
        let path = report.output_html.unwrap();
        assert_eq!(path.file_name().unwrap(), "demo_layout_vi_trang_2-3.html");
        let html = std::fs::read_to_string(&path).unwrap();
        assert!(html.contains("Mô hình khác.") && html.contains("id=\"pdf-page-3\""));
        assert!(!html.contains("id=\"pdf-page-1\""));
        assert_eq!(report.embedded_images, 2);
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
        let report = export_session(&cfg, &s, &out_dir, None).await.unwrap();
        // Two page backgrounds and the picture of the kept page.
        assert_eq!(report.embedded_images, 3);
        std::fs::remove_dir_all(&out_dir).unwrap();
    }
}
