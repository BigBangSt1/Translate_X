#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use eframe::egui;
use tokio::sync::mpsc;
use translate_x_core::layout_ir::{
    build_batch_translation_prompt, extract_single_page_ir, parse_batch_translation_reply,
    TransBatchItem,
};
use translate_x_core::llm_client::{ImageInput, LlmClient};
use translate_x_core::pdf_engine::{DefaultPdfEngine, PdfEngine};
use translate_x_core::prompts::{build_theme_head, translation_system_prompt};
use translate_x_core::{AppConfig, LayoutMode, LlmProvider, PipelineEvent, TranslationPipeline};

const CONFIG_FILE: &str = "translate_x_config.json";
const NOTO_SANS_REGULAR: &[u8] = include_bytes!("../assets/fonts/NotoSans-Regular.ttf");

fn configure_vietnamese_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "noto_sans_vi".to_owned(),
        egui::FontData::from_static(NOTO_SANS_REGULAR),
    );
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "noto_sans_vi".to_owned());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push("noto_sans_vi".to_owned());
    ctx.set_fonts(fonts);
}

#[derive(Debug, Clone)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Default)]
struct SharedState {
    // Full pipeline state
    running: bool,
    progress: f32,
    logs: Vec<String>,
    last_html: Option<PathBuf>,
    last_pdf: Option<PathBuf>,

    // Trial page review state
    review_running: bool,
    review_status: String,
    review_page_png: Option<PathBuf>,
    review_translation: String,

    // Chat state
    chat_running: bool,
    chat_messages: Vec<ChatMessage>,
}

struct TranslateXApp {
    cfg: AppConfig,
    pdf_path: Option<PathBuf>,
    total_pages: u32,
    output_dir: PathBuf,
    review_page: u32,
    chat_input: String,
    chat_attach_review: bool,
    state: Arc<Mutex<SharedState>>,
    rt: tokio::runtime::Runtime,
}

impl TranslateXApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_vietnamese_fonts(&cc.egui_ctx);
        let cfg = AppConfig::load(Path::new(CONFIG_FILE)).unwrap_or_default();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("Failed to create tokio runtime");
        Self {
            cfg,
            pdf_path: None,
            total_pages: 0,
            output_dir: PathBuf::from("output"),
            review_page: 1,
            chat_input: String::new(),
            chat_attach_review: true,
            state: Arc::new(Mutex::new(SharedState::default())),
            rt,
        }
    }

    fn select_pdf(&mut self, path: PathBuf) {
        self.total_pages = DefaultPdfEngine::page_count(&path).unwrap_or(0);
        if self.total_pages > 0 {
            self.review_page = self.review_page.clamp(1, self.total_pages);
        } else {
            self.review_page = 1;
        }
        self.pdf_path = Some(path);
    }

    fn start_translation(&mut self) {
        let Some(pdf) = self.pdf_path.clone() else {
            if let Ok(mut s) = self.state.lock() {
                s.logs.push("Vui lòng chọn tệp PDF trước.".to_string());
            }
            return;
        };

        let _ = self.cfg.save(Path::new(CONFIG_FILE));
        let cfg = self.cfg.clone();
        let out_dir = self.output_dir.clone();
        let state = Arc::clone(&self.state);

        if let Ok(mut s) = state.lock() {
            s.running = true;
            s.progress = 0.0;
            s.logs.clear();
            s.last_html = None;
            s.last_pdf = None;
            s.logs.push(format!("Bắt đầu dịch: {}", pdf.display()));
        }

        let (tx, mut rx) = mpsc::unbounded_channel::<PipelineEvent>();
        let state_logs = Arc::clone(&state);
        self.rt.spawn(async move {
            while let Some(ev) = rx.recv().await {
                if let Ok(mut s) = state_logs.lock() {
                    s.progress = ev.progress;
                    s.logs.push(ev.message);
                }
            }
        });

        self.rt.spawn(async move {
            let pipeline = TranslationPipeline::new(cfg);
            let res = pipeline.run(&pdf, &out_dir, Some(tx)).await;
            if let Ok(mut s) = state.lock() {
                s.running = false;
                match res {
                    Ok(report) => {
                        s.progress = 1.0;
                        s.last_html = report.output_html.clone();
                        s.last_pdf = report.output_pdf.clone();
                        s.logs.push(format!(
                            "HOÀN TẤT — Ảnh: {}, Bảng: {}, Auto-QA: {}",
                            report.embedded_images,
                            report.tables,
                            if report.passed { "ĐẠT" } else { "LỖI" }
                        ));
                    }
                    Err(e) => {
                        s.logs.push(format!("LỖI: {e}"));
                    }
                }
            }
        });
    }

    fn start_trial_review(&mut self) {
        let Some(pdf) = self.pdf_path.clone() else {
            if let Ok(mut s) = self.state.lock() {
                s.review_status = "Vui lòng chọn tệp PDF trước khi dịch thử.".to_string();
            }
            return;
        };

        let _ = self.cfg.save(Path::new(CONFIG_FILE));
        let cfg = self.cfg.clone();
        let page = self.review_page.max(1);
        let preview_dir = self.output_dir.join("work_review");
        let state = Arc::clone(&self.state);

        if let Ok(mut s) = state.lock() {
            s.review_running = true;
            s.review_status = format!("Đang render & dịch thử trang {page}...");
            s.review_translation.clear();
            s.review_page_png = None;
        }

        self.rt.spawn(async move {
            let res: Result<(Option<PathBuf>, String), String> = async {
                cfg.validate().map_err(|e| e.to_string())?;
                match cfg.layout_mode {
                    LayoutMode::TokenSaver => {
                        let pdf_owned = pdf.clone();
                        let page_ir =
                            tokio::task::spawn_blocking(move || extract_single_page_ir(&pdf_owned, page))
                                .await
                                .map_err(|e| e.to_string())?
                                .map_err(|e| e.to_string())?;

                        if page_ir.blocks.is_empty() {
                            return Err("Trang này không có lớp chữ (có thể là PDF scan). Hãy chuyển sang chế độ Vision đầy đủ.".to_string());
                        }
                        let items: Vec<TransBatchItem> = page_ir
                            .blocks
                            .iter()
                            .map(|b| TransBatchItem {
                                id: b.id,
                                text: b.text.clone(),
                            })
                            .collect();
                        let client = LlmClient::new(cfg).map_err(|e| e.to_string())?;
                        let prompt = build_batch_translation_prompt(&items, "");
                        let raw = client
                            .generate(
                                "Bạn là chuyên gia dịch thuật Anh–Việt học thuật. Chỉ trả về mảng JSON hợp lệ.",
                                &prompt,
                                &[],
                            )
                            .await
                            .map_err(|e| e.to_string())?;
                        let replies = parse_batch_translation_reply(&raw).map_err(|e| e.to_string())?;
                        let joined = replies
                            .into_iter()
                            .map(|r| r.vi)
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        // Still render PNG locally (0 tokens) so user can click "Ảnh gốc"
                        let png = DefaultPdfEngine::new()
                            .render_pages(&pdf, &preview_dir, &[page], 1.8)
                            .await
                            .ok()
                            .and_then(|v| v.into_iter().next());
                        Ok((png, joined))
                    }
                    LayoutMode::VisionLukaLoop => {
                        let engine = DefaultPdfEngine::new();
                        let rendered = engine
                            .render_pages(&pdf, &preview_dir, &[page], 2.0)
                            .await
                            .map_err(|e| e.to_string())?;
                        let page_png = rendered
                            .into_iter()
                            .next()
                            .ok_or_else(|| format!("Không tìm thấy trang {page} trong PDF."))?;

                        let img = ImageInput::from_file(&page_png).map_err(|e| e.to_string())?;
                        let client = LlmClient::new(cfg).map_err(|e| e.to_string())?;
                        let sys = translation_system_prompt();
                        let user = format!(
                            "Đây là bản DỊCH THỬ cho trang {page} để người dùng kiểm tra chất lượng dịch và thuật ngữ.\n\
                            Hãy dịch sát nghĩa 100% nội dung trên ảnh sang tiếng Việt theo đúng quy tắc si_translation.md, \
                            bọc trong <!-- p:{page} --> ... <!-- /p:{page} -->."
                        );
                        let text = client
                            .generate(&sys, &user, &[img])
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok((Some(page_png), text))
                    }
                }
            }
            .await;

            if let Ok(mut s) = state.lock() {
                s.review_running = false;
                match res {
                    Ok((png, text)) => {
                        s.review_page_png = png;
                        s.review_translation = text;
                        s.review_status = format!("Đã dịch thử xong trang {page}.");
                    }
                    Err(e) => {
                        s.review_status = format!("LỖI: {e}");
                    }
                }
            }
        });
    }

    fn export_review_html(&self, translation: &str) {
        let preview_dir = self.output_dir.join("work_review");
        let _ = std::fs::create_dir_all(&preview_dir);
        let html_path = preview_dir.join(format!("review_page_{}.html", self.review_page));
        let escaped = translation
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('\n', "<br>\n");
        let has_latex = translation.contains("\\(") || translation.contains("\\[");
        let head = build_theme_head(&format!("review_page_{}", self.review_page), has_latex);
        let body = format!(
            "{head}\n<body>\n<section id=\"pdf-page-{}\" class=\"pdf-page\" data-page=\"{}\">\n<h2>Bản dịch thử — Trang {}</h2>\n<div style=\"margin-top: 12px;\">{escaped}</div>\n</section>\n</body>\n</html>\n",
            self.review_page, self.review_page, self.review_page
        );
        if std::fs::write(&html_path, body).is_ok() {
            Self::open_path(&html_path);
        }
    }

    fn send_chat(&mut self) {
        let user_msg = self.chat_input.trim().to_string();
        if user_msg.is_empty() {
            return;
        }
        self.chat_input.clear();
        let _ = self.cfg.save(Path::new(CONFIG_FILE));

        let (review_png, review_text) = {
            let mut s = self.state.lock().unwrap();
            s.chat_messages.push(ChatMessage {
                role: "Bạn".to_string(),
                content: user_msg.clone(),
            });
            s.chat_running = true;
            if self.chat_attach_review {
                (s.review_page_png.clone(), s.review_translation.clone())
            } else {
                (None, String::new())
            }
        };

        let cfg = self.cfg.clone();
        let page = self.review_page;
        let state = Arc::clone(&self.state);

        self.rt.spawn(async move {
            let res: Result<String, String> = async {
                cfg.validate().map_err(|e| e.to_string())?;
                let mut images = Vec::new();
                if let Some(png) = review_png {
                    if png.exists() {
                        images.push(ImageInput::from_file(&png).map_err(|e| e.to_string())?);
                    }
                }
                let client = LlmClient::new(cfg).map_err(|e| e.to_string())?;
                let sys = "Bạn là trợ lý dịch thuật học thuật song ngữ Anh-Việt của ứng dụng Translate_X. \
                    Trả lời ngắn gọn, rõ ràng, sát nghĩa bằng tiếng Việt.";
                let prompt = if !review_text.is_empty() {
                    format!(
                        "Ngữ cảnh — Bản dịch thử hiện tại của trang {page}:\n{review_text}\n\n\
                        Câu hỏi / yêu cầu của người dùng:\n{user_msg}"
                    )
                } else {
                    user_msg
                };
                client
                    .generate(sys, &prompt, &images)
                    .await
                    .map_err(|e| e.to_string())
            }
            .await;

            if let Ok(mut s) = state.lock() {
                s.chat_running = false;
                let reply = match res {
                    Ok(t) => t,
                    Err(e) => format!("LỖI: {e}"),
                };
                s.chat_messages.push(ChatMessage {
                    role: "AI".to_string(),
                    content: reply,
                });
            }
        });
    }

    fn open_path(path: &Path) {
        let _ = Command::new("cmd")
            .args(["/C", "start", "", &path.to_string_lossy()])
            .spawn();
    }
}

impl eframe::App for TranslateXApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let (
            running,
            progress,
            logs,
            last_html,
            last_pdf,
            review_running,
            review_status,
            review_png,
            review_text,
            chat_running,
            chat_msgs,
        ) = {
            let s = self.state.lock().unwrap();
            (
                s.running,
                s.progress,
                s.logs.clone(),
                s.last_html.clone(),
                s.last_pdf.clone(),
                s.review_running,
                s.review_status.clone(),
                s.review_page_png.clone(),
                s.review_translation.clone(),
                s.chat_running,
                s.chat_messages.clone(),
            )
        };

        // 1. TOP BAR — Title + PDF Picker + Output Folder
        egui::TopBottomPanel::top("top_bar")
            .resizable(false)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.strong("Translate_X");
                    ui.separator();

                    if ui.button("Chọn PDF...").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("PDF", &["pdf"])
                            .pick_file()
                        {
                            self.select_pdf(p);
                        }
                    }
                    match &self.pdf_path {
                        Some(p) => {
                            let name = p
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("file.pdf");
                            let pages_txt = if self.total_pages > 0 {
                                format!(" ({} trang)", self.total_pages)
                            } else {
                                String::new()
                            };
                            ui.label(format!("{name}{pages_txt}"))
                                .on_hover_text(p.display().to_string());
                        }
                        None => {
                            ui.weak("Chưa chọn tệp PDF");
                        }
                    }

                    ui.separator();
                    if ui.button("Thư mục lưu...").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            self.output_dir = d;
                        }
                    }
                    ui.label(self.output_dir.display().to_string());
                });
                ui.add_space(4.0);
            });

        // 2. LEFT PANEL — Config + Full Translation Controls + Logs
        egui::SidePanel::left("left_panel")
            .default_width(300.0)
            .min_width(260.0)
            .max_width(400.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.strong("Cấu hình & Dịch toàn bộ");
                ui.separator();

                ui.label("Chế độ bố cục:");
                egui::ComboBox::from_id_salt("mode_combo")
                    .width(ui.available_width())
                    .selected_text(match self.cfg.layout_mode {
                        LayoutMode::TokenSaver => "Tiết kiệm token (BabelDOC — 0 token bố cục)",
                        LayoutMode::VisionLukaLoop => "Vision đầy đủ (Luka-Loop — PDF scan)",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.cfg.layout_mode,
                            LayoutMode::TokenSaver,
                            "Tiết kiệm token (BabelDOC — 0 token bố cục)",
                        );
                        ui.selectable_value(
                            &mut self.cfg.layout_mode,
                            LayoutMode::VisionLukaLoop,
                            "Vision đầy đủ (Luka-Loop — PDF scan)",
                        );
                    });

                ui.label("Nhà cung cấp:");
                egui::ComboBox::from_id_salt("provider_combo")
                    .width(ui.available_width())
                    .selected_text(match self.cfg.provider {
                        LlmProvider::Gemini => "Gemini API",
                        LlmProvider::OpenRouter => "OpenRouter (đa model Vision)",
                        LlmProvider::OpenAiCompatible => "OpenAI / Ollama / DeepSeek",
                    })
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_value(
                                &mut self.cfg.provider,
                                LlmProvider::Gemini,
                                "Gemini API",
                            )
                            .clicked()
                        {
                            self.cfg.base_url =
                                "https://generativelanguage.googleapis.com/v1beta".to_string();
                            self.cfg.model = "gemini-2.5-flash".to_string();
                        }
                        if ui
                            .selectable_value(
                                &mut self.cfg.provider,
                                LlmProvider::OpenRouter,
                                "OpenRouter (đa model Vision)",
                            )
                            .clicked()
                        {
                            self.cfg.base_url = "https://openrouter.ai/api/v1".to_string();
                            self.cfg.model = "google/gemini-2.5-flash".to_string();
                        }
                        if ui
                            .selectable_value(
                                &mut self.cfg.provider,
                                LlmProvider::OpenAiCompatible,
                                "OpenAI / Ollama / DeepSeek",
                            )
                            .clicked()
                        {
                            self.cfg.base_url = "https://api.openai.com/v1".to_string();
                            self.cfg.model = "gpt-4o".to_string();
                        }
                    });

                ui.label("API Key:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.cfg.api_key)
                        .password(true)
                        .desired_width(f32::INFINITY),
                );
                ui.label("Base URL:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.cfg.base_url)
                        .desired_width(f32::INFINITY),
                );
                ui.label("Model:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.cfg.model)
                        .desired_width(f32::INFINITY),
                );

                ui.add_space(4.0);
                ui.checkbox(&mut self.cfg.export_pdf, "Xuất thêm PDF (Edge headless)");
                ui.checkbox(
                    &mut self.cfg.translate_figures,
                    "Dịch nhãn chữ trong ảnh (2.5)",
                );
                ui.checkbox(&mut self.cfg.clean_work_dir, "Tự dọn thư mục tạm work/");

                ui.horizontal(|ui| {
                    ui.label("DPI:");
                    ui.add(egui::DragValue::new(&mut self.cfg.dpi).range(72..=400));
                    ui.label("Trang/khúc:");
                    ui.add(egui::DragValue::new(&mut self.cfg.max_chunk_pages).range(5..=50));
                });

                ui.add_space(6.0);
                if ui
                    .add_enabled(
                        !running,
                        egui::Button::new("Bắt đầu dịch toàn bộ")
                            .min_size(egui::vec2(ui.available_width(), 32.0)),
                    )
                    .clicked()
                {
                    self.start_translation();
                }

                ui.add_space(4.0);
                ui.add(egui::ProgressBar::new(progress).show_percentage());

                ui.horizontal_wrapped(|ui| {
                    if let Some(h) = &last_html {
                        if ui.button("Mở HTML").clicked() {
                            Self::open_path(h);
                        }
                    }
                    if let Some(p) = &last_pdf {
                        if ui.button("Mở PDF").clicked() {
                            Self::open_path(p);
                        }
                    }
                    if ui.button("Mở thư mục").clicked() {
                        Self::open_path(&self.output_dir);
                    }
                });

                ui.separator();
                ui.strong("Nhật ký");
                egui::ScrollArea::vertical()
                    .id_salt("logs_scroll")
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for line in &logs {
                            ui.label(line);
                        }
                    });
            });

        // 3. RIGHT PANEL — Always-visible Chat Panel
        egui::SidePanel::right("right_chat_panel")
            .default_width(340.0)
            .min_width(260.0)
            .max_width(520.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.strong("Khung chat AI");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Xóa").clicked() {
                            if let Ok(mut s) = self.state.lock() {
                                s.chat_messages.clear();
                            }
                        }
                    });
                });
                ui.checkbox(
                    &mut self.chat_attach_review,
                    format!("Đính kèm trang review {}", self.review_page),
                );
                ui.separator();

                let input_area_height = 68.0;
                let scroll_height = (ui.available_height() - input_area_height).max(120.0);

                egui::ScrollArea::vertical()
                    .id_salt("chat_scroll")
                    .max_height(scroll_height)
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if chat_msgs.is_empty() {
                            ui.weak(
                                "Hỏi AI về câu chữ, thuật ngữ hoặc công thức của trang đang review.",
                            );
                        }
                        for msg in &chat_msgs {
                            ui.group(|ui| {
                                ui.set_width(ui.available_width());
                                ui.strong(&msg.role);
                                ui.label(&msg.content);
                            });
                            ui.add_space(4.0);
                        }
                        if chat_running {
                            ui.weak("Đang trả lời...");
                        }
                    });

                ui.separator();
                ui.horizontal(|ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.chat_input)
                            .hint_text("Nhập câu hỏi rồi Enter...")
                            .desired_width((ui.available_width() - 62.0).max(100.0)),
                    );
                    let enter_pressed =
                        resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui
                        .add_enabled(!chat_running, egui::Button::new("Gửi"))
                        .clicked()
                        || (enter_pressed && !chat_running)
                    {
                        self.send_chat();
                    }
                });
            });

        // 4. CENTER PANEL — Always-visible Trial Page Review
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.strong("Review dịch thử");
                ui.separator();
                let max_page = self.total_pages.max(1);
                ui.label("Trang:");
                ui.add(
                    egui::DragValue::new(&mut self.review_page)
                        .range(1..=max_page)
                        .speed(0.2),
                );
                if self.total_pages > 0 {
                    ui.label(format!("/ {}", self.total_pages));
                }
                if ui
                    .add_enabled(!review_running, egui::Button::new("Dịch thử trang này"))
                    .clicked()
                {
                    self.start_trial_review();
                }
                if let Some(png) = &review_png {
                    if ui.button("Ảnh gốc").clicked() {
                        Self::open_path(png);
                    }
                }
                if !review_text.is_empty() && ui.button("Xem HTML").clicked() {
                    self.export_review_html(&review_text);
                }
            });

            if !review_status.is_empty() {
                ui.label(&review_status);
            }
            ui.separator();

            let mut editable = review_text.clone();
            egui::ScrollArea::vertical()
                .id_salt("review_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut editable)
                            .hint_text("Chọn tệp PDF ở thanh trên, chọn số trang rồi bấm \"Dịch thử trang này\" để xem trước chất lượng dịch.")
                            .desired_width(f32::INFINITY)
                            .desired_rows(30),
                    );
                });
        });

        if running || review_running || chat_running {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 760.0])
            .with_min_inner_size([920.0, 600.0])
            .with_title("Translate_X — Dịch PDF Giữ Bố Cục"),
        ..Default::default()
    };
    eframe::run_native(
        "Translate_X",
        options,
        Box::new(|cc| Ok(Box::new(TranslateXApp::new(cc)))),
    )
}
