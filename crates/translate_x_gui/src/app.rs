//! Application state and background jobs. Drawing lives in `views`, which only reports what the
//! user asked for as `Action`s; everything slow runs on the tokio runtime.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};

use eframe::egui;
use translate_x_core::overlay::section_size;
use translate_x_core::preview::{load_rgba, render_section_preview};
use translate_x_core::review::{content_hash, ChatEntry, ChatRole, PageDecision, ReviewPage, ReviewSession};
use translate_x_core::review_chat::ChatOutcome;
use tokio::sync::watch;
use translate_x_core::{review_ops, web_view, AppConfig, LayoutMode, LlmProvider, ENV_FILE};

const CONFIG_FILE: &str = "translate_x_config.json";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ImageKey {
    Original(u32),
    /// Page and hash of the HTML it shows, so an edit automatically asks for a new image.
    Preview(u32, String),
}

impl ImageKey {
    fn page(&self) -> u32 {
        match self {
            Self::Original(p) | Self::Preview(p, _) => *p,
        }
    }
}

pub enum ImageState {
    Loading,
    Ready(egui::ColorImage),
    Failed(String),
}

#[derive(Default)]
pub struct Shared {
    pub session: Option<ReviewSession>,
    /// Incremented whenever another PDF is opened; late results of older jobs are dropped.
    pub generation: u64,
    /// Page on screen, so queued previews of pages already left behind are skipped.
    pub visible_page: u32,
    pub opening: bool,
    pub translating_page: Option<u32>,
    /// "Translate remaining pages" is running: (done, total).
    pub batch: Option<(usize, usize)>,
    pub chatting: bool,
    pub exporting: bool,
    /// Asks a whole-document chat request to stop after the page it is on.
    pub stop_requested: bool,
    /// Set while pages are being translated; sending `true` abandons the job at once.
    pub stop_translation: Option<watch::Sender<bool>>,
    pub status: String,
    pub status_is_error: bool,
    pub logs: Vec<String>,
    pub images: HashMap<ImageKey, ImageState>,
    pub last_html: Option<PathBuf>,
    pub last_pdf: Option<PathBuf>,
}

impl Shared {
    pub fn translating(&self) -> bool {
        self.translating_page.is_some() || self.batch.is_some()
    }

    /// The signal the next translation job listens to.
    fn new_stop_signal(&mut self) -> watch::Receiver<bool> {
        let (stop, stopped) = watch::channel(false);
        self.stop_translation = Some(stop);
        stopped
    }

    pub fn busy(&self) -> bool {
        self.opening || self.translating() || self.chatting || self.exporting
    }

    fn info(&mut self, msg: impl Into<String>) {
        self.set_status(msg.into(), false);
    }

    fn error(&mut self, msg: impl std::fmt::Display) {
        self.set_status(format!("Lỗi: {msg}"), true);
    }

    fn set_status(&mut self, msg: String, is_error: bool) {
        self.logs.push(msg.clone());
        self.status = msg;
        self.status_is_error = is_error;
    }

    fn save_session(&mut self) {
        if let Some(Err(e)) = self.session.as_ref().map(ReviewSession::save) {
            self.error(format!("không lưu được phiên làm việc: {e}"));
        }
    }
}

/// Locks the shared state; a panic in one background job must not take the whole UI down.
pub fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

pub enum Action {
    PickPdf,
    PickOutputDir,
    GoTo(u32),
    TranslatePage(u32),
    TranslateRemaining,
    /// Translate these pages, skipping those already done or kept.
    TranslatePages(Vec<u32>),
    StopTranslation,
    StopChat,
    SetKeep(u32, bool),
    SendChat,
    ClearChat,
    Undo,
    /// Export these pages, or the whole document.
    Export(Option<Vec<u32>>),
    RetryImage(ImageKey),
    OpenPath(PathBuf),
    /// Show this page, original beside translation, in the web browser.
    ViewOnWeb(u32),
    SaveConfig,
    PickProvider(LlmProvider),
}

/// Which pages the export window will write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportScope {
    Translated,
    Current,
    Listed,
    All,
}

pub struct TranslateXApp {
    pub cfg: AppConfig,
    pub page: u32,
    pub zoom: f32,
    /// Common scroll position of both panes, 0..=1.
    pub scroll: f32,
    pub chat_input: String,
    pub chat_whole_document: bool,
    pub show_settings: bool,
    pub show_export: bool,
    pub export_scope: ExportScope,
    /// Page list typed in the export window.
    pub export_list: String,
    pub show_translate_pages: bool,
    /// Page list typed in the "translate by page" window.
    pub translate_list: String,
    pub textures: HashMap<ImageKey, egui::TextureHandle>,
    seen_generation: u64,
    shared: Arc<Mutex<Shared>>,
    /// Lets one preview render at a time, newest visible page wins.
    preview_slot: Arc<tokio::sync::Mutex<()>>,
    rt: tokio::runtime::Runtime,
    ctx: egui::Context,
}

impl TranslateXApp {
    pub fn new(ctx: &egui::Context, initial_pdf: Option<PathBuf>) -> Self {
        let mut cfg = AppConfig::load(Path::new(CONFIG_FILE)).unwrap_or_default();
        let key_error = cfg.load_api_key(Path::new(ENV_FILE)).err();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("Failed to create tokio runtime");
        let mut app = Self {
            show_settings: cfg.validate().is_err(),
            cfg,
            show_export: false,
            export_scope: ExportScope::Translated,
            export_list: String::new(),
            show_translate_pages: false,
            translate_list: String::new(),
            page: 1,
            zoom: 1.0,
            scroll: 0.0,
            chat_input: String::new(),
            chat_whole_document: false,
            textures: HashMap::new(),
            seen_generation: 0,
            shared: Arc::new(Mutex::new(Shared::default())),
            preview_slot: Arc::new(tokio::sync::Mutex::new(())),
            rt,
            ctx: ctx.clone(),
        };
        if let Some(e) = key_error {
            lock(&app.shared).error(e);
        }
        if let Some(pdf) = initial_pdf {
            app.open_pdf(pdf);
        }
        app
    }

    fn save_config(&self) {
        // The key goes first: the config file does not hold it, so a key that could not be
        // written must not be dropped from an old config file.
        match self.cfg.save_api_key(Path::new(ENV_FILE)) {
            Ok(true) => lock(&self.shared).info(format!("Đã lưu API key vào {ENV_FILE}.")),
            Ok(false) => {}
            Err(e) => {
                lock(&self.shared).error(format!("không lưu được API key: {e}"));
                if !self.cfg.api_key.trim().is_empty() {
                    return;
                }
            }
        }
        if let Err(e) = self.cfg.save(Path::new(CONFIG_FILE)) {
            lock(&self.shared).error(format!("không lưu được cấu hình: {e}"));
        }
    }

    /// Saves the config and checks it before an LLM job; opens the settings if it is incomplete.
    fn llm_ready(&mut self) -> bool {
        self.save_config();
        if let Err(e) = self.cfg.validate() {
            lock(&self.shared).error(e);
            self.show_settings = true;
            return false;
        }
        true
    }

    fn run_action(&mut self, action: Action) {
        match action {
            Action::PickPdf => {
                if let Some(p) = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).pick_file() {
                    self.open_pdf(p);
                }
            }
            Action::SaveConfig => self.save_config(),
            Action::PickProvider(provider) => {
                if let Err(e) = self.cfg.switch_provider(provider, Path::new(ENV_FILE)) {
                    lock(&self.shared).error(format!("không đổi được nhà cung cấp: {e}"));
                    return;
                }
                let (_, base_url, model) = crate::views::provider_defaults(provider);
                self.cfg.base_url = base_url.to_string();
                self.cfg.model = model.to_string();
            }
            Action::PickOutputDir => {
                if let Some(d) = rfd::FileDialog::new().pick_folder() {
                    self.cfg.set_output_dir(d);
                    self.save_config();
                }
            }
            Action::GoTo(page) => self.go_to(page),
            Action::TranslatePage(page) => self.translate_page(page),
            Action::TranslateRemaining => self.translate_batch(None),
            Action::TranslatePages(pages) => self.translate_batch(Some(pages)),
            Action::StopTranslation => {
                let mut s = lock(&self.shared);
                if let Some(stop) = &s.stop_translation {
                    // Fails only when the job has just ended by itself.
                    let _ = stop.send(true);
                    s.info("Đang dừng dịch...");
                }
            }
            Action::StopChat => {
                let mut s = lock(&self.shared);
                s.stop_requested = true;
                s.info("Sẽ dừng sau trang đang xử lý.");
            }
            Action::SetKeep(page, keep) => {
                let mut s = lock(&self.shared);
                if let Some(p) = s.session.as_mut().and_then(|x| x.page_mut(page)) {
                    p.decision = if keep { PageDecision::KeepOriginal } else { PageDecision::Translate };
                }
                s.save_session();
            }
            Action::SendChat => self.send_chat(),
            Action::ClearChat => {
                let mut s = lock(&self.shared);
                if let Some(session) = s.session.as_mut() {
                    session.chat.clear();
                }
                s.save_session();
            }
            Action::Undo => {
                let mut s = lock(&self.shared);
                if let Some(change) = s.session.as_mut().and_then(ReviewSession::undo_last) {
                    s.info(format!("Đã hoàn tác: {}", change.label));
                    s.save_session();
                    let page = change.pages_before.first().map(|(n, _)| *n);
                    let affects_visible = change.pages_before.iter().any(|(n, _)| *n == self.page);
                    drop(s);
                    if let (Some(page), false) = (page, affects_visible) {
                        self.go_to(page);
                    }
                }
            }
            Action::Export(pages) => self.export(pages),
            Action::RetryImage(key) => {
                lock(&self.shared).images.remove(&key);
            }
            Action::OpenPath(path) => {
                if let Err(e) = open_in_system(&path) {
                    lock(&self.shared).error(format!("không mở được {}: {e}", path.display()));
                }
            }
            Action::ViewOnWeb(page) => self.view_on_web(page),
        }
    }

    fn view_on_web(&mut self, page: u32) {
        let (snapshot, pdf, dir) = {
            let mut s = lock(&self.shared);
            let Some(session) = &s.session else { return };
            let Some(snapshot) = session.page(page).cloned() else { return };
            let job = (snapshot, session.pdf_path.clone(), session.dir.clone());
            s.info(format!("Đang mở trang {page} trên trình duyệt..."));
            job
        };
        let (shared, ctx) = (self.shared.clone(), self.ctx.clone());
        self.rt.spawn(async move {
            let shown = web_view::write_view(&snapshot, &pdf, &dir)
                .await
                .map_err(|e| e.to_string())
                .and_then(|path| open_in_system(&path).map_err(|e| format!("không mở được {}: {e}", path.display())));
            let mut s = lock(&shared);
            match shown {
                Ok(()) => s.info(format!("Đã mở trang {page} trên trình duyệt. Sửa xong thì bấm lại để cập nhật.")),
                Err(e) => s.error(e),
            }
            ctx.request_repaint();
        });
    }

    fn go_to(&mut self, page: u32) {
        let total = lock(&self.shared).session.as_ref().map_or(1, ReviewSession::total_pages);
        let page = page.clamp(1, total.max(1));
        if page != self.page {
            self.page = page;
            self.scroll = 0.0;
        }
    }

    fn open_pdf(&mut self, pdf: PathBuf) {
        {
            let mut s = lock(&self.shared);
            if s.busy() {
                s.error("hãy chờ việc đang chạy xong rồi mở PDF khác.");
                return;
            }
            s.opening = true;
            s.info(format!("Đang đọc {}...", pdf.display()));
        }
        let (shared, ctx) = (self.shared.clone(), self.ctx.clone());
        let (out, earlier) = (self.cfg.output_dir.clone(), self.cfg.earlier_output_dirs.clone());
        self.rt.spawn_blocking(move || {
            let result = review_ops::open_session(&pdf, &out, &earlier);
            let mut s = lock(&shared);
            s.opening = false;
            match result {
                Ok(session) => {
                    let done = session.total_pages() as usize - session.pending_pages().len();
                    s.info(if done > 0 {
                        format!("Mở lại phiên trước: {} trang, {done} trang đã xử lý.", session.total_pages())
                    } else {
                        format!("Đã mở {} trang.", session.total_pages())
                    });
                    s.generation += 1;
                    s.images.clear();
                    s.last_html = None;
                    s.last_pdf = None;
                    s.session = Some(session);
                }
                Err(e) => s.error(e),
            }
            ctx.request_repaint();
        });
    }

    fn translate_page(&mut self, page: u32) {
        if !self.llm_ready() {
            return;
        }
        let mut stopped = {
            let mut s = lock(&self.shared);
            if s.translating() || s.chatting || s.session.is_none() {
                return;
            }
            s.translating_page = Some(page);
            s.info(format!("Đang dịch trang {page}..."));
            s.new_stop_signal()
        };
        let (cfg, shared, ctx) = (self.cfg.clone(), self.shared.clone(), self.ctx.clone());
        self.rt.spawn(async move {
            let job = translate_and_store(&cfg, &shared, page);
            let result = review_ops::unless_stopped(&mut stopped, job).await;
            let mut s = lock(&shared);
            s.translating_page = None;
            s.stop_translation = None;
            match result {
                None => s.info(format!("Đã dừng dịch. Trang {page} giữ như trước.")),
                Some(Ok(msg)) => s.info(msg),
                Some(Err(e)) => s.error(e),
            }
            ctx.request_repaint();
        });
    }

    /// Translates the pages still to do, all of them or those in `only`.
    fn translate_batch(&mut self, only: Option<Vec<u32>>) {
        if !self.llm_ready() {
            return;
        }
        let chosen = move |n: &u32| only.as_ref().is_none_or(|pages| pages.contains(n));
        let (total, mut stopped) = {
            let mut s = lock(&self.shared);
            let total = s.session.as_ref().map_or(0, |x| x.pending_pages().iter().filter(|n| chosen(n)).count());
            if s.translating() || s.chatting || s.session.is_none() {
                return;
            }
            if total == 0 {
                s.info("Các trang đã chọn đều đã dịch hoặc đang giữ nguyên gốc. Muốn dịch lại, mở trang đó và bấm \"Dịch lại\".");
                return;
            }
            s.batch = Some((0, total));
            (total, s.new_stop_signal())
        };
        let (cfg, shared, ctx) = (self.cfg.clone(), self.shared.clone(), self.ctx.clone());
        self.rt.spawn(async move {
            let mut done = 0;
            let mut no_text: HashSet<u32> = HashSet::new();
            let outcome = loop {
                // Re-read every round: the user may keep or translate pages in the meantime.
                let page = {
                    let mut s = lock(&shared);
                    if *stopped.borrow() {
                        break Ok(format!("Đã dừng sau {done} trang."));
                    }
                    let next = s.session.as_ref().and_then(|x| {
                        let n = x.pending_pages().into_iter().find(|n| chosen(n) && !no_text.contains(n))?;
                        Some((n, x.page(n)?.source.blocks.is_empty()))
                    });
                    match next {
                        None => break Ok(format!("Đã dịch xong {done} trang.")),
                        Some((n, true)) if cfg.layout_mode == LayoutMode::TokenSaver => {
                            no_text.insert(n);
                            continue;
                        }
                        Some((n, _)) => {
                            s.translating_page = Some(n);
                            s.info(format!("Đang dịch trang {n} ({}/{total})...", done + 1));
                            n
                        }
                    }
                };
                ctx.request_repaint();
                let job = translate_and_store(&cfg, &shared, page);
                let Some(result) = review_ops::unless_stopped(&mut stopped, job).await else {
                    break Ok(format!("Đã dừng sau {done} trang. Trang {page} chưa được dịch."));
                };
                match result {
                    Ok(msg) => {
                        done += 1;
                        let mut s = lock(&shared);
                        s.logs.push(msg);
                        s.batch = Some((done, total));
                    }
                    Err(e) => break Err(format!("dừng ở trang {page}, đã dịch {done} trang. {e}")),
                }
            };
            let mut s = lock(&shared);
            s.translating_page = None;
            s.batch = None;
            s.stop_translation = None;
            match outcome {
                Ok(msg) if no_text.is_empty() => s.info(msg),
                Ok(msg) => {
                    let mut pages: Vec<u32> = no_text.into_iter().collect();
                    pages.sort_unstable();
                    s.info(format!(
                        "{msg} Trang không có lớp chữ, sẽ xuất bằng ảnh gốc: {pages:?}"
                    ));
                }
                Err(e) => s.error(e),
            }
            ctx.request_repaint();
        });
    }

    fn send_chat(&mut self) {
        let request = self.chat_input.trim().to_string();
        if request.is_empty() || !self.llm_ready() {
            return;
        }
        let whole_document = self.chat_whole_document;
        let visible = self.page;
        let pages = {
            let mut s = lock(&self.shared);
            // `stop_requested` serves one long job at a time.
            if s.chatting || (whole_document && s.batch.is_some()) {
                return;
            }
            if s.batch.is_none() {
                s.stop_requested = false;
            }
            let Some(session) = s.session.as_mut() else {
                s.error("hãy mở một PDF trước.");
                return;
            };
            let pages: Vec<Option<u32>> = if whole_document {
                let translated = session.translated_pages();
                if translated.is_empty() {
                    vec![None]
                } else {
                    translated.into_iter().map(Some).collect()
                }
            } else {
                vec![Some(visible)]
            };
            let scope = if whole_document { "Cả tài liệu".to_string() } else { format!("Trang {visible}") };
            session.chat.push(ChatEntry::new(ChatRole::User, format!("[{scope}] {request}")));
            s.chatting = true;
            pages
        };
        self.chat_input.clear();
        let (cfg, shared, ctx) = (self.cfg.clone(), self.shared.clone(), self.ctx.clone());
        self.rt.spawn(async move {
            chat_job(&cfg, &shared, &ctx, &request, pages).await;
            ctx.request_repaint();
        });
    }

    /// Writes the whole document, or the pages in `only`.
    fn export(&mut self, only: Option<Vec<u32>>) {
        self.save_config();
        let session = {
            let mut s = lock(&self.shared);
            let Some(session) = s.session.clone().filter(|_| !s.exporting) else {
                return;
            };
            s.exporting = true;
            let pages = only.as_ref().map_or(session.pages.len(), Vec::len);
            s.info(format!("Đang xuất {pages} trang..."));
            session
        };
        let (cfg, out) = (self.cfg.clone(), self.cfg.output_dir.clone());
        let (shared, ctx) = (self.shared.clone(), self.ctx.clone());
        self.rt.spawn(async move {
            let result = review_ops::export_session(&cfg, &session, &out, only.as_deref()).await;
            let mut s = lock(&shared);
            s.exporting = false;
            match result {
                Ok(report) => {
                    let chosen = |n: &u32| only.as_ref().is_none_or(|pages| pages.contains(n));
                    let images = session.image_pages().iter().filter(|n| chosen(n)).count();
                    let pages = only.as_ref().map_or(session.pages.len(), Vec::len);
                    let name = report
                        .output_html
                        .as_deref()
                        .and_then(Path::file_name)
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    s.info(format!(
                        "Đã xuất {name}: {} trang dịch, {images} trang giữ ảnh gốc.",
                        pages - images
                    ));
                    s.last_html = report.output_html;
                    s.last_pdf = report.output_pdf;
                }
                Err(e) => s.error(e),
            }
            ctx.request_repaint();
        });
    }

    /// Makes sure `key` is loaded or being loaded, and moves finished images to the GPU.
    fn request_image(&mut self, key: ImageKey, section_html: Option<String>) {
        if self.textures.contains_key(&key) {
            return;
        }
        let (generation, pdf, dir) = {
            let mut s = lock(&self.shared);
            if matches!(s.images.get(&key), Some(ImageState::Ready(_))) {
                if let Some(ImageState::Ready(img)) = s.images.remove(&key) {
                    let options = egui::TextureOptions::LINEAR
                        .with_mipmap_mode(Some(egui::TextureFilter::Linear));
                    let texture = self.ctx.load_texture(format!("{key:?}"), img, options);
                    self.textures.insert(key, texture);
                }
                return;
            }
            if s.images.contains_key(&key) {
                return;
            }
            let Some(session) = &s.session else { return };
            let job = (s.generation, session.pdf_path.clone(), session.dir.clone());
            s.images.insert(key.clone(), ImageState::Loading);
            job
        };

        let max_side = self.ctx.input(|i| i.max_texture_side) as u32;
        let (shared, ctx, slot) = (self.shared.clone(), self.ctx.clone(), self.preview_slot.clone());
        self.rt.spawn(async move {
            let path = match &section_html {
                None => review_ops::ensure_original_image(&pdf, &dir, key.page()).await,
                Some(html) => {
                    let _guard = slot.lock().await;
                    let stale = {
                        let mut s = lock(&shared);
                        let stale = s.generation != generation || s.visible_page != key.page();
                        if stale && s.generation == generation {
                            s.images.remove(&key);
                        }
                        stale
                    };
                    if stale {
                        return;
                    }
                    // Vision pages do not use the background, so its absence is no reason to fail.
                    let background = if section_size(html).is_some() {
                        review_ops::ensure_background(&pdf, &dir, key.page()).await
                    } else {
                        Ok(())
                    };
                    match background {
                        Ok(()) => render_section_preview(&dir, key.page(), html).await,
                        Err(e) => Err(e),
                    }
                }
            };
            let state = match path {
                Ok(path) => tokio::task::spawn_blocking(move || load_rgba(&path, max_side))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map_err(|e| e.to_string()))
                    .map(|(w, h, px)| ImageState::Ready(egui::ColorImage::from_rgba_unmultiplied([w, h], &px)))
                    .unwrap_or_else(ImageState::Failed),
                Err(e) => ImageState::Failed(e.to_string()),
            };
            let mut s = lock(&shared);
            if s.generation == generation {
                s.images.insert(key, state);
            }
            ctx.request_repaint();
        });
    }

    /// Key of the preview image the current page needs, requesting whatever is not there yet.
    fn sync_images(&mut self) -> Option<ImageKey> {
        let (generation, total, section) = {
            let mut s = lock(&self.shared);
            s.visible_page = self.page;
            let total = s.session.as_ref().map_or(0, ReviewSession::total_pages);
            let section = s.session.as_ref().and_then(|x| {
                let p = x.page(self.page)?;
                p.exports_translation().then(|| p.translated_section(true))
            });
            (s.generation, total, section)
        };
        if generation != self.seen_generation {
            self.seen_generation = generation;
            self.textures.clear();
            self.page = 1;
            self.scroll = 0.0;
            self.ctx.request_repaint();
            return None;
        }
        if total == 0 {
            return None;
        }
        let page = self.page;
        self.textures.retain(|k, _| k.page().abs_diff(page) <= 1);
        self.request_image(ImageKey::Original(page), None);
        if page < total {
            self.request_image(ImageKey::Original(page + 1), None);
        }
        let html = section?;
        let key = ImageKey::Preview(page, content_hash(html.as_bytes()));
        self.request_image(key.clone(), Some(html));
        Some(key)
    }
}

/// Opens a file or folder the way a double click would.
fn open_in_system(path: &Path) -> std::io::Result<()> {
    // Explorer silently shows "Documents" for relative or missing paths.
    let path = std::path::absolute(path)?;
    if path.extension().is_none() {
        std::fs::create_dir_all(&path)?;
    }
    Command::new("explorer").arg(path).spawn().map(drop)
}

/// Translates `page` and stores the result. Replacing an existing translation can be undone.
async fn translate_and_store(cfg: &AppConfig, shared: &Mutex<Shared>, page: u32) -> Result<String, String> {
    let (snapshot, glossary, pdf, dir) = {
        let s = lock(shared);
        let session = s.session.as_ref().ok_or("chưa mở PDF")?;
        (
            session.page(page).ok_or("không có trang này")?.clone(),
            session.glossary_markdown(),
            session.pdf_path.clone(),
            session.dir.clone(),
        )
    };
    let result = review_ops::translate_page(cfg, &snapshot, &glossary, &pdf, &dir)
        .await
        .map_err(|e| e.to_string())?;
    let mut s = lock(shared);
    if let Some(session) = s.session.as_mut() {
        if snapshot.is_translated() {
            session.apply_change(format!("dịch lại trang {page}"), vec![(page, result.content)], &[]);
        } else if let Some(p) = session.page_mut(page) {
            p.content = result.content;
        }
    }
    s.save_session();
    let tight = s.session.as_ref().and_then(|x| x.page(page)).map(ReviewPage::tight_blocks).unwrap_or_default();
    Ok(if result.missing_blocks.is_empty() {
        if tight.is_empty() {
            format!("Đã dịch trang {page}.")
        } else {
            format!("Đã dịch trang {page}. Đoạn {tight:?} dài hơn khung gốc nên chữ bị thu nhỏ.")
        }
    } else {
        format!("Đã dịch trang {page}, nhưng LLM bỏ sót đoạn {:?} (đang để tiếng gốc).", result.missing_blocks)
    })
}

/// Runs one chat request over its pages and records everything it changed as a single undo step.
async fn chat_job(
    cfg: &AppConfig,
    shared: &Mutex<Shared>,
    ctx: &egui::Context,
    request: &str,
    pages: Vec<Option<u32>>,
) {
    let mut replies: Vec<String> = Vec::new();
    let mut contents = Vec::new();
    let mut diffs = Vec::new();
    let mut terms = Vec::new();
    let mut problem: Option<String> = None;

    for (i, page) in pages.iter().enumerate() {
        let (snapshot, glossary, history, pdf, dir) = {
            let mut s = lock(shared);
            if s.stop_requested && i > 0 {
                problem = Some(format!("Đã dừng sau {i}/{} trang.", pages.len()));
                break;
            }
            if pages.len() > 1 {
                s.info(format!("Chat đang xử lý trang {} ({}/{})...", page.unwrap_or(0), i + 1, pages.len()));
            }
            let Some(session) = &s.session else { return };
            (
                page.and_then(|n| session.page(n).cloned()),
                session.glossary_markdown(),
                // The request itself was already added as the last entry.
                session.chat[..session.chat.len().saturating_sub(1)].to_vec(),
                session.pdf_path.clone(),
                session.dir.clone(),
            )
        };
        ctx.request_repaint();
        let image = match (&snapshot, cfg.layout_mode) {
            (Some(p), LayoutMode::VisionLukaLoop) => {
                review_ops::ensure_original_image(&pdf, &dir, p.number()).await.ok()
            }
            _ => None,
        };
        match review_ops::run_chat(cfg, snapshot.as_ref(), &glossary, &history, request, image.as_deref()).await {
            Ok(ChatOutcome { reply, content, diffs: d, terms: t }) => {
                if !reply.is_empty() {
                    replies.push(reply);
                }
                if let (Some(n), Some(content)) = (page, content) {
                    contents.push((*n, content));
                }
                diffs.extend(d);
                terms.extend(t);
            }
            Err(e) => {
                problem = Some(match page {
                    Some(n) if pages.len() > 1 => format!("Lỗi ở trang {n}, các trang sau chưa xử lý: {e}"),
                    _ => format!("Lỗi: {e}"),
                });
                break;
            }
        }
    }

    let mut s = lock(shared);
    s.chatting = false;
    let Some(session) = s.session.as_mut() else { return };
    let changed_pages = contents.len();
    let change_id = session.apply_change(format!("chat: {}", shorten(request, 60)), contents, &terms);

    let text = if pages.len() == 1 {
        replies.pop().unwrap_or_default()
    } else if changed_pages > 0 {
        format!("Đã sửa {} chỗ trên {changed_pages} trang.", diffs.len())
    } else {
        replies.first().cloned().unwrap_or_default()
    };
    if !text.is_empty() || change_id.is_some() {
        session.chat.push(ChatEntry {
            diffs,
            change_id,
            ..ChatEntry::new(ChatRole::Assistant, text)
        });
    }
    if let Some(problem) = &problem {
        session.chat.push(ChatEntry::new(ChatRole::Error, problem.clone()));
    }
    s.info(match (problem, change_id) {
        (Some(p), _) => p,
        (None, Some(_)) => "Chat đã cập nhật bản dịch.".to_string(),
        (None, None) => "Chat đã trả lời, bản dịch không đổi.".to_string(),
    });
    s.save_session();
}

pub fn shorten(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let cut: String = text.chars().take(max_chars).collect();
    format!("{}…", cut.trim_end())
}

impl eframe::App for TranslateXApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let dropped = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()));
        if let Some(pdf) = dropped {
            self.open_pdf(pdf);
        }

        let preview = self.sync_images();
        let mut actions = Vec::new();
        {
            let shared = self.shared.clone();
            let state = lock(&shared);
            self.draw(ctx, &state, preview.as_ref(), &mut actions);
        }
        for action in actions {
            self.run_action(action);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_config();
    }
}
