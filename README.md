# OpenCreator Rust

Ứng dụng Web và CLI để tải video, chép lời, biên tập và dịch phụ đề, lồng tiếng, kết xuất từ video nguồn và soạn thảo theo dự án. Bản viết lại dùng giấy phép Apache-2.0 và đối chiếu OpenCreator tại commit `c3987c1c274a248f9df49d2b281648c6a0504d67`. [OpenCreator upstream](https://github.com/krillinai/OpenCreator)

[Ma trận chức năng và kết quả benchmark](docs/PARITY.md)

## Cài đặt

Cần Rust stable và Cargo để build. FFmpeg cần các bộ mã hóa `libmp3lame`, `libx264` và bộ lọc `ass`, `drawtext`. Các luồng kết xuất, cắt clip và dạng sóng cũng dùng `ffprobe`. Tải nguồn trực tuyến dùng bản `yt-dlp[default]` hiện hành và JavaScript runtime được yt-dlp hỗ trợ. Các chương trình này cần có trên `PATH`.

```sh
cargo build --release --locked
./target/release/opencreator serve
```

Mở `http://127.0.0.1:3000/`. Máy chủ lắng nghe trên loopback theo mặc định, cho phép tối đa hai tác vụ đồng thời và giới hạn tệp video tải lên 1 GiB. Tác vụ hoàn tất và tài liệu viết được lưu trong `opencreator-data` hoặc thư mục truyền qua `--data`. Không gian viết nằm tại `/workspace`. Nhập PDF/DOCX có thể cần `pdftotext` và `pandoc`. Lưu PDF qua chức năng in của trình duyệt.

## Luồng xử lý video

Bộ tải hỗ trợ liên kết đơn từ YouTube, Bilibili, X, TikTok, Instagram, Douyin, Facebook, Xiaohongshu, Pinterest và Reddit. Khả năng tải phụ thuộc quyền truy cập của từng nền tảng và phiên bản extractor. Chế độ phân tích trả ID tùy chọn tải video, âm thanh hoặc phụ đề. Có thể cấu hình tệp cookie Netscape của tài khoản do mình quản lý qua `OPENCREATOR_YTDLP_COOKIES_<PLATFORM>`, ví dụ `OPENCREATOR_YTDLP_COOKIES_BILIBILI`.

- **YouTube** hỗ trợ link video, Shorts, Clip và link nhúng. Cài `python -m pip install -U 'yt-dlp[default]'` và Node.js 22 trở lên. Nếu yt-dlp nằm ngoài `PATH`, đặt `OPENCREATOR_YTDLP_PATH` thành đường dẫn tới executable.
- **Bilibili** hỗ trợ link `BV` / `av`, link `b23.tv` và số phần `?p=2`. Bộ tải ghép video và audio DASH, nhận dữ liệu qua các yêu cầu HTTP theo đoạn và kiểm tra khả năng đọc định dạng ở chế độ tự động.
- **Douyin** hỗ trợ nội dung chia sẻ có URL, link rút gọn và link video trực tiếp. Nếu yt-dlp đòi cookie và máy chủ chưa cấu hình cookie, OpenCreator thử trình phát nhúng chính thức trong một phiên Chromium mới. Với video phát công khai, mục **Video · MP4** trả đúng độ phân giải trình phát cung cấp. Cài Node.js, Playwright và Chromium có sandbox cho chế độ này. Có thể đặt `OPENCREATOR_DOUYIN_PLAYWRIGHT_PATH` tới thư mục gói Playwright và `OPENCREATOR_CHROMIUM_PATH` tới executable Chromium. Chế độ này áp dụng cho video phát được công khai qua trình nhúng.

Trên web, bật **Chỉ tải xuống** rồi chọn **Xem định dạng khả dụng**. Bộ tải giới hạn tệp kết quả ở 1 GiB. Các hạn chế truy cập được báo theo nguồn, chẳng hạn proxy, máy chủ tệp hoặc phiên đăng nhập.

```sh
# Xem các định dạng tải
./target/release/opencreator inspect --input 'https://www.youtube.com/watch?v=g-bepPPPNE8'

# Tải video hoặc chỉ định ID định dạng từ bảng phân tích
./target/release/opencreator download \
  --input 'https://www.youtube.com/watch?v=g-bepPPPNE8' --output output/download

# Ưu tiên phụ đề nền tảng, dịch, lồng tiếng và kết xuất dọc
./target/release/opencreator run \
  --input 'https://www.youtube.com/watch?v=g-bepPPPNE8' \
  --target Vietnamese --dub --render vertical --title 'Tiêu đề' --output output/sample

# Nhập phụ đề có sẵn và dùng track phụ đề có thể bật tắt
./target/release/opencreator run --input video.mp4 --captions input.srt \
  --target Vietnamese --embed --output output/local

# Nhập phụ đề độc lập, xuất SRT và WebVTT gốc
./target/release/opencreator run --captions input.vtt --output output/captions

# Kết xuất lại với cấu hình mã hóa nhanh
./target/release/opencreator render --input video.mp4 --captions input.srt \
  --preset very-fast --crf 22 --output output/horizontal.mp4

# Tìm hai đoạn nổi bật và cắt từ video nguồn
./target/release/opencreator run --input video.mp4 --captions input.srt \
  --clips 2 --min-clip-seconds 30 --max-clip-seconds 90 --output output/highlights

# Giọng đọc độc lập
./target/release/opencreator tts --text 'Xin chào' --voice marin --speed 1.1 \
  --instructions 'Đọc rõ, nhịp tự nhiên.' --output output/narration.mp3
```

`--caption-source auto` dùng phụ đề đúng ngôn ngữ từ nền tảng khi có, sau đó dùng nhận dạng. `--caption-source whisper` buộc nhận dạng. `--caption-source platform` yêu cầu phụ đề nền tảng. Có thể chọn `--source` theo mã ngôn ngữ. Khi dịch, kết quả gồm phụ đề nguồn, phụ đề đích, song ngữ và phiên bản ngắn cho video dọc. Chỉnh sửa cue trên web tạo phiên bản mới và giữ các tệp đã xuất trước đó. Chế độ lồng tiếng lưu MP3 riêng. Kết xuất dọc gộp căn khung và in phụ đề trong một lượt mã hóa.

### Xuất riêng đoạn và giữ âm thanh nền

Trong trình biên tập, dùng **Chọn đoạn để xuất** ở một câu phụ đề để kết xuất khoảng thời gian của câu đó thành MP4 ngang hoặc dọc. Bản xuất dùng mốc của câu sau khi chỉnh sửa, giới hạn đoạn theo thời lượng video và đưa timecode phụ đề về đầu đoạn. Chọn **Chỉ giọng lồng tiếng** hoặc **Lồng tiếng · Giữ nền** khi xuất.

### Dịch và rà soát với AI Agent

Trong **Tác vụ mới**, chọn ngôn ngữ đích và bật **Dịch và rà soát với AI Agent**. Agent lập bảng tên riêng từ toàn bộ lời thoại, dịch mọi nhóm câu cùng lúc với vài câu gốc liền kề làm ngữ cảnh, rồi đối chiếu bản nháp với câu gốc trên các cửa sổ lệch nửa nhóm và chỉ trả về những câu cần sửa. Ứng dụng giữ mốc thời gian gốc, tự dịch lại câu bị thiếu, câu còn sót chữ nguồn và câu viết sai tên trong bảng. Bảng thuật ngữ có thể nhập thêm theo dạng `陆灵 = Lục Linh`, mỗi dòng một cặp và tối đa 64 cặp trong 4 KiB. Khi trùng tên gốc, cách viết người dùng nhập được ưu tiên.

Chế độ này dùng cấu hình dịch hiện có (`TRANSLATION_*`). Mỗi nhóm cần một lượt dịch và một lượt rà soát, cùng một lượt lập tên riêng cho cả tác vụ nếu bảng nhập chưa đủ 64 mục. Chế độ mặc định dịch một lượt cho mỗi nhóm và vẫn tự sửa câu thiếu hoặc còn sót chữ nguồn. Khi dịch vụ báo bận (HTTP 429 hoặc 5xx), yêu cầu được thử lại tối đa bốn lần. Kết quả `run` ghi `translation_usage` gồm số lượt gọi, số token, số lượt thử lại, số câu đã sửa và số câu được rà soát thay đổi.

```sh
opencreator run --captions goc.srt --source zh --target Vietnamese \
  --translation-agent --glossary ten-rieng.txt --output output/dich-ai
```

Qua MCP, truyền `translation_agent: true` và tùy chọn `glossary` dạng chuỗi vào `start_job`.

Với phụ đề đã in ở đáy video, chọn MP4 và mở **Bỏ phụ đề in sẵn ở mép dưới**. Điều chỉnh mức cắt đến khi chữ cũ nằm ngoài khung nét đứt, rồi xuất đoạn hoặc cả video với bản dịch đã chọn. Video giữ tỷ lệ khung hình và in phụ đề mới trên nền chuyển sắc mỏng. Với CLI, dùng `opencreator render --input video.mp4 --captions ban-dich.srt --cut-bottom-percent 11 --output video-viet.mp4`. Tùy chọn này xử lý phụ đề nằm trong dải bị cắt. Chữ ở giữa khung hoặc các góc cần xử lý theo cảnh.

Bước giữ nền cần `demucs` và mô hình `htdemucs`, cùng dịch vụ TTS đã cấu hình. Cài Demucs trong môi trường Python có PyTorch/TorchAudio tương thích và thêm binary vào `PATH`. Lượt đầu có thể tải mô hình. Có thể cấu hình worker khác qua `OPENCREATOR_BACKGROUND_SEPARATOR`, một executable nhận hai đối số đường dẫn WAV nguồn và WAV phần nền. WAV phần nền phải khớp thời lượng WAV nguồn. MKV và MP4 dùng giọng lồng tiếng đã chọn. Khi có âm thanh nguồn và chọn giữ nền, bản xuất dùng `dubbed-mix.m4a` chứa giọng lồng tiếng và phần nền. Video không có track âm thanh dùng trực tiếp giọng lồng tiếng. Chất lượng tách lời thoại thay đổi theo độ chồng lấp của tiếng nói, tiếng hát và các âm thanh khác.

Khi xuất lại cùng khoảng thời gian của một video, máy chủ có thể tái sử dụng nền do Demucs đã tách, kể cả sau khi lưu một bản sửa phụ đề. Giọng lồng được tạo từ phụ đề đang chọn. Bộ nhớ đệm dùng trong phiên máy chủ hiện tại. Sau khi máy chủ tắt đột ngột, tác vụ đã nhận vẫn có mã tra cứu và được ghi là gián đoạn. Có thể mở lại nguồn hoặc phiên bản phụ đề đã lưu để xuất lại.

```sh
./target/release/opencreator run --input video.mp4 --captions tieng-viet.srt \
  --dub --keep-background --embed --output output/dubbed
```

## Dịch vụ AI

Các API tương thích OpenAI thường cần tiền tố URL `/v1`. Mỗi nhóm tương thích OpenAI có thể ghi đè URL và khóa bằng biến `<NHÓM>_BASE_URL` và `<NHÓM>_API_KEY`. Nếu bỏ qua, ứng dụng dùng `OPENAI_BASE_URL` và `OPENAI_API_KEY`. Chế độ tải thuần, phân tích nguồn, chỉnh cue, đổi định dạng và kết xuất từ phụ đề có sẵn không cần dịch vụ AI.

| Nhóm | Giao diện và cấu hình chính |
| --- | --- |
| `ASR` | API Audio Transcriptions, mặc định `whisper-1`. Cần trả timestamp theo định dạng `verbose_json` |
| `TRANSLATION` | Chat Completions, mặc định `gpt-4o-mini`. Dịch song song theo nhóm câu, giữ thứ tự và timestamp. Chọn Claude Code qua `TRANSLATION_ENGINE=claude-code` |
| `TTS` | Audio Speech mặc định dùng `gpt-4o-mini-tts` và giọng `marin`. Chọn ElevenLabs qua `TTS_ENGINE=elevenlabs` |
| `CLIP` | Chat Completions, mặc định `gpt-4o-mini`. Chọn đoạn hoàn chỉnh dựa trên transcript |
| `WRITING` | Chat Completions streaming, mặc định `gpt-4o-mini`. Dùng cho mẫu bài viết, bài đăng, kịch bản và trợ lý viết |

ElevenLabs đọc văn bản, xuất MP3/WAV qua CLI và lồng tiếng theo mốc phụ đề. Trong ứng dụng cục bộ, mở **Cài đặt → ElevenLabs** để lưu API key và Voice ID, rồi chọn **ElevenLabs** trong mục **Giọng đọc**. Voice ID ở từng tác vụ có thể ghi đè giọng mặc định. Với CLI hoặc máy chủ dùng biến môi trường, đặt `ELEVENLABS_API_KEY` trong môi trường chạy rồi dùng:

```sh
export TTS_ENGINE=elevenlabs
export ELEVENLABS_VOICE='voice-id'
./target/release/opencreator tts --text 'Xin chào' --output narration.mp3
```

Mô hình mặc định `eleven_flash_v2_5` hỗ trợ tiếng Việt và có thể đổi bằng `ELEVENLABS_MODEL`. `TTS_SPEED` chấp nhận 0,7–1,2 khi dùng ElevenLabs. Mặc định lồng tiếng gửi tối đa hai yêu cầu đồng thời mỗi tác vụ, có thể chỉnh bằng `TTS_CONCURRENCY`. Tính năng **Cách đọc** dùng API tương thích OpenAI.

Dịch phụ đề có thể chạy qua Claude Code đã đăng nhập trên máy, không cần khóa API. Cài [Claude Code](https://code.claude.com/docs/en/setup), chạy `claude` một lần để đăng nhập bằng tài khoản của bạn, rồi mở **Cài đặt → Dịch phụ đề → Cách dịch** và chọn **Claude Code**, hoặc đặt biến môi trường:

```sh
export TRANSLATION_ENGINE=claude-code
export TRANSLATION_MODEL=sonnet        # mặc định; nhận cả haiku, opus hoặc mã mô hình đầy đủ
export TRANSLATION_CONCURRENCY=16      # số tiến trình claude chạy cùng lúc, tối đa 32
./target/release/opencreator run --captions goc.srt --source zh --target Vietnamese --output output/dich
```

Mỗi yêu cầu chạy một tiến trình `claude -p` không công cụ, không MCP, không đọc cài đặt hay lưu phiên, dùng khoảng 140 MB bộ nhớ. OpenCreator không đọc, không lưu và không chuyển tiếp thông tin đăng nhập của Claude Code. Nếu môi trường có `ANTHROPIC_API_KEY`, Claude Code dùng khóa đó thay cho gói thuê bao. `TRANSLATION_EFFORT` (`low` đến `max`) đặt mức suy luận cho lượt dịch, `OPENCREATOR_CLAUDE_BIN` chỉ tới tệp chạy khác. Việc dùng gói thuê bao tuân theo điều khoản của Anthropic dành cho tài khoản của bạn.

Nhận dạng cục bộ có thể chạy Whisper.cpp mà không cần khóa AI.

```sh
export ASR_ENGINE=whisper-cli
export ASR_WHISPER_MODEL=/path/to/ggml-tiny.bin
export ASR_WHISPER_BIN=/path/to/whisper-cli
./target/release/opencreator serve
```

Giữ ngôn ngữ gốc để xuất transcript mà không gọi dịch vụ dịch.

## Không gian làm việc và vận hành

- `/agent` dùng Codex CLI trong thư mục dữ liệu riêng của OpenCreator. Các phiên Agent dùng phạm vi đọc riêng theo dự án. Codex dùng `<data>/agent/codex-runtime`. Đặt `OPENCREATOR_CODEX_BIN` và `OPENCREATOR_CODEX_API_KEY` khi cần. Máy chủ MCP trong `<data>/agent/codex` có danh sách riêng.
- `/extensions` quản lý Skill và bộ nhớ chung, theo dự án hoặc theo hội thoại. Agent nhận những Skill được chọn và những ghi chú được bật khi người dùng chọn dùng bộ nhớ. Danh sách MCP đọc từ cấu hình Codex riêng của ứng dụng.
- `/schedules` lưu lịch lặp, lịch sử và kết quả cho quy trình media dựa trên liên kết hoặc tệp xuất có sẵn. Máy chủ phải chạy để nhận lịch.
- `/settings` hiển thị công cụ và cấu hình nhà cung cấp. Khi phục vụ trên loopback, có thể lưu cấu hình cục bộ. Biến môi trường ưu tiên cao hơn và khóa dùng chung chỉ được gửi tới URL API chung đã cấu hình.
- Desktop Linux dùng launcher Rust và cửa sổ ứng dụng Chromium với hồ sơ tạm. [Hướng dẫn launcher](desktop/README.md)

Có thể tải lên WAV, MP3, M4A, FLAC và các định dạng âm thanh thông dụng. Ở chế độ Whisper cục bộ, WAV PCM mono 16 kHz đã chuẩn hóa đi thẳng qua quá trình nhập không suy hao. Kết xuất video và cắt clip cần nguồn có hình.

## Benchmark

Dùng cùng video, nhà cung cấp, mô hình, font và cấu hình codec khi so sánh. Chọn `--render horizontal` hoặc `--render vertical` để đo riêng kết xuất. `--source-only` đo đường đi nhận dạng và xuất phụ đề gốc. Driver ghi lại thông tin stream và hash khung hình của đầu ra kết xuất.

```sh
python3 scripts/benchmark.py \
  --input 'https://www.youtube.com/watch?v=g-bepPPPNE8' \
  --baseline /path/to/krillinai-cli --baseline-cwd /path/to/upstream-config \
  --target vi --runs 4
```

Kết quả hiện tại gồm phép đo đầu ra khớp hoàn toàn ở kết xuất ngang, kết xuất dọc một lượt với đặc tính stream tương đương, và các kịch bản phụ đề sử dụng dịch vụ mô phỏng. Mục tiêu 20× đầu-cuối trên video mẫu vẫn đang chờ xác minh vì proxy Cloud trả HTTP 403 khi tải. Bảng đối chiếu ghi cụ thể những phần đã triển khai, phần mới đạt một phần và các kiểm thử còn thiếu. [Ma trận chức năng và kết quả benchmark](docs/PARITY.md)

## Dùng OpenCreator qua MCP với Claude Code và Codex

OpenCreator có máy chủ MCP qua stdio, viết bằng SDK chính thức `rmcp`. Máy chủ phục vụ đặc tả MCP `2026-07-28` (không bắt tay, có `server/discover`) và các client bắt tay bằng `initialize` ở phiên bản `2025-11-25`, `2025-06-18` và `2024-11-05`. Khởi động dịch vụ Rust trên cùng máy rồi đăng ký tiến trình MCP bằng đường dẫn tuyệt đối đến binary.

```sh
cargo build --release --locked
./target/release/opencreator serve --bind 127.0.0.1:3000
```

```sh
# Claude Code
claude mcp add opencreator -- /path/to/opencreator mcp --server 127.0.0.1:3000 --input-dir /path/to/media

# Codex
codex mcp add opencreator -- /path/to/opencreator mcp --server 127.0.0.1:3000 --input-dir /path/to/media
```

Trong phiên Claude Code hoặc Codex có kết nối MCP, có thể yêu cầu: “Dịch `video.mp4` từ Trung sang Việt. Đọc lại phụ đề, sửa tên riêng, lưu phiên bản rồi xuất MKV với phụ đề bật tắt.” Dịch vụ OpenCreator vẫn cần cấu hình nhận dạng và dịch tương ứng. `--input-dir` cho phép tệp cục bộ trong một thư mục được chỉ định. Bỏ tùy chọn này để dùng URL nguồn và các tác vụ đã có.

Yêu cầu trên gói trong ba lượt gọi công cụ:

1. `start_job` với `wait_s` chờ tác vụ xong và trả trạng thái kèm số câu đáng ngờ.
2. `get_cues` với `only: "flagged"` chỉ trả những câu cần xem lại.
3. `save_revision` với `edits`, `export` và `wait_s` lưu bản sửa rồi xuất video.

Khi trạng thái có `terminal: false`, gọi `get_job` với `wait_s` để chờ tiếp. Các công cụ trả trạng thái dùng cùng một cấu trúc: `id`, `stage`, `terminal`, `error`, `parent_id`, `artifacts` (tên tệp và `download_url`) và `cues` (`total`, `flagged`).

| Công cụ | Chức năng |
| --- | --- |
| `inspect_video` | Phân tích một liên kết hoặc nội dung chia sẻ và liệt kê định dạng tải khả dụng. |
| `start_job` | Tải, nhận dạng, dịch, lồng tiếng hoặc kết xuất, rồi chờ tối đa `wait_s` giây (0–300, mặc định 45). Nhận thêm `translation_agent`, `glossary`, `native_captions`, `embed`, `render`, `title`, `dub`, `keep_background`, `voice` và `clips`. Để tải một định dạng cụ thể, dùng `download_only` và `download_option` lấy từ `inspect_video`. |
| `get_job` | Xem giai đoạn, lỗi và liên kết tải kết quả. Chờ tối đa `wait_s` giây (mặc định 30) và gửi `notifications/progress` mỗi khi giai đoạn đổi nếu client kèm `progressToken`. Hủy yêu cầu chỉ dừng việc chờ. |
| `get_cues` | Đọc phụ đề gốc và bản dịch dạng văn bản gọn, mỗi câu một hàng. Lọc bằng `only`, `query`, phân trang bằng `offset` và `limit` (1–500, mặc định 200). Truyền `glossary` để đánh dấu câu thiếu cách dịch quy định. |
| `save_revision` | Sửa văn bản theo chỉ số câu và tạo phiên bản mới, giữ mốc thời gian. Truyền `export` để xuất ngay phiên bản vừa lưu. |
| `export_video` | Xuất MKV có track phụ đề hoặc MP4 có phụ đề in sẵn, rồi chờ tối đa `wait_s` giây. Truyền `segment` với `start_ms` và `end_ms` để xuất đoạn MP4. Dùng `cut_bottom_percent` (1–30) để bỏ dải phụ đề in cứng ở đáy. Dùng `dub` để chỉ lồng tiếng hoặc `keep_background` để lồng tiếng và giữ âm thanh nền. |
| `cancel_job` | Dừng một tác vụ đang chờ hoặc đang chạy. Tác vụ đã xong được giữ nguyên. |
| `list_jobs` | Liệt kê các tác vụ và phiên bản vừa hoàn tất, mới nhất trước (tối đa 50). |

`get_cues` mở đầu bằng dòng `cues <đầu>-<cuối>/<tổng> next_offset=<n|none> flagged=<k>`. Mỗi hàng sau đó gồm chỉ số, `start_ms`, `duration_ms`, câu gốc, bản dịch và các cờ, cách nhau bằng tab. Dấu xuống dòng trong câu hiện thành ` ⏎ `, và `save_revision` nhận lại đúng ký hiệu này.

| Cờ | Ý nghĩa |
| --- | --- |
| `empty` | Bản dịch rỗng. |
| `same` | Bản dịch trùng nguyên văn câu gốc. |
| `script` | Bản dịch còn chữ thuộc hệ chữ của câu gốc, ví dụ chữ Hán trong câu tiếng Việt. |
| `fast` | Hơn 20 ký tự mỗi giây, không tính khoảng trắng. |
| `long` | Dài hơn 2 dòng × 42 cột. |
| `dup` | Lặp lại bản dịch của câu ngay trước dù câu gốc khác. |
| `term` | Câu gốc chứa thuật ngữ trong `glossary` nhưng bản dịch thiếu cách dịch quy định. |

Lỗi do tham số hoặc do dịch vụ trả về nằm trong kết quả công cụ với `isError: true` để mô hình tự sửa. Tên công cụ lạ là lỗi giao thức `-32602`. Nhật ký chẩn đoán ghi ra stderr.

Kết nối này dành cho client MCP chạy được tiến trình cục bộ, ví dụ Claude Code và Codex CLI. ChatGPT Web và claude.ai cần một lớp MCP từ xa có xác thực và cấu hình kết nối riêng. Kiểm thử tích hợp dùng Python MCP SDK, JSON-RPC thô, FFmpeg thật và bản dịch thật qua Claude Code CLI (`TRANSLATION_ENGINE=claude-code`). Thêm `--mock-model` để kiểm tra phần giao thức khi máy chưa có Claude Code.

```sh
python3 scripts/check_mcp.py
python3 scripts/check_mcp.py --mock-model
```
