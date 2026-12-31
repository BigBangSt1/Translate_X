//! Review session: per-page decisions, editable translations, undo, terminology and persistence.
//! Pure data + HTML building; LLM calls live in `review_ops`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::html_packer::{run_auto_qa, sanitize_ascii_slug, RESERVED_TEXT_CLASS};
use crate::layout_ir::{DocumentLayoutIR, PageLayoutIR, TextBlock};
use crate::overlay;
use crate::prompts::build_theme_head;
use crate::review_ops::page_ranges;

/// Version 2 stores where each text block sits on the page. Raise it whenever `page_layout` cuts
/// pages differently: background pictures are rendered later and must match the stored blocks.
const SESSION_VERSION: u32 = 3;
const SESSION_FILE: &str = "session.json";
/// Oldest undo steps are dropped beyond this, so `session.json` stays bounded.
const MAX_UNDO_STEPS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageDecision {
    #[default]
    Translate,
    KeepOriginal,
}

/// Everything about a page that chat edits or re-translation can change (one undo snapshot).
/// Blocks are addressed by their 1-based position on the page ("đoạn N").
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PageContent {
    #[serde(default)]
    pub translations: BTreeMap<u32, String>,
    /// Blocks the user wants left in the source language.
    #[serde(default)]
    pub keep_blocks: BTreeSet<u32>,
    /// Vision mode: the whole translated `<section>`; takes precedence over `translations`.
    #[serde(default)]
    pub vision_html: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewPage {
    pub source: PageLayoutIR,
    #[serde(default)]
    pub decision: PageDecision,
    #[serde(default)]
    pub content: PageContent,
}

impl ReviewPage {
    pub fn new(source: PageLayoutIR) -> Self {
        Self {
            source,
            decision: PageDecision::default(),
            content: PageContent::default(),
        }
    }

    pub fn number(&self) -> u32 {
        self.source.page
    }

    pub fn is_translated(&self) -> bool {
        self.content.vision_html.is_some() || !self.content.translations.is_empty()
    }

    /// Text currently shown for block `n` (1-based), or `None` if there is no such block.
    pub fn block_text(&self, n: u32) -> Option<&str> {
        let source = self.source.blocks.get((n as usize).checked_sub(1)?)?;
        if self.content.keep_blocks.contains(&n) {
            return Some(&source.text);
        }
        Some(
            self.content
                .translations
                .get(&n)
                .map(String::as_str)
                .unwrap_or(&source.text),
        )
    }

    /// HTML of the translated page. `numbered` adds the "đoạn N" markers used by the review UI.
    pub fn translated_section(&self, numbered: bool) -> String {
        if let Some(html) = &self.content.vision_html {
            return html.clone();
        }
        let mut page = self.source.clone();
        for (idx, block) in page.blocks.iter_mut().enumerate() {
            block.translated = self
                .block_text(idx as u32 + 1)
                .unwrap_or_default()
                .to_string();
        }
        overlay::page_section(&page, numbered)
    }

    /// Whether `translated_section` needs the background picture of the page.
    pub fn uses_background(&self) -> bool {
        self.is_translated() && self.content.vision_html.is_none()
    }

    /// Blocks whose translation is so long that it is shown much smaller than the original.
    pub fn tight_blocks(&self) -> Vec<u32> {
        if !self.uses_background() {
            return Vec::new();
        }
        (1..=self.source.blocks.len() as u32)
            .filter(|n| {
                let geometry = &self.source.blocks[*n as usize - 1].geometry;
                self.block_text(*n).is_some_and(|text| overlay::is_tight(text, geometry))
            })
            .collect()
    }

    /// Whether the exported file shows the translation (otherwise: the original page image).
    pub fn exports_translation(&self) -> bool {
        self.decision == PageDecision::Translate && self.is_translated()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Term {
    pub source: String,
    pub target: String,
}

/// One undoable step: page contents and terminology as they were before the change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Change {
    pub id: u64,
    pub label: String,
    pub pages_before: Vec<(u32, PageContent)>,
    pub terms_before: Vec<Term>,
}

/// What changed in one block, for display in the chat ("cũ → mới").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockDiff {
    pub page: u32,
    /// `None` when the whole page was rewritten (Vision mode).
    pub block: Option<u32>,
    pub before: String,
    pub after: String,
}

impl BlockDiff {
    /// Both sides cut to `max_chars`, starting shortly before the first difference so that a
    /// change late in a long paragraph is still visible.
    pub fn excerpts(&self, max_chars: usize) -> (String, String) {
        let common = self
            .before
            .chars()
            .zip(self.after.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let start = if common > max_chars / 2 { common - max_chars / 4 } else { 0 };
        let cut = |text: &str| {
            let total = text.chars().count();
            let part: String = text.chars().skip(start).take(max_chars).collect();
            let lead = if start > 0 { "…" } else { "" };
            let tail = if total > start + max_chars { "…" } else { "" };
            format!("{lead}{}{tail}", part.trim())
        };
        (cut(&self.before), cut(&self.after))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    User,
    Assistant,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatEntry {
    pub role: ChatRole,
    pub text: String,
    #[serde(default)]
    pub diffs: Vec<BlockDiff>,
    /// Undo step created by this message, if it changed anything.
    #[serde(default)]
    pub change_id: Option<u64>,
    #[serde(default)]
    pub undone: bool,
}

impl ChatEntry {
    pub fn new(role: ChatRole, text: impl Into<String>) -> Self {
        Self {
            role,
            text: text.into(),
            diffs: Vec::new(),
            change_id: None,
            undone: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewSession {
    version: u32,
    /// Content hash: a session is only resumed for the very same PDF.
    pdf_hash: String,
    pub pdf_path: PathBuf,
    pub pages: Vec<ReviewPage>,
    #[serde(default)]
    pub terms: Vec<Term>,
    #[serde(default)]
    pub chat: Vec<ChatEntry>,
    #[serde(default)]
    changes: Vec<Change>,
    #[serde(default)]
    next_change_id: u64,
    #[serde(skip)]
    pub dir: PathBuf,
}

impl ReviewSession {
    pub fn new(pdf_path: PathBuf, pdf_hash: String, dir: PathBuf, ir: DocumentLayoutIR) -> Self {
        Self {
            version: SESSION_VERSION,
            pdf_hash,
            pdf_path,
            pages: ir.pages.into_iter().map(ReviewPage::new).collect(),
            terms: Vec::new(),
            chat: Vec::new(),
            changes: Vec::new(),
            next_change_id: 1,
            dir,
        }
    }

    pub fn total_pages(&self) -> u32 {
        self.pages.len() as u32
    }

    pub fn page(&self, number: u32) -> Option<&ReviewPage> {
        self.pages.iter().find(|p| p.number() == number)
    }

    pub fn page_mut(&mut self, number: u32) -> Option<&mut ReviewPage> {
        self.pages.iter_mut().find(|p| p.number() == number)
    }

    /// Pages the "translate remaining" action still has to do.
    pub fn pending_pages(&self) -> Vec<u32> {
        self.pages
            .iter()
            .filter(|p| p.decision == PageDecision::Translate && !p.is_translated())
            .map(ReviewPage::number)
            .collect()
    }

    /// Pages a whole-document chat request applies to.
    pub fn translated_pages(&self) -> Vec<u32> {
        self.pages
            .iter()
            .filter(|p| p.exports_translation())
            .map(ReviewPage::number)
            .collect()
    }

    /// Adds or replaces terms (case-insensitive on the source side). Blank terms are ignored.
    fn upsert_terms(&mut self, new_terms: &[Term]) {
        for term in new_terms {
            let (source, target) = (term.source.trim(), term.target.trim());
            if source.is_empty() || target.is_empty() {
                continue;
            }
            let term = Term {
                source: source.to_string(),
                target: target.to_string(),
            };
            match self
                .terms
                .iter_mut()
                .find(|t| t.source.to_lowercase() == source.to_lowercase())
            {
                Some(existing) => *existing = term,
                None => self.terms.push(term),
            }
        }
    }

    /// Terminology in the Markdown form the translation prompts expect (empty if none).
    pub fn glossary_markdown(&self) -> String {
        self.terms
            .iter()
            .map(|t| format!("- {} → {}\n", t.source, t.target))
            .collect()
    }

    /// Stores new page contents and terms as one undoable change.
    /// Returns the change id, or `None` when nothing actually changed.
    pub fn apply_change(
        &mut self,
        label: impl Into<String>,
        new_contents: Vec<(u32, PageContent)>,
        new_terms: &[Term],
    ) -> Option<u64> {
        let terms_before = self.terms.clone();
        self.upsert_terms(new_terms);

        let mut pages_before = Vec::new();
        for (number, content) in new_contents {
            if let Some(page) = self.page_mut(number) {
                if page.content != content {
                    pages_before.push((number, std::mem::replace(&mut page.content, content)));
                }
            }
        }
        if pages_before.is_empty() && self.terms == terms_before {
            return None;
        }

        let id = self.next_change_id;
        self.next_change_id += 1;
        self.changes.push(Change {
            id,
            label: label.into(),
            pages_before,
            terms_before,
        });
        if self.changes.len() > MAX_UNDO_STEPS {
            self.changes.remove(0);
        }
        Some(id)
    }

    /// The change that `undo_last` would revert.
    pub fn last_change(&self) -> Option<&Change> {
        self.changes.last()
    }

    /// Reverts the most recent change and marks its chat message as undone.
    pub fn undo_last(&mut self) -> Option<Change> {
        let change = self.changes.pop()?;
        for (number, content) in &change.pages_before {
            if let Some(page) = self.page_mut(*number) {
                page.content = content.clone();
            }
        }
        self.terms = change.terms_before.clone();
        for entry in &mut self.chat {
            if entry.change_id == Some(change.id) {
                entry.undone = true;
            }
        }
        Some(change)
    }

    // ---- Files ----

    pub fn original_image_rel(page: u32) -> String {
        format!("pages/page_{page}.png")
    }

    pub fn original_image_path(&self, page: u32) -> PathBuf {
        self.dir.join(Self::original_image_rel(page))
    }

    /// Pages exported as an image of the original (kept by choice or not translated yet).
    pub fn image_pages(&self) -> Vec<u32> {
        self.pages
            .iter()
            .filter(|p| !p.exports_translation())
            .map(ReviewPage::number)
            .collect()
    }

    /// Export document of all pages, or of the pages in `only`. Image paths are relative to the
    /// session directory.
    pub fn document_html(&self, title_ascii: &str, only: Option<&[u32]>) -> String {
        let body: String = self
            .pages
            .iter()
            .filter(|p| only.is_none_or(|pages| pages.contains(&p.number())))
            .map(|p| {
                if p.exports_translation() {
                    p.translated_section(false)
                } else {
                    overlay::original_section(&p.source, &Self::original_image_rel(p.number()))
                }
            })
            .collect();
        wrap_document(title_ascii, &body)
    }

    /// Writes `session.json` atomically (temp file + rename).
    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join("session.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(self)?)?;
        std::fs::rename(&tmp, self.dir.join(SESSION_FILE))?;
        Ok(())
    }

    fn load(dir: &Path) -> Result<Self> {
        let raw = std::fs::read(dir.join(SESSION_FILE))?;
        let mut session: Self = serde_json::from_slice(&raw)?;
        session.dir = dir.to_path_buf();
        Ok(session)
    }

    /// Takes over what still applies from a session saved by an earlier version: terms,
    /// decisions, chat, Vision pages and the translations of pages whose blocks are unchanged.
    pub(crate) fn adopt(&mut self, old: Self) {
        // Version 1 blocks had no positions and were cut quite differently.
        let comparable = old.version >= 2;
        let mut redo = Vec::new();
        for old_page in old.pages {
            let number = old_page.number();
            let Some(page) = self.page_mut(number) else { continue };
            page.decision = old_page.decision;
            let texts = |blocks: &[TextBlock]| blocks.iter().map(|b| b.text.clone()).collect::<Vec<_>>();
            if comparable && texts(&page.source.blocks) == texts(&old_page.source.blocks) {
                page.content = old_page.content;
                continue;
            }
            if old_page.content.vision_html.is_none() && !old_page.content.translations.is_empty() {
                redo.push(number);
            }
            page.content.vision_html = old_page.content.vision_html;
        }
        let redo = match redo.is_empty() {
            true => String::new(),
            false => format!(" Các trang bị đổi nên cần dịch lại: trang {}.", page_ranges(&redo, ", ")),
        };
        self.terms = old.terms;
        self.chat = old.chat;
        for entry in &mut self.chat {
            entry.change_id = None;
        }
        self.chat.push(ChatEntry::new(
            ChatRole::Assistant,
            format!(
                "Bố cục các trang vừa được đọc lại chính xác hơn. Thuật ngữ, lựa chọn từng trang, trao đổi \
                 và bản dịch của những trang không đổi được giữ.{redo} Phiên cũ còn ở: {}",
                old.dir.display()
            ),
        ));
    }

    /// Finds the session of the PDF with this content hash under `output_dir`, or the directory
    /// a new session should use. Directories owned by another PDF (or unreadable) are left alone.
    /// The third value is a session of the same PDF in an older format, if there is one.
    pub fn find_or_reserve(
        output_dir: &Path,
        pdf_path: &Path,
        pdf_hash: &str,
    ) -> (PathBuf, Option<Self>, Option<Self>) {
        let mut older = None;
        let slug = document_slug(pdf_path);
        let mut n = 1u32;
        loop {
            let name = if n == 1 {
                format!("{slug}_review")
            } else {
                format!("{slug}_review_{n}")
            };
            let dir = output_dir.join(name);
            if !dir.join(SESSION_FILE).exists() {
                return (dir, None, older);
            }
            if let Ok(mut session) = Self::load(&dir) {
                if session.pdf_hash == pdf_hash {
                    if session.version == SESSION_VERSION {
                        session.pdf_path = pdf_path.to_path_buf();
                        return (dir, Some(session), None);
                    }
                    if session.version < SESSION_VERSION {
                        older = Some(session);
                    }
                }
            }
            n += 1;
        }
    }
}

pub fn document_slug(pdf_path: &Path) -> String {
    let stem = pdf_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("document");
    sanitize_ascii_slug(stem, 55)
}

/// FNV-1a 64-bit: stable across runs and Rust versions (unlike `DefaultHasher`).
pub fn content_hash(bytes: &[u8]) -> String {
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{hash:016x}")
}

pub(crate) fn wrap_document(title_ascii: &str, body: &str) -> String {
    let has_latex = body.contains("\\(") || body.contains("\\[");
    let head = build_theme_head(title_ascii, has_latex)
        .replacen("</head>", &format!("{}</head>", overlay::styles_for(body)), 1);
    format!("{head}\n<body>\n{body}</body>\n</html>\n")
}

/// Auto-QA problems of a single LLM-written page section. Skips the checks that only make sense
/// for the packed document: Base64 images (embedded at export) and links to other pages.
pub(crate) fn section_issues(section: &str) -> Result<Vec<String>> {
    let mut report = run_auto_qa(&wrap_document("check", section), 0, 0)?;
    if section.contains(RESERVED_TEXT_CLASS) {
        report.issues.push("Trang dùng tên lớp CSS dành riêng cho ứng dụng.".to_string());
    }
    Ok(report
        .issues
        .into_iter()
        .filter(|i| !i.starts_with("QA#2: Ảnh chưa nhúng") && !i.starts_with("QA#5"))
        .collect())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::layout_ir::TextBlock;
    use crate::page_layout::{BlockGeometry, Rect};

    pub(crate) fn source_page(number: u32, texts: &[&str]) -> PageLayoutIR {
        PageLayoutIR {
            page: number,
            width_pt: 595.0,
            height_pt: 842.0,
            blocks: texts
                .iter()
                .enumerate()
                .map(|(i, t)| TextBlock {
                    // Document-wide ids differ from the on-page position on purpose.
                    id: number * 100 + i as u32,
                    page: number,
                    text: t.to_string(),
                    translated: String::new(),
                    geometry: {
                        let top = 60.0 + 40.0 * i as f32;
                        let rect = Rect::new(60.0, top, 300.0, top + 12.0);
                        BlockGeometry {
                            rect,
                            room: rect,
                            first_baseline: top + 10.0,
                            size: 10.0,
                            line_height: 1.2,
                            lines: 1,
                            ..Default::default()
                        }
                    },
                    cover: None,
                })
                .collect(),
            figures: vec![],
        }
    }

    pub(crate) fn session(dir: &Path) -> ReviewSession {
        let ir = DocumentLayoutIR {
            pdf: "demo.pdf".into(),
            total_pages: 3,
            pages: vec![
                source_page(1, &["The model works.", "Second paragraph."]),
                source_page(2, &["Another model."]),
                source_page(3, &["References"]),
            ],
        };
        ReviewSession::new("demo.pdf".into(), "h1".into(), dir.to_path_buf(), ir)
    }

    pub(crate) fn translated(pairs: &[(u32, &str)]) -> PageContent {
        PageContent {
            translations: pairs.iter().map(|(n, t)| (*n, t.to_string())).collect(),
            ..Default::default()
        }
    }

    pub(crate) fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tx_review_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn term(s: &str, t: &str) -> Term {
        Term { source: s.into(), target: t.into() }
    }

    #[test]
    fn pending_pages_skip_kept_and_translated() {
        let mut s = session(Path::new("x"));
        assert_eq!(s.pending_pages(), vec![1, 2, 3]);
        s.page_mut(1).unwrap().content = translated(&[(1, "Mô hình chạy.")]);
        s.page_mut(3).unwrap().decision = PageDecision::KeepOriginal;
        assert_eq!(s.pending_pages(), vec![2]);
        assert_eq!(s.translated_pages(), vec![1]);
        assert_eq!(s.image_pages(), vec![2, 3]);
    }

    #[test]
    fn keeping_a_page_hides_but_does_not_lose_its_translation() {
        let mut s = session(Path::new("x"));
        s.page_mut(1).unwrap().content = translated(&[(1, "Mô hình chạy.")]);
        s.page_mut(1).unwrap().decision = PageDecision::KeepOriginal;
        assert!(!s.document_html("d", None).contains("Mô hình chạy."));
        s.page_mut(1).unwrap().decision = PageDecision::Translate;
        assert!(s.document_html("d", None).contains("Mô hình chạy."));
    }

    #[test]
    fn kept_block_shows_source_text() {
        let mut p = ReviewPage::new(source_page(1, &["Alpha", "Beta"]));
        p.content = translated(&[(1, "An-pha"), (2, "Bê-ta")]);
        p.content.keep_blocks.insert(2);
        assert_eq!(p.block_text(1), Some("An-pha"));
        assert_eq!(p.block_text(2), Some("Beta"));
        assert_eq!(p.block_text(0), None);
        assert_eq!(p.block_text(3), None);
    }

    #[test]
    fn undo_restores_pages_and_terms_in_reverse_order() {
        let mut s = session(Path::new("x"));
        s.page_mut(1).unwrap().content = translated(&[(1, "v1")]);
        let a = s
            .apply_change("a", vec![(1, translated(&[(1, "v2")]))], &[term("model", "mô hình")])
            .unwrap();
        s.chat.push(ChatEntry { change_id: Some(a), ..ChatEntry::new(ChatRole::Assistant, "ok") });
        let b = s.apply_change("b", vec![(1, translated(&[(1, "v3")]))], &[]).unwrap();
        assert!(b > a);

        assert_eq!(s.undo_last().unwrap().id, b);
        assert_eq!(s.page(1).unwrap().block_text(1), Some("v2"));
        assert_eq!(s.terms.len(), 1);
        assert!(!s.chat[0].undone);

        assert_eq!(s.undo_last().unwrap().id, a);
        assert_eq!(s.page(1).unwrap().block_text(1), Some("v1"));
        assert!(s.terms.is_empty());
        assert!(s.chat[0].undone);
        assert!(s.undo_last().is_none());
    }

    #[test]
    fn change_without_effect_is_not_recorded() {
        let mut s = session(Path::new("x"));
        s.page_mut(1).unwrap().content = translated(&[(1, "v1")]);
        assert!(s.apply_change("same", vec![(1, translated(&[(1, "v1")]))], &[term(" ", "x")]).is_none());
        assert!(s.last_change().is_none());
    }

    #[test]
    fn excerpts_show_the_part_that_changed() {
        let long = "chữ ".repeat(100);
        let diff = BlockDiff {
            page: 1,
            block: Some(1),
            before: format!("{long}cũ"),
            after: format!("{long}mới"),
        };
        let (before, after) = diff.excerpts(80);
        assert!(before.starts_with('…') && before.ends_with("cũ"));
        assert!(after.ends_with("mới") && after.chars().count() <= 82);

        let short = BlockDiff { before: "a".into(), after: "b".into(), ..diff };
        assert_eq!(short.excerpts(80), ("a".to_string(), "b".to_string()));
    }

    #[test]
    fn later_term_replaces_earlier_one() {
        let mut s = session(Path::new("x"));
        s.apply_change("a", vec![], &[term("Model", "mẫu")]);
        s.apply_change("b", vec![], &[term("model", "mô hình")]);
        assert_eq!(s.glossary_markdown(), "- model → mô hình\n");
    }

    #[test]
    fn export_uses_translation_or_original_image_without_markers() {
        let mut s = session(Path::new("x"));
        s.page_mut(1).unwrap().content = translated(&[(1, "Mô hình <b> chạy."), (2, "Đoạn hai.")]);
        let html = s.document_html("demo", None);
        assert!(html.contains("Mô hình &lt;b&gt; chạy."));
        assert!(!html.contains("rv-n"));
        assert!(html.contains("pages/page_2.png"));
        assert!(!html.contains("Another model."));
        assert!(s.page(1).unwrap().translated_section(true).contains("<span class=\"rv-n\">2</span>Đoạn hai."));
    }

    #[test]
    fn session_round_trips_and_is_matched_by_content() {
        let out = temp_dir("roundtrip");
        let pdf = Path::new("some/Báo cáo.pdf");
        let (dir, none, _) = ReviewSession::find_or_reserve(&out, pdf, "h1");
        assert!(none.is_none());
        let mut s = session(&dir);
        s.apply_change("a", vec![(1, translated(&[(1, "Xin chào")]))], &[term("model", "mô hình")]);
        s.save().unwrap();

        let (same_dir, loaded, _) = ReviewSession::find_or_reserve(&out, pdf, "h1");
        let mut loaded = loaded.unwrap();
        assert_eq!(same_dir, dir);
        assert_eq!(loaded.pdf_path, pdf);
        assert_eq!(loaded.page(1).unwrap().block_text(1), Some("Xin chào"));
        assert!(loaded.undo_last().is_some());

        // Same file name, different content: must not touch the existing session.
        let (other_dir, other, _) = ReviewSession::find_or_reserve(&out, pdf, "h2");
        assert!(other.is_none());
        assert_ne!(other_dir, dir);

        // A corrupt session is never overwritten either.
        std::fs::write(dir.join("session.json"), "{broken").unwrap();
        let (after_corrupt, none, _) = ReviewSession::find_or_reserve(&out, pdf, "h1");
        assert!(none.is_none());
        assert_ne!(after_corrupt, dir);
        std::fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn session_in_the_old_format_is_kept_and_partly_taken_over() {
        let out = temp_dir("old_version");
        let pdf = Path::new("demo.pdf");
        let (dir, ..) = ReviewSession::find_or_reserve(&out, pdf, "h1");
        let mut old = session(&dir);
        old.apply_change("a", vec![(1, translated(&[(1, "Cũ")]))], &[term("model", "mô hình")]);
        old.page_mut(3).unwrap().decision = PageDecision::KeepOriginal;
        old.save().unwrap();
        // Version 1 blocks had no geometry; everything else has the same shape.
        let mut raw: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(SESSION_FILE)).unwrap()).unwrap();
        raw["version"] = 1.into();
        for page in raw["pages"].as_array_mut().unwrap() {
            for block in page["source"]["blocks"].as_array_mut().unwrap() {
                block.as_object_mut().unwrap().remove("geometry");
            }
        }
        std::fs::write(dir.join(SESSION_FILE), raw.to_string()).unwrap();

        let (new_dir, current, older) = ReviewSession::find_or_reserve(&out, pdf, "h1");
        assert!(current.is_none());
        assert_ne!(new_dir, dir);
        let mut s = session(&new_dir);
        s.adopt(older.expect("old session is found"));
        assert_eq!(s.glossary_markdown(), "- model → mô hình\n");
        assert_eq!(s.page(3).unwrap().decision, PageDecision::KeepOriginal);
        assert!(!s.page(1).unwrap().is_translated());
        assert!(s.chat.last().unwrap().text.contains("cần dịch lại"));
        std::fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn rereading_the_layout_keeps_translations_of_unchanged_pages() {
        let out = temp_dir("reread");
        let pdf = Path::new("demo.pdf");
        let (dir, ..) = ReviewSession::find_or_reserve(&out, pdf, "h1");
        let mut old = session(&dir);
        for n in [1, 2] {
            old.page_mut(n).unwrap().content = translated(&[(1, "Cũ")]);
        }
        old.save().unwrap();
        let mut raw: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(SESSION_FILE)).unwrap()).unwrap();
        raw["version"] = 2.into();
        std::fs::write(dir.join(SESSION_FILE), raw.to_string()).unwrap();

        let (new_dir, current, older) = ReviewSession::find_or_reserve(&out, pdf, "h1");
        assert!(current.is_none(), "an older layout must be read again");
        let mut s = session(&new_dir);
        s.page_mut(2).unwrap().source = source_page(2, &["Another model, read whole."]);
        s.adopt(older.expect("old session is found"));
        assert_eq!(s.page(1).unwrap().block_text(1), Some("Cũ"));
        assert!(!s.page(2).unwrap().is_translated());
        let note = &s.chat.last().unwrap().text;
        assert!(note.contains("cần dịch lại: trang 2."), "{note}");
        std::fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn overlong_translation_is_reported() {
        let mut p = ReviewPage::new(source_page(1, &["Alpha", "Beta"]));
        assert!(p.tight_blocks().is_empty());
        p.content = translated(&[(1, "An-pha"), (2, &"rất dài ".repeat(20))]);
        assert_eq!(p.tight_blocks(), vec![2]);
        p.content.keep_blocks.insert(2);
        assert!(p.tight_blocks().is_empty());
    }

    #[test]
    fn section_check_flags_unsafe_html_but_allows_local_images() {
        let ok = "<section id=\"pdf-page-1\" class=\"pdf-page\"><p>Chào</p><img src=\"assets/a.png\" alt=\"Hình\"></section>";
        assert!(section_issues(ok).unwrap().is_empty());
        let bad = "<section id=\"pdf-page-1\" class=\"pdf-page\"><script>alert(1)</script></section>";
        assert!(!section_issues(bad).unwrap().is_empty());
    }
}
