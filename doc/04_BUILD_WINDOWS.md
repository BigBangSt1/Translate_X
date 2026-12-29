# Hướng dẫn Build & Chạy (WSL Ubuntu & Windows)

## 1. Chuẩn bị thư mục `dist/` (100% Native, không cần Python)

`dist/` **không nằm trong git**: sau khi clone, bạn phải tự tạo thư mục này với đủ 3 tệp:
- `translate_x_gui.exe` — Giao diện Windows (đã nhúng font `NotoSans-Regular.ttf` hiển thị đủ tiếng Việt). Tự build theo mục 2.
- `translate_x_cli.exe` — Dòng lệnh (`init-config`, `translate`, `pack`, `export-pdf`, `extract`). Tự build theo mục 2.
- `pdfium.dll` — Engine PDF native cho Rust (`pdfium-render`). Có sẵn trong repo tại `third_party/pdfium/bin/`.

### `pdfium.dll`

Repo đã kèm PDFium `162.0.8230.0` (x64) tại `third_party/pdfium/bin/pdfium.dll`, lấy từ [bblanchon/pdfium-binaries, bản `chromium/8230`](https://github.com/bblanchon/pdfium-binaries/releases/tag/chromium%2F8230). Lệnh build ở mục 2 chép nó vào `dist\`, cạnh các tệp `.exe`. Giấy phép của gói nằm ở `third_party/pdfium/LICENSE` và `third_party/pdfium/licenses/`; khi phát hành `dist\` cho người khác, hãy gửi kèm các tệp này.

Muốn đổi phiên bản: tải `pdfium-win-x64.tgz` của bản mới, rồi thay `bin/pdfium.dll`, `LICENSE`, `VERSION` và `licenses/` trong `third_party/pdfium/`.

Chương trình tìm `pdfium.dll` lần lượt ở: thư mục chứa `.exe`, thư mục hiện hành, rồi thư viện hệ thống (`PATH`). Nếu thiếu, chương trình báo lỗi `Không tìm thấy pdfium.dll cạnh tệp thực thi hoặc trong PATH`.

Khi đã đủ 3 tệp, nháy đúp `translate_x_gui.exe` là chạy. Mở PDF bằng nút "Mở PDF...", kéo thả vào cửa sổ, hoặc `translate_x_gui.exe tai_lieu.pdf`. Xem trước trang dịch và xuất PDF cần Microsoft Edge (có sẵn trên Windows 10/11) hoặc Chrome.

## 2. Build `.exe` từ WSL (`Ubuntu-24.04`)

Cần có `rustc 1.92.0`, `cargo 1.92.0`, target `x86_64-pc-windows-gnu` và linker `x86_64-w64-mingw32-gcc`:

```bash
cd /mnt/d/01.PlaceWork/Projects/Translate_X

# Chạy unit test core
CARGO_TARGET_DIR=$HOME/.cache/translate_x_target cargo test -p translate_x_core --lib

# Cross-compile bản release cho Windows
CARGO_TARGET_DIR=$HOME/.cache/translate_x_target \
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
cargo build --target x86_64-pc-windows-gnu --release -p translate_x_cli -p translate_x_gui

# Tạo dist/ nếu chưa có, rồi chép .exe và pdfium.dll vào
mkdir -p dist
cp $HOME/.cache/translate_x_target/x86_64-pc-windows-gnu/release/translate_x_*.exe dist/
cp third_party/pdfium/bin/pdfium.dll dist/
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
