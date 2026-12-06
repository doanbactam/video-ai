"use strict";

const sampleUrl = "https://www.youtube.com/watch?v=g-bepPPPNE8";
const maxVideoBytes = 1024 ** 3;
const maxCaptionBytes = 2 * 1024 ** 2;
const sessionKey = "opencreator.job";
const byId = (id) => document.getElementById(id);

const form = byId("job-form");
const fields = byId("job-fields");
const videoInput = byId("video-file");
const urlInput = byId("input-url");
const captionsInput = byId("captions");
const downloadOnly = byId("download-only");
const dubbing = byId("dub-video");
const target = byId("target");
const source = byId("source");
const customTarget = byId("target-custom");
const customSource = byId("source-custom");
const embed = byId("embed");
const preview = byId("preview-video");
const previewCard = byId("preview-card");
const previewScreen = byId("preview-screen");
const previewMessage = byId("preview-message");
const captionRow = byId("caption-row");
const toolSwitcher = byId("tool-switcher");
const speechCard = byId("speech-card");
const dropZone = byId("drop-zone");
const artifacts = byId("artifacts");
const progress = byId("job-progress");
const cancelButton = byId("cancel-job");
const retryButton = byId("retry-status");
const modes = ["url", "file", "captions"];

const state = {
  mode: "url",
  workMode: "url",
  video: null,
  previewUrl: null,
  jobVideo: null,
  previewJob: null,
  upload: null,
  uploadComplete: false,
  cancelling: false,
  actionError: "",
  job: null,
  polling: false,
  pollTimer: null,
  misses: 0,
};

const stages = {
  queued: "Đang chờ đến lượt xử lý.",
  downloading: "Đang tải dữ liệu từ nền tảng.",
  extracting: "Đang trích xuất âm thanh.",
  transcribing: "Đang nhận diện lời nói và mốc thời gian.",
  translating: "Đang dịch nội dung phụ đề.",
  subtitles: "Đang xuất phụ đề SRT và VTT.",
  dubbing: "Đang tạo giọng đọc theo mốc phụ đề.",
  separating: "Đang tách lời thoại gốc khỏi âm thanh nền.",
  mixing: "Đang trộn giọng lồng tiếng với âm thanh nền.",
  rendering: "Đang kết xuất video.",
  clipping: "Đang chọn và cắt đoạn nổi bật.",
  muxing: "Đang gắn phụ đề vào video.",
  done: "Xử lý hoàn tất.",
  failed: "Tác vụ gặp lỗi.",
  cancelled: "Tác vụ đã được hủy.",
};

const timingNames = {
  total: "Tổng cộng",
  downloading: "Tải video",
  extracting: "Trích xuất âm thanh",
  transcribing: "Nhận diện lời nói",
  translating: "Dịch",
  subtitles: "Xuất phụ đề",
  native_captions: "Tìm phụ đề trên nền tảng",
  dubbing: "Lồng tiếng",
  separating: "Tách âm thanh nền",
  mixing: "Trộn âm thanh",
  rendering: "Kết xuất video",
  clipping: "Cắt đoạn nổi bật",
  muxing: "Gắn phụ đề vào video",
};

const numberFormat = new Intl.NumberFormat("vi-VN", { maximumFractionDigits: 2 });
const finished = (stage) => ["done", "failed", "cancelled"].includes(stage);
const validId = (id) => typeof id === "string" && /^[A-Za-z0-9_-]{1,96}$/.test(id);
const audioFile = name => /\.(wav|mp3|m4a|aac|flac|opus|ogg|oga|aif|aiff|wma|weba)$/i.test(name || "");
const busy = () => Boolean(state.upload || (state.job && !finished(state.job.stage)));
const onlyDownloading = () => downloadOnly.checked;
const jobPath = (id) => "/api/jobs/" + encodeURIComponent(id);

function setText(element, value) {
  if (element.textContent !== value) element.textContent = value;
}

function showError(element, text) {
  setText(element, text || "");
  element.hidden = !text;
}

function updateForm() {
  const isFile = state.mode === "file";
  const captionsOnly = state.mode === "captions";
  const audioOnly = isFile && audioFile(state.video?.name);
  const withSubtitles = !onlyDownloading();
  const hasCaptions = captionsInput.files.length > 0;
  const captionSlot = byId(captionsOnly ? "captions-panel" : "media-option-fields");
  if (captionRow.parentElement !== captionSlot) captionSlot.prepend(captionRow);
  const working = busy();
  fields.disabled = working;
  mediaControls.sync(state.mode, onlyDownloading(), audioOnly, hasCaptions);
  byId("source-tabs").hidden = !withSubtitles;
  for (const mode of modes) {
    const tab = byId(mode + "-tab");
    byId(mode + "-panel").hidden = state.mode !== mode;
    tab.tabIndex = state.mode === mode ? 0 : -1;
    tab.setAttribute("aria-selected", String(state.mode === mode));
  }
  urlInput.disabled = state.mode !== "url";
  videoInput.disabled = !isFile;
  byId("subtitle-settings").hidden = !withSubtitles;
  byId("source-language").hidden = captionsOnly || hasCaptions;
  byId("embed-row").hidden = captionsOnly || audioOnly;
  target.disabled = !withSubtitles;
  const agent = byId("translation-agent");
  agent.disabled = !withSubtitles || !target.value;
  byId("translation-agent-options").hidden = agent.disabled;
  byId("translation-glossary-options").hidden = agent.disabled || !agent.checked;
  source.disabled = !withSubtitles || hasCaptions || captionsOnly;
  for (const [select, custom] of [[target, customTarget], [source, customSource]]) {
    custom.hidden = select.disabled || select.value !== "custom";
    custom.disabled = custom.hidden;
    custom.required = !custom.hidden;
  }
  captionsInput.disabled = !withSubtitles;
  embed.disabled = !withSubtitles || captionsOnly || audioOnly;
  byId("clear-caption").hidden = !hasCaptions;
  byId("caption-attached").hidden = captionsOnly || !hasCaptions;
  setText(byId("submit-text"), working ? "Đang xử lý…" : !withSubtitles ? "Tải xuống"
    : dubbing.checked ? (target.value ? "Dịch và lồng tiếng" : "Lồng tiếng")
    : target.value ? "Dịch phụ đề" : captionsOnly ? "Chuyển đổi phụ đề" : "Tạo phụ đề");
}

function changeMode(mode) {
  if (busy() || state.mode === mode) return;
  state.mode = mode;
  if (!onlyDownloading()) state.workMode = mode;
  showError(byId("form-error"), "");
  updateForm();
  showVideoPreview();
}

function showVideoPreview() {
  if (state.previewUrl) URL.revokeObjectURL(state.previewUrl);
  state.previewUrl = null;
  state.previewJob = null;
  const file = state.mode === "file" ? state.video : null;
  if (file) state.previewUrl = URL.createObjectURL(file);
  setPreviewSource(state.previewUrl, file?.name);
}

function setPreviewSource(url, name = "") {
  preview.replaceChildren();
  preview.removeAttribute("src");
  if (url) preview.src = url;
  else preview.load();
  setText(byId("preview-name"), name);
  previewCard.hidden = previewScreen.hidden = preview.hidden = !url;
  previewScreen.classList.toggle("audio-preview", audioFile(name));
  previewMessage.hidden = true;
}

function selectVideo(file) {
  if (!file) return;
  let error = "";
  if (!audioFile(file.name) && !/\.(mp4|mkv|mov|webm|avi|m4v|mpeg|mpg|ts|flv|ogv)$/i.test(file.name)) {
    error = "Định dạng chưa được hỗ trợ. Chọn một tệp video hoặc âm thanh.";
  } else if (file.size === 0 || file.size > maxVideoBytes) {
    error = "Tệp phải có dung lượng trên 0 byte và tối đa 1 GiB.";
  }
  state.video = error ? null : file;
  setText(byId("file-label"), state.video?.name || "Chọn hoặc thả tệp");
  showError(byId("form-error"), error);
  showVideoPreview();
  updateForm();
}

function selectedCaptionChanged() {
  const file = captionsInput.files[0];
  let error = "";
  if (file && !/\.(srt|vtt)$/i.test(file.name)) error = "Hãy chọn tệp phụ đề SRT hoặc VTT.";
  if (file && (file.size === 0 || file.size > maxCaptionBytes)) {
    error = "Tệp phụ đề phải có dung lượng trên 0 byte và tối đa 2 MiB.";
  }
  if (error) captionsInput.value = "";
  setText(byId("caption-choice"), captionsInput.files[0]?.name || "Chọn tệp SRT hoặc VTT");
  showError(byId("form-error"), error);
  updateForm();
}

function serverError(data, status) {
  if (typeof data?.error === "string" && data.error.trim()) return data.error.slice(0, 900);
  if (typeof data?.message === "string" && data.message.trim()) return data.message.slice(0, 900);
  return "Máy chủ trả về lỗi HTTP " + status + ".";
}

function readStatus(value, expectedId) {
  if (!validId(value?.id) || (expectedId && value.id !== expectedId) || typeof value.stage !== "string") {
    throw new Error("Máy chủ trả về trạng thái tác vụ không hợp lệ.");
  }
  return value;
}

function storeJob(id) {
  try {
    if (id) sessionStorage.setItem(sessionKey, id);
    else sessionStorage.removeItem(sessionKey);
  } catch {
    // Processing can continue when browser storage is unavailable.
  }
}

function viewableArtifacts(job) {
  if (!Array.isArray(job.artifacts)) return [];
  const prefix = jobPath(job.id) + "/artifacts/";
  return job.artifacts.flatMap((artifact) => {
    if (typeof artifact?.name !== "string" || typeof artifact.url !== "string") return [];
    try {
      const url = new URL(artifact.url, location.origin);
      if (url.origin !== location.origin || !url.pathname.startsWith(prefix)) return [];
      return [{ name: artifact.name, url: url.pathname + url.search }];
    } catch {
      return [];
    }
  });
}

function artifactTitle(name) {
  if (name.startsWith("audio.")) return "Âm thanh gốc";
  if (/^translated\.(srt|vtt)$/i.test(name)) return "Phụ đề đã dịch";
  if (/^source\.(srt|vtt)$/i.test(name)) return "Phụ đề gốc";
  if (/^bilingual\./.test(name)) return "Phụ đề song ngữ";
  if (/^portrait\./.test(name)) return "Phụ đề ngắn cho video dọc";
  if (name === "rendered.mp4") return "Video đã kết xuất";
  if (/^clip-\d+\.mp4$/.test(name)) return "Đoạn nổi bật " + Number(name.slice(5, -4));
  if (name === "dubbed.mp3") return "Giọng lồng theo mốc phụ đề";
  if (name === "dubbed-mix.m4a") return "Lồng tiếng có nhạc nền và hiệu ứng";
  if (name === "narration.mp3") return "Giọng đọc";
  if (/\.mkv$/i.test(name) && !/^(source|original|video)\./i.test(name)) return "Video kèm phụ đề";
  if (/\.(mp4|mkv|webm|mov|avi)$/i.test(name)) return "Video gốc";
  return name;
}

function renderArtifacts(files) {
  const extraFiles = byId("extra-files");
  const extraArtifacts = byId("extra-artifacts");
  const hasMediaResult = files.some(({ name }) => /^(?:rendered\.mp4|subtitled\.mkv|dubbed(?:-mix)?\.)/.test(name));
  const hasTranslated = files.some(({ name }) => name === "translated.srt");
  const secondary = ({ name }) => /^(?:source\.vtt$|translated\.vtt$|bilingual\.|portrait\.|clips\.json$)/.test(name)
    || (hasMediaResult && /^(?:video|audio)\./.test(name))
    || (hasTranslated && name === "source.srt");
  const order = ["rendered.mp4", "subtitled.mkv", "dubbed-mix.m4a", "dubbed.mp3", "translated.srt", "source.srt"];
  const priority = ({ name }) => order.includes(name) ? order.indexOf(name) : order.length;
  const primary = files.filter((file) => !secondary(file)).sort((a, b) => priority(a) - priority(b));
  const additional = primary.length ? files.filter(secondary) : [];
  const buildRow = (file) => {
    const item = document.createElement("li");
    const link = document.createElement("a");
    link.className = "artifact-link";
    link.href = file.url;
    link.download = file.name;

    const label = document.createElement("span");
    label.className = "artifact-label";
    label.textContent = artifactTitle(file.name);
    const name = document.createElement("small");
    if (label.textContent !== file.name) {
      name.textContent = file.name.split(".").at(-1).toUpperCase();
      label.append(name);
    }
    const arrow = document.createElement("span");
    arrow.className = "artifact-arrow";
    arrow.setAttribute("aria-hidden", "true");
    arrow.textContent = "↓";
    link.append(label, arrow);
    item.append(link);
    return item;
  };
  artifacts.replaceChildren(...(primary.length ? primary : files).map(buildRow));
  extraArtifacts.replaceChildren(...additional.map(buildRow));
  extraFiles.hidden = additional.length === 0;
  extraFiles.open = false;
  artifacts.hidden = files.length === 0;
}

function renderTimings(timings) {
  const entries = Object.entries(timings || {}).filter(([, ms]) => Number.isFinite(ms) && ms >= 0);
  const rows = entries.flatMap(([stage, ms]) => {
    const label = document.createElement("dt");
    label.textContent = Object.hasOwn(timingNames, stage) ? timingNames[stage] : stage;
    const time = document.createElement("dd");
    time.textContent = numberFormat.format(ms < 1000 ? ms : ms / 1000) + (ms < 1000 ? " ms" : " giây");
    return [label, time];
  });
  byId("timing-values").replaceChildren(...rows);
  byId("timings").hidden = entries.length === 0;
}

function showPreviewCaptions(files, jobId) {
  if (state.previewJob === jobId) return;
  const local = state.previewUrl && state.jobVideo && state.jobVideo === state.video;
  const sourceMedia = files.find(file => file.name.startsWith("video.") || file.name.startsWith("audio."));
  if (!local) setPreviewSource(sourceMedia?.url, sourceMedia?.name);
  if (!local && !sourceMedia) return;
  const translated = files.find((file) => file.name === "translated.vtt");
  const original = files.find((file) => file.name === "source.vtt");
  preview.replaceChildren();
  for (const file of [translated, original].filter(Boolean)) {
    const track = document.createElement("track");
    track.kind = "subtitles";
    track.src = file.url;
    track.label = file === translated ? "Phụ đề đã dịch" : "Phụ đề gốc";
    track.default = file === (translated || original);
    preview.append(track);
  }
  state.previewJob = jobId;
}

function renderStatus() {
  const job = state.job;
  const active = busy();
  const phase = job?.stage;
  progress.hidden = !state.upload || state.uploadComplete;
  if (!state.upload) progress.removeAttribute("value");
  cancelButton.hidden = !active;
  cancelButton.disabled = state.cancelling;
  setText(cancelButton, state.upload ? (state.uploadComplete ? "Dừng chờ" : "Dừng tải lên") : "Hủy tác vụ");
  retryButton.hidden = !job || state.misses < 2 || !active;

  let status = "Chưa có kết quả.";
  if (state.upload) {
    status = state.uploadComplete ? "Đang gửi yêu cầu xử lý." : "Đang tải dữ liệu lên.";
  } else if (active) {
    if (state.misses >= 2) status = "Đang kết nối lại để cập nhật tiến độ.";
    else if (state.cancelling) status = "Đang hủy tác vụ.";
    else status = Object.hasOwn(stages, phase) ? stages[phase] : "Đang xử lý.";
  } else if (job) {
    status = stages[phase];
  }
  const statusText = byId("job-status");
  statusText.classList.toggle("sr-only", phase === "done" || phase === "failed");
  setText(statusText, status);
  showError(byId("job-error"), phase === "failed" ? serverError(job, 500) : state.actionError);
  updateForm();
}

function updateJob(job) {
  state.job = job;
  if (finished(job.stage)) {
    state.cancelling = false;
    state.actionError = "";
  }
  renderStatus();
  if (finished(job.stage)) {
    const files = viewableArtifacts(job);
    renderArtifacts(files);
    renderTimings(job.timings_ms);
    const localVideo = state.jobVideo === state.video && state.previewUrl ? state.previewUrl : "";
    subtitleEditor.updateJob(job, files, localVideo);
    if (job.stage === "done") {
      if (byId("job-history").open) refreshHistory();
      showPreviewCaptions(files, job.id);
    }
    if (job.stage !== "done") storeJob(null);
  }
}

function schedulePoll(delay = 950) {
  clearTimeout(state.pollTimer);
  if (state.job && !finished(state.job.stage)) {
    state.pollTimer = setTimeout(refreshStatus, delay);
  }
}

async function refreshStatus() {
  const id = state.job?.id;
  if (!id || state.polling || finished(state.job.stage)) return;
  clearTimeout(state.pollTimer);
  state.polling = true;
  try {
    const response = await fetch(jobPath(id), { cache: "no-store", signal: AbortSignal.timeout(12000) });
    if (state.job?.id !== id || finished(state.job.stage)) return;
    if (response.status === 404 || response.status === 410) {
      state.job = null;
      state.cancelling = false;
      state.actionError = "";
      storeJob(null);
      renderStatus();
      showError(byId("job-error"), "Tác vụ này không còn trên máy chủ.");
      return;
    }
    if (!response.ok) throw new Error("Không thể lấy tiến độ.");
    const next = readStatus(await response.json(), id);
    if (state.job?.id !== id || finished(state.job.stage)) return;
    state.misses = 0;
    updateJob(next);
  } catch {
    if (state.job?.id === id && !finished(state.job.stage)) {
      state.misses += 1;
      renderStatus();
    }
  } finally {
    state.polling = false;
    schedulePoll(Math.min(950 * (2 ** state.misses), 8000));
  }
}

function sendJob(data) {
  const request = new XMLHttpRequest();
  let wasAborted = false;
  state.upload = request;
  state.uploadComplete = false;
  renderStatus();
  request.open("POST", "/api/jobs");
  request.responseType = "json";
  request.upload.addEventListener("progress", (event) => {
    if (!event.lengthComputable || !event.total) return;
    progress.max = event.total;
    progress.value = event.loaded;
  });
  request.upload.addEventListener("load", () => {
    state.uploadComplete = true;
    renderStatus();
  });
  request.addEventListener("abort", () => { wasAborted = true; });
  request.addEventListener("loadend", () => {
    state.upload = null;
    try {
      if (wasAborted) {
        renderStatus();
        setText(byId("job-status"), state.uploadComplete ? "Đã dừng chờ phản hồi." : "Đã dừng gửi dữ liệu lên máy chủ.");
        return;
      }
      if (request.status === 0) throw new Error("Mất kết nối trong khi gửi yêu cầu. Không nhận được mã tác vụ.");
      if (request.status < 200 || request.status >= 300) throw new Error(serverError(request.response, request.status));
      const job = readStatus(request.response);
      storeJob(job.id);
      updateJob(job);
      schedulePoll(400);
    } catch (error) {
      renderStatus();
      setText(byId("job-status"), "Chưa nhận được tác vụ đã gửi.");
      showError(byId("job-error"), error.message);
    }
  });
  request.send(data);
}

function submitJob(event) {
  event.preventDefault();
  if (busy()) return;
  showError(byId("form-error"), "");
  if (state.mode === "file" && !state.video) {
    showError(byId("form-error"), "Chọn video cục bộ để tiếp tục.");
    videoInput.focus();
    return;
  }
  if (state.mode === "captions" && !captionsInput.files[0]) {
    showError(byId("form-error"), "Chọn tệp SRT hoặc VTT để tiếp tục.");
    captionsInput.focus();
    return;
  }
  const data = new FormData();
  if (state.mode === "url") {
    const input = urlInput.value.trim();
    if (!input) {
      showError(byId("form-error"), "Dán liên kết hoặc nội dung chia sẻ để tiếp tục.");
      urlInput.focus();
      return;
    }
    data.append("input_url", input);
  } else if (state.mode === "file") {
    data.append("video", state.video);
  }
  if (onlyDownloading()) {
    data.append("download_only", "true");
  } else {
    const targetName = target.value === "custom" ? customTarget.value.trim() : target.value;
    if (target.value === "custom" && !targetName) {
      showError(byId("form-error"), "Nhập tên ngôn ngữ bản dịch để tiếp tục.");
      customTarget.focus();
      return;
    }
    if (targetName) data.append("target", targetName);
    if (targetName && byId("translation-agent").checked) {
      data.append("translation_agent", "true");
      const glossary = byId("translation-glossary").value.trim();
      if (glossary) data.append("glossary", glossary);
    }
    const sourceCode = source.value === "custom" ? customSource.value.toLowerCase() : source.value;
    if (sourceCode && !source.disabled) data.append("source", sourceCode);
    if (embed.checked && !embed.disabled) data.append("embed", "true");
    if (captionsInput.files[0]) data.append("captions", captionsInput.files[0]);
  }
  mediaControls.append(data, state.mode, onlyDownloading(), state.mode === "file" && audioFile(state.video?.name));
  if (!subtitleEditor.allowNewJob()) return;
  state.job = null;
  state.jobVideo = state.mode === "file" ? state.video : null;
  state.previewJob = null;
  state.misses = 0;
  state.actionError = "";
  state.cancelling = false;
  showVideoPreview();
  storeJob(null);
  renderArtifacts([]);
  renderTimings(null);
  sendJob(data);
  const results = byId("results-title");
  results.focus({ preventScroll: true });
  results.scrollIntoView({ block: "nearest" });
}

async function cancelJob() {
  if (state.upload) {
    state.upload.abort();
    return;
  }
  if (!state.job || !busy() || state.cancelling) return;
  state.cancelling = true;
  state.actionError = "";
  renderStatus();
  const id = state.job.id;
  try {
    const response = await fetch(jobPath(id), { method: "DELETE", signal: AbortSignal.timeout(12000) });
    const data = await response.json().catch(() => null);
    if (state.job?.id !== id || finished(state.job.stage)) return;
    if (!response.ok) throw new Error(serverError(data, response.status));
    updateJob(readStatus(data, id));
    schedulePoll();
  } catch (error) {
    if (state.job?.id === id && !finished(state.job.stage)) {
      state.cancelling = false;
      state.actionError = error.message;
      renderStatus();
    }
  }
}

async function refreshHistory() {
  const historyStatus = byId("history-status");
  const historyJobs = byId("history-jobs");
  setText(historyStatus, "Đang tải lịch sử…");
  try {
    const response = await fetch("/api/jobs", { cache: "no-store" });
    const list = await response.json();
    if (!response.ok || !Array.isArray(list)) throw new Error("Không đọc được lịch sử.");
    const date = new Intl.DateTimeFormat("vi", { dateStyle: "short", timeStyle: "short" });
    const rows = list.filter((job) => validId(job.id)).map((job) => {
      const row = document.createElement("li");
      const button = document.createElement("button");
      button.type = "button";
      button.className = "text-button";
      const names = Array.isArray(job.artifacts) ? job.artifacts : [];
      const videoExport = names.find((name) => name === "rendered.mp4" || name === "subtitled.mkv");
      const title = job.parent_id && !videoExport ? "Phiên bản phụ đề"
        : names.length ? artifactTitle(videoExport || names.find(name => /^(?:video|narration)\./.test(name)) || names[0])
          : "Tác vụ không có tệp";
      setText(button, title + " · " + date.format(job.updated_ms || 0));
      button.addEventListener("click", async () => {
        if (busy() || !subtitleEditor.allowNewJob()) return;
        try {
          const reply = await fetch(jobPath(job.id), { cache: "no-store" });
          const value = readStatus(await reply.json(), job.id);
          if (!reply.ok || busy()) return;
          state.jobVideo = null;
          storeJob(value.id);
          updateJob(value);
        } catch {
          setText(historyStatus, "Không mở được tác vụ.");
        }
      });
      row.append(button);
      return row;
    });
    historyJobs.replaceChildren(...rows);
    setText(historyStatus, rows.length ? "" : "Chưa có tác vụ hoàn tất.");
  } catch (error) {
    setText(historyStatus, error.message);
  }
}

function restoreJob() {
  let id = new URLSearchParams(location.search).get("job");
  if (!validId(id)) {
    try {
      id = sessionStorage.getItem(sessionKey);
    } catch {
      return;
    }
  }
  if (validId(id)) {
    state.job = { id, stage: "queued" };
    renderStatus();
    cancelButton.hidden = true;
    refreshStatus();
  }
}

for (const [index, mode] of modes.entries()) {
  const tab = byId(mode + "-tab");
  tab.addEventListener("click", () => changeMode(mode));
  tab.addEventListener("keydown", (event) => {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const direction = event.key === "ArrowLeft" ? -1 : 1;
    const adjacent = (index + direction + modes.length) % modes.length;
    const next = event.key === "Home" ? modes[0] : event.key === "End" ? modes.at(-1) : modes[adjacent];
    changeMode(next);
    byId(next + "-tab").focus();
  });
}
byId("sample").addEventListener("click", () => {
  urlInput.value = sampleUrl;
  urlInput.focus();
  showError(byId("form-error"), "");
});
document.addEventListener("click", (event) => {
  if (!toolSwitcher.contains(event.target)) toolSwitcher.open = false;
});
toolSwitcher.addEventListener("keydown", (event) => {
  if (event.key !== "Escape" || !toolSwitcher.open) return;
  toolSwitcher.open = false;
  toolSwitcher.querySelector("summary").focus();
});
function openSpeech() {
  speechCard.hidden = false;
  speechCard.open = true;
  toolSwitcher.open = false;
  byId("speech-text").focus();
}
byId("open-speech").addEventListener("click", () => {
  subtitleEditor.showResults();
  openSpeech();
});
speechCard.addEventListener("toggle", () => {
  if (speechCard.open) return;
  const hadFocus = speechCard.contains(document.activeElement);
  speechCard.hidden = true;
  if (hadFocus) toolSwitcher.querySelector("summary").focus();
});
for (const task of [byId("translate-video"), dubbing, downloadOnly]) {
  task.addEventListener("change", () => {
    if (onlyDownloading()) state.workMode = state.mode;
    const mode = onlyDownloading() ? "url" : state.workMode;
    if (state.mode === mode) {
      showError(byId("form-error"), "");
      updateForm();
    } else {
      changeMode(mode);
    }
  });
}
target.addEventListener("change", updateForm);
byId("translation-agent").addEventListener("change", updateForm);
source.addEventListener("change", updateForm);
videoInput.addEventListener("change", () => {
  selectVideo(videoInput.files[0]);
  videoInput.value = "";
});
dropZone.addEventListener("dragover", (event) => {
  event.preventDefault();
  if (!busy()) dropZone.classList.add("is-dragging");
});
dropZone.addEventListener("dragleave", (event) => {
  if (!(event.relatedTarget instanceof Node) || !dropZone.contains(event.relatedTarget)) {
    dropZone.classList.remove("is-dragging");
  }
});
dropZone.addEventListener("drop", (event) => {
  event.preventDefault();
  dropZone.classList.remove("is-dragging");
  if (!busy()) selectVideo(event.dataTransfer.files[0]);
});
captionsInput.addEventListener("change", selectedCaptionChanged);
byId("clear-caption").addEventListener("click", () => {
  captionsInput.value = "";
  selectedCaptionChanged();
  captionsInput.focus();
});
preview.addEventListener("error", () => {
  if (!preview.getAttribute("src")) return;
  previewScreen.hidden = true;
  previewMessage.hidden = false;
  setText(previewMessage, "Trình duyệt không phát được tệp này.");
});
cancelButton.addEventListener("click", cancelJob);
retryButton.addEventListener("click", refreshStatus);
form.addEventListener("submit", submitJob);
byId("job-history").addEventListener("toggle", (event) => {
  if (event.currentTarget.open) refreshHistory();
});
const subtitleEditor = window.createSubtitleEditor((job) => {
  const next = readStatus(job);
  storeJob(next.id);
  updateJob(next);
});
updateForm();
restoreJob();
if (location.hash === "#speech-card") openSpeech();
