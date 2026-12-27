# Translate_X — Tài liệu Quản lý Dự án

**Translate_X** là ứng dụng desktop trên Windows viết bằng **Rust**, thực hiện dịch tài liệu PDF sang tiếng Việt **giữ tối đa bố cục gốc** và **dịch sát nghĩa nhất có thể**, dựa trên quy trình **Luka-Loop** (`skill-luka-loop` v1.0.47).

## Danh mục tài liệu

| Tệp | Nội dung chính |
| :--- | :--- |
| [01_ARCHITECTURE.md](./01_ARCHITECTURE.md) | Kiến trúc 6 pha, sơ đồ luồng dữ liệu, ánh xạ từ `skill-luka-loop` sang Rust |
| [02_CODE_STRUCTURE.md](./02_CODE_STRUCTURE.md) | Sơ đồ cây thư mục, trách nhiệm từng crate/module & dependency |
| [03_LUKA_LOOP_RULES.md](./03_LUKA_LOOP_RULES.md) | Quy tắc bất biến: dịch sát nghĩa, thuật ngữ lũy tiến, tag trung gian, layout CSS & 9 cổng Auto-QA |
| [04_BUILD_WINDOWS.md](./04_BUILD_WINDOWS.md) | Cài đặt Rust/MSVC/PDFium trên Windows, lệnh build CLI/GUI & cấu hình API |
| [05_REVIEW_UI.md](./05_REVIEW_UI.md) | Màn hình review song song trang gốc/trang dịch, chat sửa bản dịch, phiên làm việc & xuất tệp |

## Nguyên tắc quản lý code & tài liệu
1. Mọi thay đổi về quy trình dịch, prompt, định dạng tag trung gian hoặc cổng Auto-QA phải cập nhật đồng bộ trong `doc/` và `prompts/`.
2. Tách biệt rõ 3 tầng:
   - `translate_x_core`: Toàn bộ logic nghiệp vụ (không phụ thuộc UI).
   - `translate_x_cli`: Giao diện dòng lệnh phục vụ tự động hóa/debug.
   - `translate_x_gui`: Giao diện Windows native bằng `eframe`/`egui` (thuần Rust, không cần Node.js).
3. Giữ nguyên tệp tham khảo gốc `skill-luka-loop.zip` ở thư mục gốc để đối chiếu.
