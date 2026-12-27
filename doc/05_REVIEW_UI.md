# Màn hình Review song song & Chat sửa bản dịch

## 1. Mục đích
Người dùng xem **trang gốc và trang dịch cùng lúc**, quyết định trang nào nên dịch, sửa bản dịch bằng cách **gõ yêu cầu trong chat**, rồi xuất đúng bản đã duyệt mà không dịch lại.

## 2. Hành vi

| Chủ đề | Quy tắc |
| :--- | :--- |
| Chuyển trang | Hai khung luôn hiện cùng một số trang và cuộn theo nhau. |
| Dịch hay không | Chọn theo **trang**, trước khi dịch hoặc lúc review. "Giữ nguyên gốc" không xóa bản dịch đã có; bỏ chọn thì bản dịch hiện lại. |
| Trang giữ nguyên / chưa dịch | Khi xuất, trang được chèn bằng **ảnh trang gốc** (đúng bố cục, không bôi đen được chữ). |
| Số đoạn ①②③ | Chỉ hiện trong ảnh xem trước để gọi tên trong chat, không có trong file xuất. |
| Phạm vi chat | Mặc định là trang đang xem. "Cả tài liệu" gọi LLM một lần cho **mỗi trang đã dịch**. |
| Giữ nguyên một đoạn | Yêu cầu trong chat, ví dụ "đoạn 3 để nguyên tiếng Anh". Dịch lại trang vẫn tôn trọng lựa chọn này. |
| Thuật ngữ | Thuật ngữ chốt trong chat được lưu trong phiên và đưa vào prompt của mọi trang dịch sau. Chốt lại thì thay giá trị cũ. |
| Hoàn tác | Theo thứ tự ngược: mỗi lần hoàn tác thay đổi gần nhất (sửa bằng chat hoặc dịch lại trang). |
| Lưu phiên | Tự lưu sau mỗi thay đổi. Mở lại đúng PDF đó (so theo nội dung tệp) thì làm tiếp. |

Chat chỉ sửa được trang **đã dịch**. Với trang chưa dịch, chat vẫn trả lời câu hỏi và chốt thuật ngữ.

### Chế độ Vision
LLM trả về HTML cả trang nên không có số đoạn; chat sửa cả trang. Trong giao diện, mỗi trang được dịch riêng (2 lần gọi LLM: dịch, dựng bố cục). Lệnh `translate --mode vision` của CLI vẫn chạy theo khúc nhiều trang như cũ.

## 3. Cách hiển thị trang dịch

| Phương án | Ưu điểm | Nhược điểm |
| :--- | :--- | :--- |
| **Edge headless chụp HTML thành ảnh (đã chọn)** | Dùng chung HTML với tệp xuất; chạy với cả hai chế độ | Khoảng 0,6–0,8 giây mỗi lần cập nhật; không bôi đen được chữ |
| egui tự vẽ chữ | Hiện tức thì | Khác tệp xuất; không hiện được HTML của chế độ Vision |
| Nhúng WebView2 | Bôi đen được chữ | Khó ghép với egui; rủi ro khi cross-compile bằng mingw |

### Giữ bố cục gốc (chế độ Tiết kiệm token)
LLM chỉ nhận **chữ**, không nhận ảnh hay tọa độ. Bố cục được giữ ngay trên máy, không tốn token:

1. PDFium đọc vị trí, cỡ, màu, kiểu của từng ký tự; `page_layout.rs` gom thành khối: đoạn văn, ô bảng, mục danh sách, tiêu đề, chú thích.
2. Các khối cần dịch được ẩn khỏi trang rồi trang được vẽ thành ảnh nền `pages/bg_N.png`. Hình, bảng, đường kẻ, công thức riêng dòng, số liệu, mã nguồn và chữ xoay vẫn nằm nguyên trong nền.
3. `overlay.rs` đặt bản dịch vào đúng khung cũ. Nếu bản dịch dài hơn: dùng khoảng trống bên cạnh, giảm giãn dòng, rồi mới thu nhỏ chữ (tối thiểu 60%).
4. Đoạn bị thu dưới 80% có số màu cam và được liệt kê ở nhãn **"Chữ nhỏ: N đoạn"**. Gõ trong chat, ví dụ "đoạn 5 viết gọn lại", để chữ to trở lại.

Tệp xuất có số trang và khổ trang như bản gốc; phần chữ đã dịch bôi đen và tìm kiếm được.

| Loại trang | Kết quả |
| :--- | :--- |
| PDF có lớp chữ (LaTeX, Word, trình duyệt...) | Giữ bố cục |
| Bản scan đã OCR (có lớp chữ ẩn) | Tô màu giấy lên chữ cũ rồi đặt bản dịch |
| Bản scan không có lớp chữ | Không có gì để dịch: dùng chế độ Vision hoặc giữ nguyên gốc |
| Bản vẽ CAD mà chữ là nét vẽ | Giữ nguyên |

## 4. Tổ chức code

| Tệp | Trách nhiệm |
| :--- | :--- |
| `core/src/review.rs` | Dữ liệu phiên (`ReviewSession`), hoàn tác, thuật ngữ, lưu/nạp, dựng HTML từng trang và cả tài liệu |
| `core/src/review_chat.rs` | Prompt chat, đọc câu trả lời của LLM, kết quả sửa |
| `core/src/review_ops.rs` | Thao tác bất đồng bộ: mở phiên, dịch một trang, chạy chat, xuất tệp |
| `core/src/layout_ir.rs` | Đọc PDF bằng PDFium, dựng ảnh nền không chữ, prompt dịch chữ |
| `core/src/page_layout.rs` | Gom ký tự thành khối chữ (chỉ tính toán hình học, không phụ thuộc PDFium) |
| `core/src/overlay.rs` | Đo chữ, chọn cỡ chữ vừa khung, sinh HTML đặt chữ lên ảnh nền |
| `core/src/preview.rs` | Chụp HTML thành PNG bằng Edge/Chrome headless |
| `gui/src/app.rs` | Trạng thái ứng dụng và tác vụ nền |
| `gui/src/views.rs` | Vẽ giao diện; chỉ trả về `Action`, không tự gọi LLM |

## 5. Dữ liệu trên đĩa
`<thư mục lưu>/<tên_pdf>_review/`:
- `session.json`: khối chữ gốc, bản dịch, quyết định từng trang, thuật ngữ, chat, lịch sử hoàn tác. **Không chứa API key.**
- `assets/`: hình tách từ PDF. `pages/`: ảnh trang gốc và ảnh nền không chữ (`bg_N.png`). `preview/`: ảnh xem trước trang dịch.

Nếu thư mục đã thuộc về một PDF khác trùng tên, phiên mới dùng hậu tố `_2`, `_3`.

Phiên tạo bởi bản cũ (chưa giữ bố cục) được chuyển sang một thư mục phiên mới: giữ thuật ngữ, chat, lựa chọn từng trang và các trang dịch bằng Vision; trang dịch bằng Tiết kiệm token cần dịch lại. Thư mục cũ không bị sửa hay xóa.

## 6. An toàn
- Nội dung PDF được đưa vào prompt dưới dạng dữ liệu, không phải chỉ thị.
- Chế độ Tiết kiệm token: chữ do LLM trả về luôn được escape trước khi vào HTML.
- Thông báo lỗi mạng không kèm URL, vì URL của Gemini chứa API key.
- Chế độ Vision: HTML phải qua kiểm tra an toàn của Auto-QA trước khi lưu và hiển thị; ảnh xem trước chạy với CSP chỉ cho phép script MathJax.

## 7. Giới hạn đã biết
- `dpi`, `max_chunk_pages`, `translate_figures` và `clean_work_dir` trong tệp cấu hình chỉ áp dụng cho lệnh `translate` của CLI, nên không có trong cửa sổ Cài đặt.
- Dịch từng trang ở chế độ Vision không thấy trang liền trước/sau, nên câu vắt qua hai trang có thể kém liền mạch hơn CLI.
- Chế độ Tiết kiệm token:
  - Chữ nằm **trong hình** (ảnh chụp màn hình, biểu đồ dạng ảnh) và chữ xoay không được dịch.
  - Bản dịch dùng Arial / Times New Roman / Courier New để đủ dấu tiếng Việt, nên không giống hệt font gốc.
  - Mỗi đoạn có một kiểu chữ: từ in đậm hoặc nghiêng lẻ trong đoạn sẽ thành kiểu chung của đoạn.
  - Công thức nằm **trong dòng** được chuyển thành chữ: `x_i`, `a/(b+1)`. Công thức phức tạp trong dòng có thể khó đọc; hãy để trang đó dùng Vision hoặc giữ nguyên gốc.
  - Trang có bố cục rất khác thường có thể bị gom sai khối; khi đó cũng dùng Vision hoặc giữ nguyên gốc.
- Cần Microsoft Edge hoặc Chrome để xem trước. Nếu không có, khung bên phải hiện bản dịch dạng chữ.
