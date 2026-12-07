# OpenCreator Studio cho Windows

Tauri mở giao diện Studio trong cửa sổ WebView2 và khởi động máy chủ Rust trên
địa chỉ loopback. Dữ liệu được lưu ở `%LOCALAPPDATA%\OpenCreator`. Đóng Studio
sẽ dừng máy chủ và yêu cầu hủy các tác vụ đang chạy.

Bộ cài NSIS chạy theo tài khoản hiện tại. FFmpeg, FFprobe, yt-dlp và Deno đi kèm.
Nếu Windows thiếu WebView2, bộ cài tải trình cài Evergreen của Microsoft.
Các tính năng dùng dịch vụ AI vẫn cần cấu hình nhà cung cấp trong Studio.

## Build trên Windows x64

Cần Rust với target `x86_64-pc-windows-msvc`, Microsoft C++ Build Tools,
Python 3.11+ và Tauri CLI 2. Chạy từ thư mục gốc repo.

```powershell
python desktop/tauri/build_windows.py
```

Bản cài và tệp SHA-256 nằm trong `target/windows-release`. Các gói tải về được
xác minh SHA-256 và lưu trong `target/windows-deps`. Build lặp lại dùng lại gói
đã tải và chỉ cập nhật những tệp thay đổi.

- Thêm `--verify-with "C:\Program Files\7-Zip\7z.exe"` để kiểm tra các tệp
  trong bộ cài trước khi đưa vào thư mục kết quả.
- Thêm `--no-sign` cho bản thử nội bộ. Khi đầu vào và checksum đầu ra trùng
  khớp, bản chưa ký được dùng lại. Dùng `--force` để nén lại.
- Khi cross-build trên Linux, cấu hình LLVM MinGW, windres và makensis, rồi
  truyền `--target x86_64-pc-windows-gnullvm`. Script lấy WebView2Loader x64
  từ phụ thuộc Rust đã khóa phiên bản và đưa vào bộ cài GNU.
