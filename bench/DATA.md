# Dữ liệu đo: nguồn gốc, giấy phép, cách xử lý

Tất cả dữ liệu ở đây là dữ liệu thật do người làm. Không có câu nào do máy sinh ra, trừ khi ghi rõ.
`bench/data/` được dựng lại bằng `bench/fetch_data.py` và bị `.gitignore` chặn: phụ đề phim là tác phẩm phái sinh
của phim có bản quyền, chỉ nên dùng nội bộ để đo, không nên đưa lên kho mã công khai.

## 1. Phụ đề song ngữ có mốc thời gian (đo chất lượng dịch)

**Nguồn:** OPUS OpenSubtitles v2018 — <https://opus.nlpl.eu/OpenSubtitles-v2018.php>, tệp tại
`https://object.pouta.csc.fi/OPUS-OpenSubtitles/v2018/` (`xml/vi-zh_cn.xml.gz`, `xml/en-vi.xml.gz` là chỉ mục căn chỉnh
câu; `raw/zh_cn.zip`, `raw/en.zip`, `raw/vi.zip` là phụ đề thô theo từng phim, có thẻ `<time>`).

**Giấy phép:** tệp LICENSE của OPUS ghi "The data set comes with the same license as the original sources" — tức
không có giấy phép mở rõ ràng. OPUS yêu cầu: dẫn liên kết <http://www.opensubtitles.org/> và trích
P. Lison & J. Tiedemann (2016), *OpenSubtitles2016: Extracting Large Parallel Corpora from Movie and TV Subtitles*, LREC 2016.
Dùng cho nghiên cứu/đo nội bộ; không phân phối lại.

**Mốc thời gian:** THẬT, lấy từ tệp phụ đề ngôn ngữ nguồn (không sinh theo độ dài câu). Ngoại lệ duy nhất: khi OPUS tách
một khối phụ đề thành hai câu (ví dụ hai lời thoại "- A - B"), hai câu dùng chung một khoảng thời gian; script chia khoảng
đó theo tỉ lệ độ dài chữ và đánh dấu `"timing": "split-shared-block"` trong `pairs.jsonl` (cột "chia khối" dưới đây).

**Căn chỉnh:** dùng liên kết câu–câu của OPUS (căn theo thời gian chồng lấn). Một liên kết = một cue. Bỏ liên kết chỉ có một
phía, và liên kết có điểm `overlap` < 0,4. Liên kết n–m được nối bằng dấu cách. Cue nguồn và cue tham chiếu có cùng số
thứ tự và cùng mốc thời gian, nên `source.srt` và `reference.vi.srt` khớp từng dòng.

| Cặp | Thư mục `bench/data/…` | Phim (IMDb) | Số cue | 1–1 / gộp | Bỏ đi | Chia khối |
| --- | --- | --- | ---: | --- | ---: | ---: |
| zh→vi | `zh-vi/14-blades-2010` | 锦衣卫 (tt1442571) | 349 | 240 / 109 | 23 | 2 |
| zh→vi | `zh-vi/kung-fu-killer-2014` | 一个人的武林 (tt2952602) | 862 | 789 / 73 | 67 | 2 |
| zh→vi | `zh-vi/the-grandmaster-2013` | 一代宗师 (tt1462900) | 988 | 800 / 188 | 5 | 10 |
| zh→vi | `zh-vi/red-cliff-2-2009` | 赤壁2 (tt1326972) | 1053 | 892 / 161 | 138 | 4 |
| zh→vi | `zh-vi/american-dreams-in-china-2013` | 中国合伙人 (tt2278392) | 1551 | 1378 / 173 | 19 | 2 |
| en→vi | `en-vi/tv-episode-tt4719650-2015` | tập phim truyền hình (tt4719650) | 376 | 371 / 5 | 0 | 46 |
| en→vi | `en-vi/a-little-princess-1995` | A Little Princess (tt0113670) | 888 | 882 / 6 | 3 | 223 |
| en→vi | `en-vi/sherlock-holmes-2009` | Sherlock Holmes (tt0988045) | 1479 | 1445 / 34 | 25 | 504 |
| en→vi | `en-vi/rear-window-1954` | Rear Window (tt0047396) | 1557 | 1500 / 57 | 20 | 537 |

Mỗi thư mục có: `source.srt`, `reference.vi.srt`, `pairs.jsonl` (start_ms, end_ms, source, reference, id câu OPUS,
overlap, timing), `meta.json` (đường dẫn tài liệu OPUS, siêu dữ liệu của tệp phụ đề, số đếm ở bảng trên).
Tên phim suy ra từ mã IMDb trong đường dẫn OPUS và nội dung lời thoại; tập phim tt4719650 chưa xác định được tên.

### Những điều phải biết khi đọc điểm số

- Cả 5 bộ zh→vi là phim gốc tiếng Trung (siêu dữ liệu OPUS: `original` = Mandarin/Cantonese), phụ đề nguồn là chữ giản thể.
  Bản tiếng Việt là phụ đề do người hâm mộ làm; không biết họ dịch từ tiếng Trung hay qua bản tiếng Anh.
  Bốn bộ en→vi: phim/tập phim gốc tiếng Anh.
- Trường `machine_translated` của OPUS bằng 0 ở mọi tệp đã chọn, nhưng trường này KHÔNG đáng tin: bộ thử
  `en/2015/3733778` cũng ghi 0 mà bản tiếng Việt rõ ràng là dịch máy ("Tôi nhận được mệt mỏi của đi ngủ…"). Vì vậy mọi
  bộ đều được đọc bằng mắt trước khi nhận.
- Đã loại sau khi đọc: `tt3733778` (tham chiếu là dịch máy), `tt3612432` (bản "tiếng Anh" là bản dịch tồi từ tiếng Thái),
  `tt1425257` và `tt1460743` (tham chiếu dịch thoát qua tiếng Anh, tên riêng sai), `tt1220719` (tệp gắn nhãn zh_cn nhưng là
  chữ phồn thể, chỉ là đĩa 2/2).
- Kiểm tra bằng mắt 20 dòng ngẫu nhiên mỗi bộ (seed 20261208, 180 dòng): căn chỉnh đúng ở khoảng 95 %. Lỗi còn lại là
  tham chiếu bỏ bớt ý (ví dụ cue 186 và 247 của `14-blades`), lệch một dòng (cue 527 của `kung-fu-killer`, cue 313–314 của
  `the-grandmaster`), hoặc dịch thoát. Tham chiếu của người cũng bỏ số và đổi cách gọi; vì vậy `score.py` luôn in
  `reference_floor` (cùng phép kiểm tra chạy trên chính bản tham chiếu) để so sánh.
- Phụ đề phim là lời thoại ngắn. BLEU/chrF++ trên loại văn bản này thấp và dao động hơn văn bản tin tức; chỉ nên so sánh
  hai bản dịch của CÙNG một bộ dữ liệu.

### Bảng thuật ngữ (`bench/glossaries/<bộ>.txt`)

Viết tay, định dạng `nguồn = đích` của tùy chọn `--glossary`. Chỉ giữ thuật ngữ xuất hiện ≥ 3 cue và bản tham chiếu
dùng đúng cách dịch đó ở ≥ 70 % số cue (đã kiểm bằng script). Dùng cho phép đo "tuân thủ bảng thuật ngữ" và để chạy
`--translation-agent --glossary`.

### Nguồn đã thử

| Nguồn | Kết quả |
| --- | --- |
| object.pouta.csc.fi (OPUS OpenSubtitles v2018, TED2020, QED) | Tải được. Có hỗ trợ HTTP Range, nên chỉ kéo vài tệp trong các zip 1–14 GB (`bench/remotezip.py`). |
| opus.nlpl.eu | Truy cập được (trang chỉ mục). |
| OPUS TED2020 / QED (zh–vi, en–vi) | Truy cập được, CHƯA dùng: không có mốc thời gian thật. |
| huggingface.co (API datasets, tệp mô hình) | Truy cập được; không cần dùng bộ dữ liệu nào ở đó vì OPUS gốc có mốc thời gian. |
| raw.githubusercontent.com, github.com (git clone) | Truy cập được. `api.github.com` không dùng được nếu không xác thực (HTTP 400). |
| ted.com (API phụ đề cũ) | HTTP 410, không dùng được. |

## 2. Video thật có lời thoại tiếng Trung (đo toàn quy trình)

Video nằm ngoài kho mã, ở `<cache>/video/` (xem `bench/README.md` để tải lại).

| Tệp | Nguồn | Giấy phép | Thông số |
| --- | --- | --- | --- |
| `voa-aukus-2021.mp4` | <https://archive.org/details/twitter-1441583232772976641> — bản lưu video do 美国之音中文网 (VOA tiếng Trung) đăng ngày 2021-09-25 | Sản phẩm của Voice of America (cơ quan chính phủ Hoa Kỳ): nội dung do VOA tự sản xuất thuộc phạm vi công cộng. Mục trên archive.org không ghi `licenseurl`; video tin tức có thể chứa cảnh quay của bên thứ ba. Chỉ dùng để đo. | 496,4 s (8 ph 16 s), H.264 1280×720 24 fps, AAC 48 kHz stereo, 66,9 MB, sha256 `07301806…2c6b48` |

Lời thoại: một người dẫn nói tiếng Phổ thông liên tục (bình luận quân sự), có nhạc nền nhẹ. KHÔNG có bản chép lời
tham chiếu do người làm, nên độ chính xác chép lời chỉ được so giữa các mô hình với nhau.

Nguồn video đã thử: Wikimedia Commons có nhiều video phù hợp hơn (ví dụ
`File:【特别篇】真实版华尔街之狼_-_一马基金_1MDB_Scandal.webm`, CC BY 3.0, 12 ph 56 s; và một video VOA 7 ph 36 s thuộc phạm vi
công cộng), nhưng `upload.wikimedia.org` và API của Commons trả HTTP 429 (`retry-after: 600`) cho địa chỉ đi ra của
môi trường này, nên chưa tải được. YouTube chặn tải tự động ("Sign in to confirm you're not a bot").
