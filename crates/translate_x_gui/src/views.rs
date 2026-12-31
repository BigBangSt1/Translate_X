//! Drawing only: reads the shared state and reports what the user asked for.

use eframe::egui::{self, Color32, RichText};
use translate_x_core::review::{ChatEntry, ChatRole, PageDecision, ReviewPage, ReviewSession};
use translate_x_core::review_ops::{page_ranges, parse_page_list};
use translate_x_core::{LayoutMode, LlmProvider, ENV_FILE};

use crate::app::{shorten, Action, ExportScope, ImageKey, ImageState, Shared, TranslateXApp};

const ZOOM_STEPS: [f32; 6] = [1.0, 1.25, 1.5, 2.0, 2.5, 3.0];
const MAX_DIFFS_SHOWN: usize = 4;

impl TranslateXApp {
    pub fn draw(
        &mut self,
        ctx: &egui::Context,
        s: &Shared,
        preview: Option<&ImageKey>,
        actions: &mut Vec<Action>,
    ) {
        self.top_bar(ctx, s, actions);
        status_bar(ctx, s, actions);
        if let Some(session) = &s.session {
            self.page_list(ctx, s, session, actions);
            self.chat_panel(ctx, s, session, actions);
        }
        egui::CentralPanel::default().show(ctx, |ui| match &s.session {
            Some(session) => self.review(ui, s, session, preview, actions),
            None => {
                let error = s.status_is_error.then_some(s.status.as_str());
                empty_state(ui, s.opening, error, actions)
            }
        });
        self.settings_window(ctx, s, actions);
        if let Some(session) = &s.session {
            self.translate_pages_window(ctx, s, session, actions);
            self.export_window(ctx, s, session, actions);
        }
        self.page_shortcuts(ctx, actions);
    }

    fn page_shortcuts(&self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        // Buttons keep the focus after a click, so only real text input blocks the shortcuts.
        let typing = self.show_settings || self.show_export || self.show_translate_pages;
        if typing || ctx.memory(|m| m.has_focus(chat_text_id())) {
            return;
        }
        ctx.input(|i| {
            if i.key_pressed(egui::Key::PageDown) {
                actions.push(Action::GoTo(self.page + 1));
            }
            if i.key_pressed(egui::Key::PageUp) {
                actions.push(Action::GoTo(self.page.saturating_sub(1)));
            }
        });
    }

    fn top_bar(&mut self, ctx: &egui::Context, s: &Shared, actions: &mut Vec<Action>) {
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!s.busy(), egui::Button::new("Mở PDF...")).clicked() {
                    actions.push(Action::PickPdf);
                }
                if let Some(session) = &s.session {
                    let name = session
                        .pdf_path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    ui.strong(shorten(&name, 36))
                        .on_hover_text(session.pdf_path.display().to_string());
                    ui.separator();
                    self.page_navigation(ui, session.total_pages(), actions);
                    ui.separator();
                    translate_remaining_button(ui, s, session, actions);
                    self.translate_pages_button(ui, s);
                    ui.separator();
                    self.export_button(ui, s, session);
                    if ui
                        .button("Xem trên web")
                        .on_hover_text("Mở trang đang xem trong trình duyệt: bản gốc và bản dịch cạnh nhau, không cần xuất tệp")
                        .clicked()
                    {
                        actions.push(Action::ViewOnWeb(self.page));
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.selectable_label(self.show_settings, "Cài đặt").clicked() {
                        self.show_settings = !self.show_settings;
                    }
                    if s.session.is_some() {
                        ui.separator();
                        self.zoom_controls(ui);
                    }
                });
            });
            ui.add_space(5.0);
        });
    }

    fn page_navigation(&self, ui: &mut egui::Ui, total: u32, actions: &mut Vec<Action>) {
        if ui
            .add_enabled(self.page > 1, egui::Button::new("<"))
            .on_hover_text("Trang trước (Page Up)")
            .clicked()
        {
            actions.push(Action::GoTo(self.page - 1));
        }
        let mut page = self.page;
        ui.label("Trang");
        if ui.add(egui::DragValue::new(&mut page).range(1..=total).speed(0.1)).changed() {
            actions.push(Action::GoTo(page));
        }
        ui.label(format!("/ {total}"));
        if ui
            .add_enabled(self.page < total, egui::Button::new(">"))
            .on_hover_text("Trang sau (Page Down)")
            .clicked()
        {
            actions.push(Action::GoTo(self.page + 1));
        }
    }

    /// Laid out right-to-left.
    fn zoom_controls(&mut self, ui: &mut egui::Ui) {
        let larger = ZOOM_STEPS.iter().copied().find(|z| *z > self.zoom + 0.01);
        let smaller = ZOOM_STEPS.iter().rev().copied().find(|z| *z < self.zoom - 0.01);
        if ui.add_enabled(larger.is_some(), egui::Button::new("+")).on_hover_text("Phóng to").clicked() {
            self.zoom = larger.unwrap_or(self.zoom);
        }
        ui.label(format!("{:.0}%", self.zoom * 100.0))
            .on_hover_text("100% = vừa chiều rộng khung");
        if ui.add_enabled(smaller.is_some(), egui::Button::new("−")).on_hover_text("Thu nhỏ").clicked() {
            self.zoom = smaller.unwrap_or(self.zoom);
        }
    }

    fn page_list(
        &self,
        ctx: &egui::Context,
        s: &Shared,
        session: &ReviewSession,
        actions: &mut Vec<Action>,
    ) {
        egui::SidePanel::left("page_list")
            .resizable(false)
            .exact_width(118.0)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                let row_height = 24.0;
                egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(
                    ui,
                    row_height,
                    session.pages.len(),
                    |ui, rows| {
                        for page in &session.pages[rows] {
                            let n = page.number();
                            let (label, color) = page_status(ui, page, s.translating_page == Some(n));
                            let text = RichText::new(format!("{n}   {label}")).color(color);
                            let row = egui::Button::new(text)
                                .frame(n == self.page)
                                .min_size(egui::vec2(ui.available_width(), row_height - 4.0));
                            if ui.add(row).clicked() {
                                actions.push(Action::GoTo(n));
                            }
                        }
                    },
                );
            });
    }

    fn review(
        &mut self,
        ui: &mut egui::Ui,
        s: &Shared,
        session: &ReviewSession,
        preview: Option<&ImageKey>,
        actions: &mut Vec<Action>,
    ) {
        let Some(page) = session.page(self.page) else { return };
        let original = ImageKey::Original(self.page);
        ui.columns(2, |cols| {
            cols[0].horizontal(|ui| {
                ui.strong("Trang gốc");
                // Same height as the header with buttons, so both pages start level.
                ui.add_visible(false, egui::Button::new(" "));
            });
            cols[0].add_space(2.0);
            self.image_pane(&mut cols[0], s, "original", &original, actions);

            translation_header(&mut cols[1], s, page, actions);
            cols[1].add_space(2.0);
            let ui = &mut cols[1];
            if s.translating_page == Some(self.page) {
                centered(ui, |ui| {
                    ui.spinner();
                    ui.label("Đang dịch trang này...");
                });
            } else if page.decision == PageDecision::KeepOriginal {
                self.image_pane(ui, s, "translated", &original, actions);
            } else if let Some(key) = preview {
                if let Some(ImageState::Failed(e)) = s.images.get(key) {
                    text_fallback(ui, page, e, key, actions);
                } else {
                    self.image_pane(ui, s, "translated", key, actions);
                }
            } else {
                centered(ui, |ui| {
                    ui.label("Trang này chưa dịch.");
                    note(ui, "Nếu để nguyên như vậy, khi xuất sẽ dùng ảnh trang gốc.");
                    ui.add_space(8.0);
                    let button = egui::Button::new("Dịch trang này").min_size(egui::vec2(150.0, 32.0));
                    if ui.add_enabled(!s.translating() && !s.chatting, button).clicked() {
                        actions.push(Action::TranslatePage(page.number()));
                    }
                });
            }
        });
    }

    /// One scrollable page image. Both panes share `self.scroll`, so they move together.
    fn image_pane(
        &mut self,
        ui: &mut egui::Ui,
        s: &Shared,
        id: &str,
        key: &ImageKey,
        actions: &mut Vec<Action>,
    ) {
        let Some(texture) = self.textures.get(key) else {
            centered(ui, |ui| match s.images.get(key) {
                Some(ImageState::Failed(e)) => {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                    if ui.button("Thử lại").clicked() {
                        actions.push(Action::RetryImage(key.clone()));
                    }
                }
                _ => {
                    ui.spinner();
                }
            });
            return;
        };
        let view = ui.available_size();
        let size = {
            let width = (view.x - 14.0) * self.zoom;
            let px = texture.size_vec2();
            egui::vec2(width, width * px.y / px.x.max(1.0))
        };
        let max_offset = (size.y - view.y).max(0.0);
        let wanted = self.scroll * max_offset;
        let output = egui::ScrollArea::both()
            .id_salt(id)
            .auto_shrink([false, false])
            .vertical_scroll_offset(wanted)
            .show(ui, |ui| {
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                egui::Image::new((texture.id(), size)).paint_at(ui, rect);
                // Outline the sheet: white paper is hard to tell from the light background.
                let outline = ui.visuals().widgets.noninteractive.bg_stroke;
                ui.painter().rect_stroke(rect.shrink(0.5), 0.0, outline);
            });
        let offset = output.state.offset.y;
        if max_offset > 0.0 && (offset - wanted).abs() > 0.5 {
            self.scroll = (offset / max_offset).clamp(0.0, 1.0);
            ui.ctx().request_repaint();
        }
    }

    fn chat_panel(
        &mut self,
        ctx: &egui::Context,
        s: &Shared,
        session: &ReviewSession,
        actions: &mut Vec<Action>,
    ) {
        egui::SidePanel::right("chat_panel")
            .default_width(330.0)
            .width_range(270.0..=560.0)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.strong("Chat sửa bản dịch");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(!s.chatting && !session.chat.is_empty(), egui::Button::new("Xóa chat"))
                            .on_hover_text("Chỉ xóa tin nhắn, không đổi bản dịch")
                            .clicked()
                        {
                            actions.push(Action::ClearChat);
                        }
                        if let Some(change) = session.last_change() {
                            if ui
                                .add_enabled(!s.chatting, egui::Button::new("Hoàn tác"))
                                .on_hover_text(&change.label)
                                .clicked()
                            {
                                actions.push(Action::Undo);
                            }
                        }
                    });
                });
                if !session.terms.is_empty() {
                    egui::CollapsingHeader::new(format!("Thuật ngữ đã chốt ({})", session.terms.len()))
                        .show(ui, |ui| {
                            for term in &session.terms {
                                ui.label(format!("{} → {}", term.source, term.target));
                            }
                        });
                }
                ui.separator();

                egui::TopBottomPanel::bottom("chat_input_panel")
                    .show_separator_line(false)
                    .frame(egui::Frame::none())
                    .show_inside(ui, |ui| self.chat_input(ui, s, actions));

                egui::ScrollArea::vertical()
                    .id_salt("chat_scroll")
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if session.chat.is_empty() {
                            note(
                                ui,
                                "Gõ yêu cầu sửa bản dịch. Ví dụ:\n\
                                 • đoạn 2 viết gọn lại\n\
                                 • đoạn 5 để nguyên tiếng Anh\n\
                                 • dịch \"model\" là \"mô hình\"\n\n\
                                 Số đoạn nằm ở lề trái của trang dịch.",
                            );
                        }
                        let undoable = session.last_change().map(|c| c.id).filter(|_| !s.chatting);
                        for entry in &session.chat {
                            chat_entry(ui, entry, undoable, actions);
                            ui.add_space(4.0);
                        }
                        if s.chatting {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                note(ui, "Đang xử lý...");
                            });
                        }
                    });
            });
    }

    fn chat_input(&mut self, ui: &mut egui::Ui, s: &Shared, actions: &mut Vec<Action>) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Áp dụng cho:");
            ui.radio_value(&mut self.chat_whole_document, false, "Trang này");
            ui.radio_value(&mut self.chat_whole_document, true, "Cả tài liệu")
                .on_hover_text("Gọi LLM một lần cho mỗi trang đã dịch");
        });
        let id = chat_text_id();
        // Enter sends, Shift+Enter starts a new line. Must be taken before the editor sees it.
        let enter = ui.memory(|m| m.has_focus(id))
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        ui.add(
            egui::TextEdit::multiline(&mut self.chat_input)
                .id(id)
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .hint_text("Nhập yêu cầu rồi Enter (Shift+Enter để xuống dòng)"),
        );
        // A page being translated has nothing stable to edit yet.
        let page_busy = s.translating_page == Some(self.page)
            || (s.translating() && s.batch.is_none())
            || (s.batch.is_some() && self.chat_whole_document);
        let can_send = !s.chatting && !page_busy && !self.chat_input.trim().is_empty();
        ui.horizontal(|ui| {
            let clicked = ui.add_enabled(can_send, egui::Button::new("Gửi")).clicked();
            if can_send && (clicked || enter) {
                actions.push(Action::SendChat);
            }
            if s.chatting && s.batch.is_none() && self.chat_whole_document && ui.button("Dừng").clicked() {
                actions.push(Action::StopChat);
            }
        });
        ui.add_space(4.0);
    }

    fn settings_window(&mut self, ctx: &egui::Context, s: &Shared, actions: &mut Vec<Action>) {
        let mut open = self.show_settings;
        egui::Window::new("Cài đặt")
            .open(&mut open)
            .default_width(440.0)
            .anchor(egui::Align2::RIGHT_TOP, [-12.0, 44.0])
            .show(ctx, |ui| {
                ui.label("Chế độ bố cục:");
                egui::ComboBox::from_id_salt("mode_combo")
                    .width(ui.available_width())
                    .selected_text(mode_label(self.cfg.layout_mode))
                    .show_ui(ui, |ui| {
                        for mode in [LayoutMode::TokenSaver, LayoutMode::VisionLukaLoop] {
                            ui.selectable_value(&mut self.cfg.layout_mode, mode, mode_label(mode));
                        }
                    });
                if self.cfg.layout_mode == LayoutMode::TokenSaver {
                    ui.checkbox(&mut self.cfg.check_scans_with_image, "Trang scan: gửi kèm ảnh để sửa ký hiệu")
                        .on_hover_text("Tốn thêm token. Bỏ chọn nếu model chỉ đọc được chữ.");
                }

                ui.label("Nhà cung cấp:");
                egui::ComboBox::from_id_salt("provider_combo")
                    .width(ui.available_width())
                    .selected_text(provider_defaults(self.cfg.provider).0)
                    .show_ui(ui, |ui| {
                        for provider in [
                            LlmProvider::Gemini,
                            LlmProvider::OpenRouter,
                            LlmProvider::OpenAiCompatible,
                        ] {
                            let selected = self.cfg.provider == provider;
                            if ui.selectable_label(selected, provider_defaults(provider).0).clicked() {
                                actions.push(Action::PickProvider(provider));
                            }
                        }
                    });

                ui.label("API Key:");
                let key_field = ui.add(
                    egui::TextEdit::singleline(&mut self.cfg.api_key)
                        .password(true)
                        .desired_width(f32::INFINITY),
                );
                if key_field.lost_focus() {
                    actions.push(Action::SaveConfig);
                }
                let variable = self.cfg.provider.key_variable();
                note(ui, format!("Lưu trong tệp {ENV_FILE} với tên {variable}."));
                ui.label("Base URL:");
                ui.add(egui::TextEdit::singleline(&mut self.cfg.base_url).desired_width(f32::INFINITY));
                ui.label("Model:");
                ui.add(egui::TextEdit::singleline(&mut self.cfg.model).desired_width(f32::INFINITY));

                ui.separator();
                ui.checkbox(&mut self.cfg.export_pdf, "Xuất thêm PDF (dùng Edge hoặc Chrome)");
                ui.horizontal(|ui| {
                    ui.label("Thư mục lưu:");
                    if ui.button("Chọn...").clicked() {
                        actions.push(Action::PickOutputDir);
                    }
                    if ui.button("Mở").clicked() {
                        actions.push(Action::OpenPath(self.cfg.output_dir.clone()));
                    }
                });
                note(ui, self.cfg.output_dir.display().to_string());

                ui.separator();
                egui::CollapsingHeader::new("Nhật ký").show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(180.0)
                        .stick_to_bottom(true)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for line in &s.logs {
                                ui.label(line);
                            }
                        });
                });
            });
        self.show_settings = open;
    }
}

fn chat_text_id() -> egui::Id {
    egui::Id::new("chat_text")
}

fn mode_label(mode: LayoutMode) -> &'static str {
    match mode {
        LayoutMode::TokenSaver => "Tiết kiệm token (giữ bố cục gốc, chỉ gửi chữ)",
        LayoutMode::VisionLukaLoop => "Vision (PDF scan không có lớp chữ)",
    }
}

/// Label, default base URL and default model.
pub(crate) fn provider_defaults(provider: LlmProvider) -> (&'static str, &'static str, &'static str) {
    match provider {
        LlmProvider::Gemini => (
            "Gemini API",
            "https://generativelanguage.googleapis.com/v1beta",
            "gemini-2.5-flash",
        ),
        LlmProvider::OpenRouter => (
            "OpenRouter (đa model Vision)",
            "https://openrouter.ai/api/v1",
            "google/gemini-2.5-flash",
        ),
        LlmProvider::OpenAiCompatible => (
            "OpenAI / Ollama / DeepSeek",
            "https://api.openai.com/v1",
            "gpt-4o",
        ),
    }
}

fn page_status(ui: &egui::Ui, page: &ReviewPage, translating: bool) -> (&'static str, Color32) {
    let dark = ui.visuals().dark_mode;
    let pick = |light: Color32, on_dark: Color32| if dark { on_dark } else { light };
    if translating {
        ("đang dịch", pick(Color32::from_rgb(180, 83, 9), Color32::from_rgb(251, 191, 36)))
    } else if page.decision == PageDecision::KeepOriginal {
        ("giữ gốc", pick(Color32::from_rgb(29, 78, 216), Color32::from_rgb(147, 197, 253)))
    } else if page.is_translated() {
        ("đã dịch", pick(Color32::from_rgb(21, 128, 61), Color32::from_rgb(134, 239, 172)))
    } else {
        ("chưa dịch", secondary_color(ui))
    }
}

fn translate_remaining_button(
    ui: &mut egui::Ui,
    s: &Shared,
    session: &ReviewSession,
    actions: &mut Vec<Action>,
) {
    if s.translating() {
        let can_stop = s.stop_translation.as_ref().is_some_and(|stop| !*stop.borrow());
        if ui
            .add_enabled(can_stop, egui::Button::new("Dừng dịch"))
            .on_hover_text("Bỏ trang đang dịch dở; các trang đã dịch xong được giữ")
            .clicked()
        {
            actions.push(Action::StopTranslation);
        }
        return;
    }
    let pending = session.pending_pages().len();
    let button = egui::Button::new(if pending == 0 {
        "Đã xử lý hết các trang".to_string()
    } else {
        format!("Dịch {pending} trang còn lại")
    });
    if ui
        .add_enabled(pending > 0 && !s.chatting, button)
        .on_hover_text("Bỏ qua trang đã dịch và trang giữ nguyên gốc")
        .clicked()
    {
        actions.push(Action::TranslateRemaining);
    }
}

/// Text field for a list such as "5" or "8-12, 20", and the pages it names if it is valid.
fn page_list_field(ui: &mut egui::Ui, text: &mut String, total: u32) -> Option<Vec<u32>> {
    ui.add(egui::TextEdit::singleline(text).hint_text("vd: 5 hoặc 8-12, 20").desired_width(220.0));
    match parse_page_list(text, total) {
        Ok(pages) => Some(pages),
        Err(e) => {
            ui.colored_label(ui.visuals().error_fg_color, e);
            None
        }
    }
}

fn dialog(title: &str) -> egui::Window<'_> {
    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_TOP, [0.0, 60.0])
}

impl TranslateXApp {
    fn translate_pages_button(&mut self, ui: &mut egui::Ui, s: &Shared) {
        let button = egui::Button::new("Dịch theo trang...");
        if ui.add_enabled(!s.translating() && !s.chatting, button).clicked() {
            self.translate_list = self.page.to_string();
            self.show_translate_pages = true;
        }
    }

    fn translate_pages_window(
        &mut self,
        ctx: &egui::Context,
        s: &Shared,
        session: &ReviewSession,
        actions: &mut Vec<Action>,
    ) {
        let mut open = self.show_translate_pages;
        let mut done = false;
        dialog("Dịch theo trang").open(&mut open).show(ctx, |ui| {
            ui.label("Trang cần dịch:");
            let pages = page_list_field(ui, &mut self.translate_list, session.total_pages());
            note(ui, "Bỏ qua trang đã dịch và trang giữ nguyên gốc.");
            ui.add_space(6.0);
            let ready = pages.is_some() && !s.translating() && !s.chatting;
            if ui.add_enabled(ready, egui::Button::new("Dịch")).clicked() {
                actions.extend(pages.map(Action::TranslatePages));
                done = true;
            }
        });
        self.show_translate_pages = open && !done;
    }

    fn export_button(&mut self, ui: &mut egui::Ui, s: &Shared, session: &ReviewSession) {
        let any_translation = session.pages.iter().any(ReviewPage::exports_translation);
        if ui
            .add_enabled(any_translation && !s.busy(), egui::Button::new("Xuất tệp..."))
            .on_hover_text("Chọn trang rồi xuất đúng bản đang xem, không dịch lại")
            .on_disabled_hover_text("Cần ít nhất một trang đã dịch và không có việc đang chạy")
            .clicked()
        {
            self.export_list = self.page.to_string();
            self.show_export = true;
        }
    }

    fn export_window(
        &mut self,
        ctx: &egui::Context,
        s: &Shared,
        session: &ReviewSession,
        actions: &mut Vec<Action>,
    ) {
        let translated: Vec<u32> = session
            .pages
            .iter()
            .filter(|p| p.exports_translation())
            .map(ReviewPage::number)
            .collect();
        let total = session.total_pages();
        let mut open = self.show_export;
        let mut done = false;
        dialog("Xuất tệp").open(&mut open).show(ctx, |ui| {
            let scope = &mut self.export_scope;
            let mut label = format!("Các trang đã dịch ({} trang", translated.len());
            if !translated.is_empty() {
                label = format!("{label}: {}", shorten(&page_ranges(&translated, ", "), 30));
            }
            ui.radio_value(scope, ExportScope::Translated, format!("{label})"));
            ui.radio_value(scope, ExportScope::Current, format!("Trang đang xem (trang {})", self.page));
            ui.radio_value(scope, ExportScope::All, format!("Cả cuốn ({total} trang, tệp rất lớn)"));
            ui.radio_value(scope, ExportScope::Listed, "Các trang:");
            // `None` in the outer option: nothing valid is chosen yet.
            let pages: Option<Option<Vec<u32>>> = match self.export_scope {
                ExportScope::Translated => (!translated.is_empty()).then(|| Some(translated.clone())),
                ExportScope::Current => Some(Some(vec![self.page])),
                ExportScope::All => Some(None),
                ExportScope::Listed => page_list_field(ui, &mut self.export_list, total).map(Some),
            };
            note(ui, "Trang chưa dịch nằm trong phần chọn sẽ là ảnh trang gốc.");
            ui.add_space(6.0);
            let ready = pages.is_some() && !s.busy();
            if ui.add_enabled(ready, egui::Button::new("Xuất")).clicked() {
                actions.extend(pages.map(Action::Export));
                done = true;
            }
        });
        self.show_export = open && !done;
    }
}

fn status_bar(ctx: &egui::Context, s: &Shared, actions: &mut Vec<Action>) {
    egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(path) = &s.last_pdf {
                    if ui.button("Mở PDF đã xuất").clicked() {
                        actions.push(Action::OpenPath(path.clone()));
                    }
                }
                if let Some(path) = &s.last_html {
                    if ui.button("Mở HTML đã xuất").clicked() {
                        actions.push(Action::OpenPath(path.clone()));
                    }
                }
                if let Some((done, total)) = s.batch {
                    ui.add(
                        egui::ProgressBar::new(done as f32 / total.max(1) as f32)
                            .desired_width(160.0)
                            .text(format!("{done}/{total}")),
                    );
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if s.busy() {
                        ui.spinner();
                    }
                    let text = RichText::new(&s.status);
                    let text = if s.status_is_error { text.color(ui.visuals().error_fg_color) } else { text };
                    ui.add(egui::Label::new(text).truncate()).on_hover_text(&s.status);
                });
            });
        });
        ui.add_space(3.0);
    });
}

fn translation_header(ui: &mut egui::Ui, s: &Shared, page: &ReviewPage, actions: &mut Vec<Action>) {
    let n = page.number();
    ui.horizontal(|ui| {
        ui.strong("Trang dịch");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut keep = page.decision == PageDecision::KeepOriginal;
            if ui
                .checkbox(&mut keep, "Giữ nguyên gốc")
                .on_hover_text("Không dịch trang này: khi xuất dùng ảnh trang gốc. Bản dịch đã có vẫn được giữ lại.")
                .changed()
            {
                actions.push(Action::SetKeep(n, keep));
            }
            let tight = if keep { Vec::new() } else { page.tight_blocks() };
            if !tight.is_empty() {
                let list = tight.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
                ui.label(RichText::new(format!("Chữ nhỏ: {} đoạn", tight.len())).color(ui.visuals().warn_fg_color))
                    .on_hover_text(format!(
                        "Bản dịch dài hơn khung gốc nên chữ bị thu nhỏ ở đoạn {list}. \
                         Có thể nhắn trong chat: \"viết gọn đoạn {}\".",
                        tight[0]
                    ));
            }
            if page.is_translated() && !keep {
                let button = egui::Button::new("Dịch lại");
                if ui
                    .add_enabled(!s.translating() && !s.chatting, button)
                    .on_hover_text("Dịch lại từ đầu, thay các chỗ đã sửa (có thể hoàn tác)")
                    .clicked()
                {
                    actions.push(Action::TranslatePage(n));
                }
            }
        });
    });
}

/// Shown when the browser needed for the real preview is missing or failed.
fn text_fallback(
    ui: &mut egui::Ui,
    page: &ReviewPage,
    error: &str,
    key: &ImageKey,
    actions: &mut Vec<Action>,
) {
    ui.colored_label(ui.visuals().error_fg_color, error);
    if ui.button("Thử lại").clicked() {
        actions.push(Action::RetryImage(key.clone()));
    }
    ui.separator();
    egui::ScrollArea::vertical().id_salt("text_fallback").auto_shrink([false, false]).show(ui, |ui| {
        if page.content.vision_html.is_some() {
            ui.label("Bản dịch đã có nhưng chỉ xem được trong tệp HTML xuất ra.");
            return;
        }
        for n in 1..=page.source.blocks.len() as u32 {
            ui.label(format!("[{n}] {}", page.block_text(n).unwrap_or_default()));
            ui.add_space(6.0);
        }
    });
}

fn chat_entry(ui: &mut egui::Ui, entry: &ChatEntry, undoable: Option<u64>, actions: &mut Vec<Action>) {
    let fill = match entry.role {
        ChatRole::User => ui.visuals().selection.bg_fill.gamma_multiply(0.35),
        _ => ui.visuals().faint_bg_color,
    };
    egui::Frame::none().fill(fill).rounding(6.0).inner_margin(8.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if !entry.text.is_empty() {
            let text = RichText::new(&entry.text);
            let text = if entry.role == ChatRole::Error { text.color(ui.visuals().error_fg_color) } else { text };
            ui.add(egui::Label::new(text).wrap().selectable(true));
        }
        for diff in entry.diffs.iter().take(MAX_DIFFS_SHOWN) {
            ui.add_space(4.0);
            let place = match diff.block {
                Some(n) => format!("Trang {}, đoạn {n}", diff.page),
                None => format!("Trang {}: cập nhật cả trang", diff.page),
            };
            if ui.link(place).clicked() {
                actions.push(Action::GoTo(diff.page));
            }
            if diff.block.is_some() {
                let (before, after) = diff.excerpts(160);
                ui.label(RichText::new(before).strikethrough().color(secondary_color(ui)));
                ui.label(after);
            }
        }
        if entry.diffs.len() > MAX_DIFFS_SHOWN {
            note(ui, format!("... và {} chỗ khác", entry.diffs.len() - MAX_DIFFS_SHOWN));
        }
        if entry.undone {
            note(ui, "Đã hoàn tác");
        } else if entry.change_id.is_some() && entry.change_id == undoable && ui.button("Hoàn tác").clicked() {
            actions.push(Action::Undo);
        }
    });
}

fn empty_state(ui: &mut egui::Ui, opening: bool, error: Option<&str>, actions: &mut Vec<Action>) {
    centered(ui, |ui| {
        if opening {
            ui.spinner();
            ui.label("Đang đọc PDF...");
            return;
        }
        ui.heading("Mở một PDF để bắt đầu");
        note(ui, "Kéo thả tệp vào đây, hoặc bấm nút bên dưới. Mở PDF chưa tốn token.");
        // The status bar alone is easy to miss when a file is refused.
        if let Some(error) = error {
            ui.add_space(10.0);
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.add_space(10.0);
        if ui.add(egui::Button::new("Mở PDF...").min_size(egui::vec2(150.0, 34.0))).clicked() {
            actions.push(Action::PickPdf);
        }
    });
}

/// Secondary text that stays readable; egui's own "weak" text is too faint on a light background.
fn note(ui: &mut egui::Ui, text: impl Into<String>) {
    let color = secondary_color(ui);
    ui.label(RichText::new(text).color(color));
}

fn secondary_color(ui: &egui::Ui) -> Color32 {
    Color32::from_gray(if ui.visuals().dark_mode { 165 } else { 95 })
}

fn centered(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.35).max(20.0));
        content(ui);
    });
}
