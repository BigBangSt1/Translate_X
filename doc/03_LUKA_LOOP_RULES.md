# Quy tắc Bất biến của Luka-Loop trong Translate_X

Tài liệu này tóm tắt các quy tắc cốt lõi kế thừa từ `skill-luka-loop` để mọi chỉnh sửa trong `prompts/` hoặc `translate_x_core/` không làm giảm chất lượng dịch và bố cục.

## 1. Quy tắc Dịch Thuật Sát Nghĩa (Pha 2)
1. **Chính xác tuyệt đối về ngữ nghĩa:** Giữ nguyên 100% mệnh đề, quan hệ logic, mức độ khẳng định (`suggest` = *gợi ý rằng*, `show` = *cho thấy*, `prove` = *chứng minh*), phủ định, điều kiện và sắc thái rào đón (*hedging*).
2. **Không thêm bớt, không tóm tắt:** Dịch đầy đủ 100% đoạn văn, bảng, chú thích ảnh, phụ lục và giữ nguyên `References` (kèm URL/DOI).
3. **Phân biệt tương quan vs. nhân quả:** Không đổi `associated with`/`correlated with` thành *gây ra*.
4. **Đơn vị & số liệu:**
   - Số thập phân tiếng Việt dùng dấu `,`, hàng nghìn dùng dấu `.`.
   - Trong công thức LaTeX **bắt buộc dùng dấu `.`**.
   - Chừa khoảng trắng quanh `<` và `>` trong LaTeX: `\( x < y \)`.
5. **Câu vắt qua hai trang:** Đánh dấu `<!-- cont -->` ở cuối trang `N` và đầu trang `N+1` để Pha 3 nối mạch đọc tự nhiên.
6. **Thẻ trung gian chuẩn:**
   - Cặp thẻ mở–đóng: `<!-- p:N --> ... <!-- /p:N -->`, `[HEADER]...[/HEADER]`, `[FOOTER]...[/FOOTER]`, `[FIG: file.png]...[/FIG]`, `[FIG-LABELS]...[/FIG-LABELS]`, `[DIAGRAM-A]...[/DIAGRAM-A]`, `[CALLOUT]...[/CALLOUT]`, `[FN]...[/FN]`.
   - Thẻ đơn: `[TBL-IMG: file.png]`, `<!-- cont -->`.

## 2. Quy tắc Bố cục HTML/CSS (Pha 3)
1. **Một font thống nhất:** `'Inter'` (fallback hệ thống), thân bài `18px` (`html { font-size: 18px; }`), `line-height: 1.6`. Ngoại lệ duy nhất: `.cjk` và `var(--font-mono)`.
2. **Cô lập từng trang:** `<section id="pdf-page-N" class="pdf-page" data-page="N">`, luôn `height: auto`, **không** đặt `height` cứng + `overflow: hidden`.
3. **Chiều rộng chuẩn `--page-width`:**
   - 1 cột chuẩn: `760px–780px` (`--page-pad-x: 48px–56px`).
   - 1 cột có sidebar/bảng rất rộng: `820px–860px`.
   - 2–3 cột / slide ngang: `920px–1000px`.
   - Ngoại lệ `.page-wide` cho trang sơ đồ rộng; `.page-landscape` (`1300px`) cho bảng in xoay 90° hoặc trang gốc khổ ngang.
4. **Chia cột đúng loại:**
   - Dải **chỉ có chữ**: bắt buộc dùng `.multi-column-flow` (CSS columns tự cân).
   - Dải **có hình/bảng trong cột**: dùng `.col-grid` cố định.
5. **Sơ đồ Nhóm A vs. ảnh Nhóm B:**
   - Nhóm A (lưu đồ, cây quyết định, sơ đồ ô–mũi tên): dựng lại bằng HTML/CSS/SVG sắc nét.
   - Nhóm B (ảnh chụp, biểu đồ số liệu, giải phẫu, bản đồ): giữ nguyên `<img>` nhúng Base64. Không dùng CSS đè chữ lên ảnh.

## 3. Chín (9) Cổng Auto-QA trong `html_packer.rs` (Pha 4)
Mọi file HTML đầu ra **phải vượt qua đủ 9 cổng** trước khi ghi đĩa và dọn thư mục `work/`:
1. Đủ thẻ `<head>...</head>` và `<body>...</body>`.
2. `0` ảnh `<img>` trỏ tới đường dẫn cục bộ chưa nhúng hoặc URL mạng ngoài; mọi `<img>` đều có `alt`.
3. Cho phép `<table>` không bọc `.table-wrapper` để giữ bố cục bảng vừa trang.
4. Nếu có LaTeX (`\(` hoặc `\[`) ngoài vùng code/comment: bắt buộc có `<script>` MathJax đúng phiên bản `3.2.2` từ CDN tin cậy trong `<head>`.
5. `0` liên kết nội bộ `href="#..."` bị gãy.
6. An toàn HTML/DOM & CSP: chặn thẻ/thuộc tính/URI nguy hiểm, chặn macro LaTeX cấm, tự động chèn `<meta http-equiv="Content-Security-Policy">`.
7. `0` thẻ trung gian còn sót (`<!-- p:N -->`, `<!-- cont -->`, `[HEADER]`, `[FIG:]`, `[FIG-LABELS]`, `[DIAGRAM-A]`, `[CALLOUT]`, `[FN]`, `[TBL-IMG:]`...).
8. `0` khối `.col-grid` mà không cột nào chứa hình hay bảng (`<img>`, `<svg>`, `<table>`, `<figure>`...).
9. Đúng font `'Inter'`, `html { font-size: 18px; }`, `body` dùng `var(--font-sans)` và mỗi trang là `<section id="pdf-page-N" class="pdf-page">`.
