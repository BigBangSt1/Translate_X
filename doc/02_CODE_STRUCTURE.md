# Cấu trúc Code & Quản lý Workspace

Dự án sử dụng **Cargo Workspace** thuần Rust, chia thành 3 crate độc lập:

```text
Translate_X/
├── Cargo.toml                  # Root workspace manifest
├── doc/                        # Tài liệu quản lý dự án (thư mục này)
│   ├── 00_INDEX.md
│   ├── 01_ARCHITECTURE.md
│   ├── 02_CODE_STRUCTURE.md
│   ├── 03_LUKA_LOOP_RULES.md
│   ├── 04_BUILD_WINDOWS.md
│   └── 05_REVIEW_UI.md
├── third_party/pdfium/         # pdfium.dll (x64) và giấy phép, chép vào dist/ khi build
├── prompts/                    # Bộ prompt chuẩn nhúng vào binary qua include_str!
│   ├── si_translation.md       # Quy tắc dịch học thuật thuần ngữ nghĩa (Anh -> Việt)
│   ├── si_layout.md            # Quy tắc dàn trang HTML/CSS cô lập từng trang
│   ├── si_figure.md            # Quy tắc Việt hóa chữ trên ảnh Nhóm B (tùy chọn)
│   └── theme_base.css          # Global CSS khởi tạo chuẩn Inter 18px
├── crates/
│   ├── translate_x_core/       # Thư viện lõi (không phụ thuộc UI)
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs          # Re-export public API
│   │       ├── config.rs       # AppConfig, LlmProvider, lưu/nạp cấu hình JSON
│   │       ├── error.rs        # TranslateError (thiserror)
│   │       ├── models.rs       # Manifest, FigureAsset, ChunkPlan, Glossary, QaReport, PipelineEvent
│   │       ├── prompts.rs      # Load & ghép prompt động cho từng pha
│   │       ├── glossary.rs     # Quản lý bảng thuật ngữ lũy tiến (glossary.md)
│   │       ├── chunker.rs      # Chia khúc <= 20 trang + kiểm tra toàn vẹn (check-chunks)
│   │       ├── pdf_engine.rs   # Trait PdfEngine + triển khai Pdfium (feature) / Python bridge
│   │       ├── llm_client.rs   # Client async reqwest (Gemini & OpenAI-compatible, retry/backoff)
│   │       ├── html_packer.rs  # Lắp ghép, Base64 ảnh, 9 cổng Auto-QA, CSP, print CSS, dọn work/
│   │       ├── pdf_export.rs   # Xuất HTML -> PDF bằng Microsoft Edge headless trên Windows
│   │       ├── pipeline.rs     # Bộ điều phối 6 pha bất đồng bộ + gửi sự kiện tiến độ (CLI)
│   │       ├── page_layout.rs  # Gom ký tự trên trang thành đoạn, ô bảng, mục danh sách
│   │       ├── overlay.rs      # Đặt bản dịch vào đúng khung chữ gốc, trên ảnh nền của trang
│   │       ├── review.rs       # Phiên review: quyết định từng trang, bản dịch, hoàn tác, thuật ngữ, lưu/nạp
│   │       ├── review_chat.rs  # Prompt chat & đọc yêu cầu sửa do LLM trả về
│   │       ├── review_ops.rs   # Mở phiên, dịch một trang, chạy chat, xuất tệp
│   │       ├── preview.rs      # Chụp HTML trang dịch thành PNG bằng Edge/Chrome headless
│   │       └── web_view.rs     # Trang gốc và bản dịch cạnh nhau để xem trên trình duyệt
│   ├── translate_x_cli/        # Ứng dụng dòng lệnh (clap)
│   │   ├── Cargo.toml
│   │   └── src/main.rs         # Lệnh: translate, pack, export-pdf, init-config
│   └── translate_x_gui/        # Ứng dụng Windows GUI (eframe/egui)
│       ├── Cargo.toml
│       └── src/
│           ├── main.rs         # Khởi động cửa sổ, font tiếng Việt
│           ├── app.rs          # Trạng thái & tác vụ nền
│           └── views.rs        # Vẽ màn hình review song song, chat, cài đặt
└── skill-luka-loop.zip         # Bản gốc tham khảo từ Gemini Skill
```

## Trách nhiệm chính của từng module trong `translate_x_core`

- **`config.rs`**: Quản lý cấu hình ứng dụng (`translate_x_config.json`), hỗ trợ Gemini & OpenAI-compatible, chọn độ phân giải render `dpi`, số trang mỗi khúc `max_chunk_pages`, bật/tắt dịch ảnh, tự động xuất PDF.
- **`env_file.rs`**: Đọc và ghi API key trong tệp `.env`, giữ nguyên các dòng khác.
- **`models.rs`**: Định nghĩa toàn bộ hợp đồng dữ liệu JSON tương thích với `manifest.json`, `plan.json` và báo cáo kiểm định `QaReport`.
- **`glossary.rs`**: Đọc/ghi nối tiếp `work/glossary.md`, chỉ thêm mục mới (không ghi đè mục đã chốt), đếm số mục để báo cáo tiến độ.
- **`chunker.rs`**: Tính toán các khoảng trang cân bằng sao cho mỗi khúc ≤ `max_pages` (mặc định 20), tự gán `lookahead_page = end_page + 1` cho mọi khúc trừ khúc cuối, phát hiện tài liệu có chứa LaTeX hay `[FIG-LABELS]`.
- **`pdf_engine.rs`**: Chuẩn hóa giao tiếp đọc PDF (`inspect`, `render_pages`, `extract_assets`, `crop_region`). Kiến trúc trait cho phép thay thế/mở rộng backend PDF mà không chạm vào `pipeline.rs`.
- **`llm_client.rs`**: Gọi REST API bất đồng bộ kèm hình ảnh Base64 (`image/png`), cơ chế thử lại khi gặp lỗi `429`/`5xx`, hỗ trợ tách kết quả Markdown/HTML sạch khỏi code fence.
- **`html_packer.rs`**: Cổng kiểm soát chất lượng cuối cùng trước khi ghi tệp đầu ra:
  1. Lắp ghép `theme_head.html` + các `chunk_XX_sections.html` (nếu có).
  2. Chuyển (hoist) các khối `<style>` cục bộ lên `<head>`.
  3. Kiểm tra không tụt > 60% số từ so với Markdown gốc (severe content drop guard).
  4. Tối ưu kích thước ảnh và nhúng Base64 trực tiếp vào HTML.
  5. Chạy đủ 9 cổng Auto-QA.
  6. Chèn CSP, script lọc liên kết MathJax và CSS/JS in ấn đúng khổ trang.
  7. Tự động đặt tên tệp ASCII an toàn, tự tăng số `_2`, `_3` nếu trùng và chỉ dọn `work/` sau khi `[QA PASS]`.
- **`pdf_export.rs`**: Dò tìm `msedge.exe` (hoặc Chrome) trên Windows để chuyển tệp HTML tự chứa thành tệp `.pdf` sắc nét đúng kích thước từng trang.
- **`pipeline.rs`**: Điều phối toàn bộ quy trình 6 pha, phát `PipelineEvent` qua `tokio::sync::mpsc` để CLI in log theo thời gian thực. GUI không dùng luồng này mà dùng `review_ops.rs` (xem [05_REVIEW_UI.md](./05_REVIEW_UI.md)).
