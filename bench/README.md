# bench/ — nền tảng đo cho OpenCreator

Mục tiêu: mọi phát biểu "dịch tốt hơn" hay "nhanh hơn N lần" phải có con số đo lại được.
Không tệp nào ở đây sửa mã Rust. Dữ liệu lớn nằm ngoài kho mã, trong thư mục cache (`$BENCH_CACHE`).

| Tệp | Việc |
| --- | --- |
| `DATA.md` | Nguồn gốc, giấy phép, cách xử lý và hạn chế của từng bộ dữ liệu |
| `fetch_data.py`, `remotezip.py` | Dựng lại `bench/data/` từ OPUS OpenSubtitles (chỉ tải vài tệp trong zip nhiều GB bằng HTTP Range) |
| `glossaries/*.txt` | Bảng thuật ngữ viết tay đã đối chiếu với bản tham chiếu |
| `score.py` | Chấm một bản dịch SRT: chrF++/BLEU/COMET và các phép kiểm tra xác định |
| `selftest_score.py` | Chứng minh `score.py` phân biệt được bản tốt và bản bị làm hỏng có chủ đích |
| `mock_llm.py` | Máy chủ giả `/v1/chat/completions` có độ trễ, giới hạn tốc độ, lỗi, SSE giống nhà cung cấp thật |
| `run_speed.py` | Đo khâu dịch (`opencreator run --captions …`) với mock, nhà cung cấp thật hoặc Claude Code |
| `run_pipeline.py` | Đo TOÀN quy trình trên video thật (trích âm thanh → chép lời → dịch → kết xuất) |
| `stage_bench.py` | Đo riêng từng khâu và các phương án (whisper.cpp, ffmpeg), tính CER, SSIM/PSNR |
| `results/` | Kết quả đã đo (JSON) |

## Cài đặt một lần

```sh
export BENCH_CACHE=/duong/dan/co/cho/trong       # vài GB: mô hình whisper, COMET, video
python3 -m venv "$BENCH_CACHE/venv"
"$BENCH_CACHE/venv/bin/pip" install sacrebleu tiktoken          # đủ cho score.py và mock_llm.py
"$BENCH_CACHE/venv/bin/pip" install torch --index-url https://download.pytorch.org/whl/cpu
"$BENCH_CACHE/venv/bin/pip" install unbabel-comet               # chỉ khi cần --comet (mô hình 2,3 GB)
PY="$BENCH_CACHE/venv/bin/python"

# Dữ liệu phụ đề (khoảng 1,5 phút, tải ~60 MB chỉ mục + ~100 MB theo Range)
python3 -I bench/fetch_data.py --cache "$BENCH_CACHE"

# whisper.cpp + mô hình (cho run_pipeline.py / stage_bench.py)
git clone --depth 1 https://github.com/ggml-org/whisper.cpp "$BENCH_CACHE/whisper/src"
cmake -S "$BENCH_CACHE/whisper/src" -B "$BENCH_CACHE/whisper/src/build" -DCMAKE_BUILD_TYPE=Release
cmake --build "$BENCH_CACHE/whisper/src/build" -j4
mkdir -p "$BENCH_CACHE/whisper/models" "$BENCH_CACHE/video"
for m in ggml-base.bin ggml-small.bin ggml-large-v3-turbo-q5_0.bin ggml-large-v3-turbo.bin; do
  curl -L -o "$BENCH_CACHE/whisper/models/$m" "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/$m"
done
curl -L -o "$BENCH_CACHE/whisper/models/ggml-silero-v5.1.2.bin" \
  https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin
curl -L -o "$BENCH_CACHE/video/voa-aukus-2021.mp4" \
  https://archive.org/download/twitter-1441583232772976641/1441583232772976641.mp4
```

Phiên đã đo dùng `BENCH_CACHE=/tmp/claude-0/s/285623183620/scratchpad/bench-data` và venv ở
`/tmp/claude-0/s/285623183620/scratchpad/bench-venv` (thư mục tạm, có thể bị xoá; các lệnh trên dựng lại được).

## Chấm chất lượng

```sh
D=bench/data/zh-vi/the-grandmaster-2013
$PY bench/score.py --source $D/source.srt --hypothesis out/translated.srt \
    --reference $D/reference.vi.srt --glossary bench/glossaries/the-grandmaster-2013.txt [--comet]
$PY bench/selftest_score.py            # phải in "passed": true
```

Cách đọc kết quả:

- `metrics.chrf_pp`, `metrics.bleu`: sacrebleu, chữ ký in kèm (`chrF2++ nc:6 nw:2`, `BLEU tok:13a`). Tiếng Việt viết cách
  từng âm tiết nên tokenizer `13a` cho BLEU theo âm tiết; chrF++ ít phụ thuộc cách tách từ hơn và là chỉ số chính.
  `*_normalized` bỏ hoa/thường và dấu câu (phụ đề do người hâm mộ làm chấm câu rất tuỳ tiện).
- `metrics.comet` (tuỳ chọn `--comet`): `Unbabel/wmt22-comet-da`, chạy được trên CPU ở đây: 988 cue mất khoảng
  80 giây trên 4 nhân. Cần `HF_HOME` trỏ tới chỗ có ≥ 3 GB. `wmt22-cometkiwi-da` (không cần tham chiếu) bị khoá (HTTP 401).
- `checks.*`: không cần tham chiếu. `untranslated` (còn chữ nguồn, giống hệt nguồn, câu ≥ 5 từ không có chữ cái tiếng Việt),
  `numbers` (số trong nguồn không có trong bản dịch; hiểu chữ số Ả Rập, số chữ Hán ≥ 10 hoặc dạng năm, số viết bằng chữ
  tiếng Anh ≥ 2; phía đích hiểu số viết bằng chữ tiếng Việt và Hán-Việt), `glossary`, `consistency` (một chuỗi nguồn lặp lại
  có bao nhiêu cách dịch; với nguồn chữ Latin còn có tỉ lệ giữ nguyên tên riêng), `reading_speed` (ký tự/giây, mặc định
  ngưỡng 20), `empty_or_missing_rate`, `cues.*` (số cue khớp với nguồn).
- `reference_floor`: cùng các phép kiểm tra chạy trên bản tham chiếu của người. Người dịch cũng bỏ số, cũng dịch một câu
  lặp theo nhiều cách. So bản dịch máy với mức sàn này, đừng so với 0.

Hạn chế đã biết: phép kiểm tra số bằng chữ là heuristic (ví dụ "两" chỉ được tính khi đi trong số ≥ 10; "one" bị bỏ qua);
độ nhất quán theo "chuỗi nguồn lặp lại" có mức sàn cao ở lời thoại ngắn ("走" có thể là "Đi" hoặc "Cút đi") — với tên riêng
hãy dùng bảng thuật ngữ.

## Đo tốc độ khâu dịch

```sh
# mock (mặc định): mỗi lượt chạy khởi động một mock mới
$PY bench/run_speed.py --captions bench/data/zh-vi/14-blades-2010/source.srt --source zh --runs 3
$PY bench/run_speed.py --captions … --source zh --agent --runs 3
$PY bench/run_speed.py --captions … --mock-arg=--error-rate=0.02 --mock-arg=--malformed-rate=0.02
# nhà cung cấp thật (khoá lấy từ biến môi trường TRANSLATION_API_KEY / OPENAI_API_KEY)
$PY bench/run_speed.py --captions … --base-url https://api.openai.com/v1
# Claude Code đã đăng nhập
$PY bench/run_speed.py --captions … --engine claude-code --keep out/
```

`mock_llm.py` — tham số mặc định và nguồn (đọc ngày 2026-12-08):

| Tham số | Mặc định | Nguồn |
| --- | --- | --- |
| `--ttft-ms` | 1590 | <https://artificialanalysis.ai/models/gpt-4o-mini> — "time to first answer token 1.59s" (API của OpenAI) |
| `--tokens-per-sec` | 65 | cùng trang — "output speed 65 tok/s". Con số này đã gồm cả thời gian chờ token đầu, nên mock hơi bi quan |
| `--jitter` | 0,25 | GIẢ ĐỊNH (độ lệch log-normal); không có số công bố |
| `--rpm` / `--tpm` | 5000 / 2 000 000 | <https://platform.openai.com/docs/models/gpt-4o-mini> — bậc trả phí thấp nhất ("Build") |
| `--context-window` / `--max-output-tokens` | 128 000 / 16 384 | cùng trang |
| `--error-rate`, `--malformed-rate`, `--fence-rate` | 0 | tắt mặc định để số gốc ổn định; bật khi thử độ bền |
| `--burst-seconds` | 60 | GIẢ ĐỊNH: được tiêu hết hạn mức một phút trong một lần; OpenAI có thể áp theo khoảng ngắn hơn |

Số token đếm bằng `tiktoken o200k_base` nếu cài được, nếu không thì ước lượng (0,86 token/chữ Hán; 3,1 ký tự/token tiếng
Việt; 4,2 ký tự/token tiếng Anh — đo trên dữ liệu ở đây). Nội dung trả lời lấy từ bản tham chiếu của bộ dữ liệu (khớp theo
văn bản nguồn), nên số token đầu ra sát bản dịch thật. Mock nhận ra 3 loại prompt của `src/provider.rs` (dịch thường, lập
thuật ngữ, agent nháp/rà soát), hỗ trợ `stream: true`, `response_format` (khi có thì luôn trả JSON hợp lệ) và một định dạng
dòng `id|văn bản` cho các thiết kế prompt gọn hơn sau này. Muốn mock hiểu định dạng prompt mới: sửa `classify()` và
`build_reply()`.

Mock KHÔNG đo được: chất lượng dịch (nó trả bản tham chiếu), hành vi xếp hàng thật của nhà cung cấp, độ trễ mạng.

## Đo toàn quy trình và từng khâu

```sh
W=$BENCH_CACHE
python3 bench/run_pipeline.py --video $W/video/voa-aukus-2021.mp4 --source zh --runs 3 --mode render \
    --whisper-bin $W/whisper/src/build/bin/whisper-cli --whisper-model $W/whisper/models/ggml-small.bin \
    --output bench/results/pipeline-baseline.json          # thêm --agent, hoặc --mode embed
python3 bench/stage_bench.py asr --whisper … --model … --wav audio.wav --label ten --out dir [--threads N] [--vad silero.bin]
python3 bench/stage_bench.py asr-split --parts 4 --threads-each 1 …
python3 bench/stage_bench.py render --video V --ass subtitles.ass --output o.mp4 --label ten --preset ultrafast
python3 bench/stage_bench.py quality --candidate o.mp4 --reference base.mp4 --label ten
python3 bench/stage_bench.py cer --reference a.srt --hypothesis b.srt --label ten
```

Mỗi phép đo ghi kèm `load1_before` (tải trung bình 1 phút của máy trước khi chạy). Máy đo là máy dùng chung 4 nhân;
số đo có tải nền cao cần đọc dè dặt.
