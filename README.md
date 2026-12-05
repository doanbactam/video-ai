# OpenCreator Rust

Ứng dụng dòng lệnh và web tiếng Việt để tải video YouTube, nhận dạng lời nói, dịch và xuất phụ đề. Có thể dùng video cục bộ hoặc nhập tệp SRT/WebVTT để bỏ qua bước nhận dạng. Giao diện cho phép theo dõi, hủy tác vụ và tải kết quả.

Bản viết lại tham chiếu OpenCreator tại commit `c3987c1c274a248f9df49d2b281648c6a0504d67` và dùng giấy phép Apache-2.0. Phạm vi tập trung vào tải YouTube và xử lý phụ đề. [OpenCreator](https://github.com/krillinai/OpenCreator)

## Cài đặt và chạy

Cần Rust stable và Cargo để build. Cài FFmpeg có `libmp3lame` để trích âm thanh và gắn phụ đề. Với YouTube, cài bản `yt-dlp[default]` hiện hành và Node.js hỗ trợ bởi yt-dlp. Các chương trình này cần có trên `PATH`.

```sh
cargo build --release --locked
./target/release/opencreator serve
```

Mở `http://127.0.0.1:3000/`. Máy chủ mặc định chỉ lắng nghe trên loopback, chạy tối đa hai tác vụ đồng thời và giới hạn mỗi video tải lên ở 1 GiB. Thành phẩm đã hoàn tất được lưu trong `opencreator-data` hoặc thư mục truyền qua `--data`. Dùng `--help` cho các tùy chọn máy chủ.

## Nhà cung cấp nhận dạng và dịch

Các biến môi trường sau được đọc khi chạy. URL phải bao gồm tiền tố API của nhà cung cấp, thường là `/v1`.

| Biến | Mặc định hoặc tác dụng |
| --- | --- |
| `OPENAI_BASE_URL` | `https://api.openai.com/v1` |
| `OPENAI_API_KEY` | Khóa dùng chung |
| `ASR_BASE_URL`, `ASR_API_KEY` | Địa chỉ và khóa riêng cho nhận dạng |
| `ASR_MODEL` | `whisper-1`, cần trả timestamp theo định dạng `verbose_json` |
| `ASR_CONCURRENCY`, `ASR_TIMEOUT_SECS` | 2 yêu cầu đồng thời, 600 giây mỗi yêu cầu |
| `TRANSLATION_BASE_URL`, `TRANSLATION_API_KEY` | Địa chỉ và khóa riêng cho dịch |
| `TRANSLATION_MODEL` | `gpt-4o-mini`, cần hỗ trợ Chat Completions |
| `TRANSLATION_CONCURRENCY`, `TRANSLATION_TIMEOUT_SECS` | 4 yêu cầu đồng thời, 90 giây mỗi yêu cầu |

Tải video và đổi định dạng phụ đề có sẵn dùng được mà không cần cấu hình dịch vụ. Nhận dạng dùng API `/audio/transcriptions`. Dịch dùng API `/chat/completions`. Máy chủ tương thích cục bộ có thể cấu hình khóa riêng rỗng nếu không cần token.

## Dòng lệnh

```sh
# Tải video YouTube mẫu
./target/release/opencreator download \
  --input 'https://www.youtube.com/watch?v=g-bepPPPNE8' --output output/download

# Nhận dạng, dịch và gắn phụ đề có thể bật tắt
./target/release/opencreator run \
  --input 'https://www.youtube.com/watch?v=g-bepPPPNE8' \
  --target Vietnamese --embed --output output/sample

# Dùng video và phụ đề cục bộ
./target/release/opencreator run \
  --input video.mp4 --captions input.srt --target Vietnamese \
  --embed --output output/local

# Chỉ chuyển định dạng hoặc dịch một tệp phụ đề
./target/release/opencreator run --captions input.vtt --output output/captions
```

`--source` nhận mã ngôn ngữ ISO 639-1 gồm hai chữ cái, ví dụ `en`. Nếu bỏ qua, dịch vụ nhận dạng sẽ tự nhận diện. Đầu ra luôn có `source.srt` và `source.vtt` khi tạo phụ đề. Khi dùng `--target`, có thêm `translated.srt` và `translated.vtt`. `--embed` xuất `subtitled.mkv` với một track phụ đề, ưu tiên bản dịch khi có, và giữ nguyên codec của video và âm thanh. Chế độ YouTube xuất kèm `video.<ext>`. CLI in JSON chứa danh sách tệp và thời gian từng bước.

## Benchmark

Pipeline nén âm thanh mono 16 kHz trước khi gửi, chia các bản ghi trên khoảng 10 phút để nhận dạng song song có giới hạn và dịch phụ đề theo lô. Thời điểm kết thúc một đoạn âm thanh có thể rơi giữa từ. Bước gắn phụ đề chép luồng video và âm thanh sang MKV nên tránh mã hóa lại.

Chạy benchmark bằng Python 3. `--baseline-cwd` trỏ đến thư mục chứa `config/config.toml` của CLI Go upstream. Cấu hình cùng máy, video, nhà cung cấp và mô hình cho cả hai bản. Benchmark báo thời gian lượt đầu và trung vị các lượt lặp trên các thư mục đầu ra mới. Đối chiếu số cue, thời lượng phủ và chất lượng bản dịch trước khi kết luận tốc độ.

```sh
python3 scripts/benchmark.py \
  --input 'https://www.youtube.com/watch?v=g-bepPPPNE8' \
  --baseline /path/to/krillinai-cli --baseline-cwd /path/to/upstream-config \
  --target vi --runs 4
```

Thử nghiệm cục bộ với SRT hai câu và dịch vụ mô phỏng cho kết quả trung vị 6,431 ms ở Rust và 13,674 ms ở Go. Hai bản cho cùng nội dung tiếng Việt và timestamp. Bản Go còn xuất thêm phụ đề song ngữ và phụ đề rút gọn. Phép đo này chỉ áp dụng cho nhập và dịch SRT trong môi trường thử nghiệm. Video mẫu trả về HTTP 403 ở proxy Cloud trước bước nhận dạng, nên chưa có số đo tải, nhận dạng và dịch đầu-cuối để kiểm chứng mục tiêu 20×.
