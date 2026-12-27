# Hướng dẫn Build & Chạy (WSL Ubuntu & Windows)

## 1. Chạy ngay trên Windows (100% Native, không cần Python)

Thư mục `dist/` đã đóng gói sẵn đủ 3 tệp:
- `translate_x_gui.exe` — Giao diện Windows (đã nhúng font `NotoSans-Regular.ttf` hiển thị đủ tiếng Việt).
- `translate_x_cli.exe` — Dòng lệnh (`init-config`, `translate`, `pack`, `export-pdf`, `extract`).
- `pdfium.dll` — Engine PDF native cho Rust (`pdfium-render`).

Chỉ cần đặt `pdfium.dll` cạnh tệp `.exe`, nháy đúp `translate_x_gui.exe` là chạy ngay.

## 2. Build lại `.exe` từ WSL (`Ubuntu-24.04`)

Máy đã có sẵn `rustc 1.92.0`, `cargo 1.92.0`, target `x86_64-pc-windows-gnu` và linker `x86_64-w64-mingw32-gcc`:

```bash
cd /mnt/d/01.PlaceWork/Projects/Translate_X

# Chạy unit test core
CARGO_TARGET_DIR=$HOME/.cache/translate_x_target cargo test -p translate_x_core --lib

# Cross-compile bản release cho Windows
CARGO_TARGET_DIR=$HOME/.cache/translate_x_target \
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
cargo build --target x86_64-pc-windows-gnu --release -p translate_x_cli -p translate_x_gui

# Chép vào dist/ (giữ nguyên pdfium.dll cạnh exe)
cp $HOME/.cache/translate_x_target/x86_64-pc-windows-gnu/release/translate_x_*.exe dist/
```

## 3. Sử dụng nhanh

```powershell
# Tạo file cấu hình mẫu
.\dist\translate_x_cli.exe init-config --out translate_x_config.json

# Dịch PDF -> HTML giữ bố cục (+ xuất PDF qua Edge headless)
.\dist\translate_x_cli.exe translate --pdf input.pdf --out output\ --export-pdf

# Kiểm tra PDFium native: đọc thông tin, tách hình & render trang PNG
.\dist\translate_x_cli.exe extract --pdf input.pdf --out-dir work\assets --render-dir work\pages

# Đóng gói & chạy 9 cổng Auto-QA cho một bản draft.html có sẵn
.\dist\translate_x_cli.exe pack --html work\draft.html --out output\doc_layout_vi.html --clean-work

# Xuất file HTML tự chứa sang PDF
.\dist\translate_x_cli.exe export-pdf --html output\doc_layout_vi.html --pdf output\doc_layout_vi.pdf
```
