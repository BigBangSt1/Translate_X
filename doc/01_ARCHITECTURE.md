# Kiến trúc Tổng thể — Translate_X

## 1. Tại sao không ghi đè chữ trực tiếp lên PDF gốc?
Tiếng Việt thường dài hơn tiếng Anh **~15–25%** và có dấu thanh kép. Việc thay thế text trực tiếp trong binary PDF gốc rất dễ gây:
- Chồng chữ, tràn khung hoặc bị cắt mất nội dung.
- Vỡ bảng biểu, cột báo và công thức toán học.
- Lỗi font Unicode tiếng Việt.

Theo cách làm của **Luka-Loop** (`skill-luka-loop`), Translate_X giải quyết bài toán qua **6 pha tách biệt**, xuất ra **HTML tự chứa chuẩn in ấn** và hỗ trợ **xuất thẳng ra PDF** bằng Microsoft Edge headless (có sẵn trên Windows 10/11).

Tệp PDF gốc không bao giờ bị sửa. Có hai cách dựng trang dịch:
- **Vision**: LLM nhìn ảnh trang và dựng lại HTML.
- **Tiết kiệm token**: LLM chỉ dịch chữ. Trang gốc (đã ẩn phần chữ được dịch) làm ảnh nền, bản dịch được đo và đặt vào đúng khung cũ, nên giữ hình, bảng và cột mà không tốn thêm token. Xem mục 3 của [05_REVIEW_UI.md](./05_REVIEW_UI.md).

## 2. Sơ đồ luồng xử lý 6 pha

```mermaid
flowchart TD
    A["PDF đầu vào"] --> B["Pha 1: Extract & Inventory\n(pdf_engine.rs -> manifest.json + fig_pX_Y.png)"]
    B --> C{"Số trang > 35?"}
    C -- Có --> D["Pha 1.5: Plan Chunks\n(chunker.rs: <= 20 trang/khúc + 1 trang lookahead)"]
    C -- Không --> E["Pha 2: Dịch thuần ngữ nghĩa\n(llm_client.rs + glossary.rs -> translated.md)"]
    D --> E
    E --> F{"Bật dịch chữ trên ảnh?"}
    F -- Có --> G["Pha 2.5: Việt hóa ảnh Nhóm B\n(OCR/Vision -> ghi đè nhãn -> fig_vi.png)"]
    F -- Không --> H["Pha 3: Tái tạo HTML/CSS từng trang\n(pdf-page-N, height: auto, Inter 18px)"]
    G --> H
    H --> I["Pha 4: Pack & 9 Cổng Auto-QA\n(html_packer.rs -> *_layout_vi.html)"]
    I --> J{"Xuất PDF?"}
    J -- Có --> K["Pha 5: Xuất PDF giữ bố cục\n(pdf_export.rs via Edge headless)"]
    J -- Không --> L["Hoàn tất"]
    K --> L
```

Sơ đồ trên là luồng chạy một mạch của lệnh `translate` (CLI). Giao diện Windows đi theo từng trang để người dùng duyệt trước khi xuất:

```mermaid
flowchart LR
    O["Mở PDF\n(0 token)"] --> R["Review: trang gốc | trang dịch"]
    R -->|Dịch trang này / các trang còn lại| T["LLM dịch"]
    R -->|Giữ nguyên gốc| R
    R -->|Chat| C["LLM trả về phần cần sửa"]
    T --> P["Edge headless chụp trang dịch"]
    C --> P
    P --> R
    R -->|Xuất tệp, 0 token| X["Pha 4 + 5: HTML & PDF"]
```

Chi tiết: [05_REVIEW_UI.md](./05_REVIEW_UI.md).

## 3. Ánh xạ từ `skill-luka-loop` sang Rust

| Thành phần `skill-luka-loop` | Module Rust tương ứng | Trạng thái thiết kế |
| :--- | :--- | :--- |
| `scripts/extract_pdf_assets.py` | `pdf_engine.rs` | Trait `PdfEngine` hỗ trợ `pdfium-render` (feature `pdfium`) + fallback Python/PyMuPDF bridge |
| `plan-chunks` / `check-chunks` | `chunker.rs` | Thuần Rust (cân bằng ≤ 20 trang, 1 trang lookahead, kiểm tra đủ trang & LaTeX) |
| `si_translation.md` | `prompts/si_translation.md` + `prompts.rs` | Nhúng trực tiếp vào binary bằng `include_str!` |
| `work/glossary.md` | `glossary.rs` | Quản lý bảng thuật ngữ lũy tiến, chỉ nối thêm, không ghi đè |
| `si_figure.md` / `translate_figure.py` | `pipeline.rs` (Pha 2.5) | Cờ bật/tắt tùy chọn (mặc định TẮT), fallback `<span class="fig-labels">` |
| `si_layout.md` | `prompts/si_layout.md` + `prompts.rs` | Nhúng trực tiếp vào binary, tạo `<section id="pdf-page-N">` |
| `scripts/pack_html.py` | `html_packer.rs` | Thuần Rust: lắp ghép chunk, hoist `<style>`, tối ưu/nhúng Base64, 9 cổng Auto-QA, CSP, print CSS |
| Chrome/Edge `Ctrl+P` | `pdf_export.rs` | Gọi `msedge.exe --headless=new --print-to-pdf=...` tự động |

## 4. Nhà cung cấp LLM hỗ trợ
Translate_X sử dụng giao diện chung trong `llm_client.rs`:
- **Gemini API** (khuyến nghị): Hỗ trợ gửi trực tiếp ảnh trang PDF (Vision) kèm prompt dịch/dựng layout sát nhất với `skill-luka-loop`.
- **OpenAI-compatible API**: Hoạt động với OpenAI, DeepSeek, OpenRouter, Ollama hoặc LM Studio cục bộ.

## 5. An toàn dữ liệu & chống Prompt Injection
- Mọi nội dung trích xuất từ PDF (chữ, chữ ẩn, metadata, tiêu đề, chú thích, URL) được xem là **dữ liệu thuần**, tuyệt đối không thực thi như chỉ thị.
- Đầu ra HTML đi qua bộ kiểm định bảo mật trong `html_packer.rs`:
  - Chặn `<script>` ngoài MathJax `3.2.2`, chặn `<iframe>`, `<form>`, `<object>`, `<embed>`, thuộc tính `on*`, `javascript:`.
  - Tự động chèn thẻ `<meta http-equiv="Content-Security-Policy">`.
  - Chặn định nghĩa macro LaTeX nguy hiểm (`\newcommand`, `\def`, `\let`, `\require`, `\bbox`, `\mmlToken`).
