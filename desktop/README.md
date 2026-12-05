# OpenCreator Desktop cho Linux

Launcher Rust mở giao diện OpenCreator trong cửa sổ ứng dụng Chromium hoặc Chrome. Launcher khởi động một tiến trình dịch vụ riêng trên địa chỉ loopback và cổng do hệ điều hành cấp. Đóng cửa sổ sẽ dừng tiến trình dịch vụ. Video, phụ đề và dự án lưu trong thư mục dữ liệu được giữ lại qua các lần mở.

## Build và chạy

Cần cài Rust, Chromium hoặc Chrome, môi trường đồ họa Linux và các công cụ của luồng xử lý ở README chính. Chạy các lệnh từ thư mục gốc dự án.

```sh
cargo build --release --locked
cargo build --release --locked --manifest-path desktop/Cargo.toml

./desktop/target/release/opencreator-desktop --server ./target/release/opencreator
```

Dùng `--check` để xác minh máy chủ và trình duyệt mà không mở cửa sổ. Dùng `--browser /đường/dẫn/tới/chromium` nếu trình duyệt nằm ngoài vị trí cài đặt tiêu chuẩn.

```sh
./desktop/target/release/opencreator-desktop --server ./target/release/opencreator --check
```

Dữ liệu mặc định ở `$XDG_DATA_HOME/opencreator` hoặc `$HOME/.local/share/opencreator`. Dùng `--data <thư_mục>` để chọn vị trí khác. Chromium dùng hồ sơ tạm dành riêng cho cửa sổ ứng dụng. Chuyển ngữ và lồng tiếng dùng cùng cấu hình môi trường với dịch vụ Rust.

## Cài vào menu ứng dụng

Đặt `opencreator-desktop` và `opencreator` cạnh nhau trong một thư mục trên `PATH`. Ví dụ cài cho tài khoản hiện tại.

```sh
install -D -m 0755 target/release/opencreator "$HOME/.local/bin/opencreator"
install -D -m 0755 desktop/target/release/opencreator-desktop "$HOME/.local/bin/opencreator-desktop"
install -D -m 0644 desktop/opencreator.desktop "${XDG_DATA_HOME:-$HOME/.local/share}/applications/opencreator.desktop"
```

Bản này dành cho Linux và dùng Chromium hoặc Chrome đã cài sẵn. Các gói cài đặt desktop theo hệ điều hành chưa được phát hành cho bản viết lại.
