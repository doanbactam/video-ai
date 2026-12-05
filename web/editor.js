"use strict";

window.createSubtitleEditor = function createSubtitleEditor(selectJob) {
  const get = (id) => document.getElementById("editor-" + id);
  const panel = document.getElementById("subtitle-editor");
  const heading = document.getElementById("subtitle-editor-title");
  const openButton = document.getElementById("open-subtitle-editor");
  const status = get("status");
  const error = get("error");
  const content = get("content");
  const closeButton = get("close");
  const saveButton = get("save");
  const versions = get("version");
  const exportPanel = get("export");
  const exportForm = get("export-form");
  const exportMode = get("export-mode");
  const exportTrack = get("export-track");
  const exportAudio = get("export-audio");
  const exportButton = get("export-submit");
  const exportStatus = get("export-status");
  const exportCancel = get("export-cancel");
  const exportError = get("export-error");
  const exportDownload = get("export-download");
  const exportCleanup = get("export-cleanup");
  const cutBottom = get("cut-bottom");
  const cropGuide = get("crop-guide");
  const workbench = ["media-intro", "media-workspace"].map((id) => document.getElementById(id));
  const speechCard = document.getElementById("speech-card");
  const list = get("cues");
  const media = get("video");
  const waveform = get("waveform");
  const canvas = get("peaks");
  const playhead = get("playhead");
  const showCaptions = get("preview-language");
  const pageSize = 24;
  const versionKey = "opencreator.subtitleVersions";
  const initialRows = [];
  const current = {
    job: null,
    projectVersions: readVersions(),
    rows: initialRows,
    saved: initialRows,
    translated: false,
    page: 0,
    load: null,
    saving: false,
    savedNotice: false,
    history: [],
    redo: [],
    editing: null,
    selection: null,
    found: null,
    videoUrl: "",
    requestedSeek: null,
    waveform: null,
    waveformLoad: null,
    exportable: false,
    tracksLoaded: false,
    exportSubmitting: false,
    exportJob: null,
    exportCue: null,
    cancellingExport: null,
  };

  function readVersions() {
    try {
      const parsed = JSON.parse(sessionStorage.getItem(versionKey) || "[]");
      return Array.isArray(parsed) ? parsed.filter((id) => typeof id === "string" && /^[\w-]+$/.test(id)) : [];
    } catch {
      return [];
    }
  }

  function writeVersions(ids) {
    current.projectVersions = ids;
    try {
      sessionStorage.setItem(versionKey, JSON.stringify(ids));
    } catch {
      // Version files remain available on the server.
    }
  }

  function path(id, suffix = "") {
    return "/api/jobs/" + encodeURIComponent(id) + suffix;
  }

  function dirty() {
    return current.rows !== current.saved;
  }

  function displayError(message) {
    error.textContent = message;
    error.hidden = !message;
  }

  async function json(response) {
    const data = await response.json().catch(() => null);
    if (!response.ok || data === null) {
      throw new Error(data?.error || "Máy chủ trả về lỗi HTTP " + response.status + ".");
    }
    return data;
  }

  function formatTime(ms) {
    const pad = (value, places = 2) => String(value).padStart(places, "0");
    const hours = Math.floor(ms / 3600000);
    const minutes = Math.floor(ms / 60000) % 60;
    const seconds = Math.floor(ms / 1000) % 60;
    return pad(hours) + ":" + pad(minutes) + ":" + pad(seconds) + "." + pad(ms % 1000, 3);
  }

  function milliseconds(value) {
    const match = /^(\d+):([0-5]\d):([0-5]\d)(?:[.,](\d{1,3}))?$/.exec(value.trim());
    if (!match) return null;
    const total = Number(match[1]) * 3600000 + Number(match[2]) * 60000 + Number(match[3]) * 1000
      + Number((match[4] || "").padEnd(3, "0"));
    return Number.isSafeInteger(total) ? total : null;
  }

  function parseSpan(row) {
    const start = milliseconds(row.start);
    const end = milliseconds(row.end);
    return start !== null && end !== null && end > start ? { start, end } : null;
  }

  function importCues(data) {
    const { source, translated } = data;
    if (!Array.isArray(source) || !source.length) throw new Error("Không tìm thấy câu phụ đề nào.");
    const paired = Array.isArray(translated) && translated.length > 0;
    if (paired && source.length !== translated.length) throw new Error("Bản gốc và bản dịch có số câu khác nhau.");
    const rows = source.map((cue, i) => {
      const other = paired ? translated[i] : null;
      if (other && (cue.start_ms !== other.start_ms || cue.end_ms !== other.end_ms)) {
        throw new Error("Bản gốc và bản dịch có mốc thời gian khác nhau.");
      }
      return {
        id: Symbol(),
        start: formatTime(cue.start_ms),
        end: formatTime(cue.end_ms),
        source: cue.text,
        translated: other?.text || "",
      };
    });
    current.rows = rows;
    current.saved = rows;
    current.translated = paired;
    if (!paired) exportTrack.value = "source";
    else if (!current.tracksLoaded || exportTrack.querySelector('option[value="translated"]').disabled) {
      exportTrack.value = "translated";
    }
    current.tracksLoaded = true;
    current.history = [];
    current.redo = [];
    current.editing = null;
    current.selection = null;
    current.found = null;
    current.page = 0;
    current.savedNotice = false;
    current.exportCue = null;
    const sourceOption = showCaptions.querySelector('option[value="source"]');
    for (const option of showCaptions.options) option.disabled = option !== sourceOption && !paired;
    showCaptions.value = paired ? "translated" : "source";
    get("search-scope").closest("label").hidden = !paired;
    get("search-status").textContent = "";
  }

  function refreshControls() {
    const locked = Boolean(current.load || current.saving || current.exportSubmitting);
    saveButton.disabled = locked || !dirty();
    versions.disabled = locked || current.projectVersions.length < 2;
    closeButton.disabled = current.saving || current.exportSubmitting;
    refreshExport(locked);
    get("undo").disabled = locked || !current.history.length;
    get("redo").disabled = locked || !current.redo.length;
    content.inert = locked;
    if (current.load) status.textContent = "Đang đọc phụ đề…";
    else if (current.saving) status.textContent = "Đang lưu phiên bản…";
    else if (dirty()) status.textContent = "Có chỉnh sửa chưa lưu.";
    else if (current.savedNotice) status.textContent = "Đã lưu phiên bản mới.";
    else status.textContent = current.rows.length ? current.rows.length + " câu phụ đề" : "";
  }

  function renderVersions() {
    versions.hidden = current.projectVersions.length < 2;
    versions.replaceChildren(...current.projectVersions.map((id, index) => {
      const option = document.createElement("option");
      option.value = id;
      option.textContent = index === 0 ? "Bản gốc" : "Lần chỉnh sửa " + index;
      option.selected = id === current.job?.id;
      return option;
    }));
  }

  function updateJob(job, files, localVideoUrl = "") {
    const editable = job.stage === "done" && files.some((item) => item.name === "source.srt");
    openButton.hidden = !editable;
    current.exportable = editable && files.some((item) => item.name.startsWith("video."));
    if (!editable) return;
    const newProject = !current.projectVersions.includes(job.id);
    if (newProject) {
      writeVersions([job.id]);
      current.tracksLoaded = false;
      exportPanel.open = false;
      exportCleanup.open = false;
      cutBottom.value = "0";
    }
    current.job = job;
    const sourceVideo = files.find((item) => item.name.startsWith("video.") || item.name.startsWith("audio."));
    current.videoUrl = localVideoUrl || sourceVideo?.url || (newProject ? "" : current.videoUrl);
    renderVersions();
  }

  function allowNewJob() {
    if (current.saving || current.exportSubmitting) return false;
    if (dirty() && !window.confirm("Bỏ các thay đổi chưa lưu và bắt đầu tác vụ mới?")) return false;
    current.load?.abort();
    current.load = null;
    current.rows = [];
    current.saved = current.rows;
    current.tracksLoaded = false;
    current.exportable = false;
    current.exportCue = null;
    showExportError("");
    showExport(null, "");
    current.videoUrl = "";
    current.waveformLoad?.abort();
    current.waveformLoad = null;
    current.waveform = null;
    waveform.hidden = true;
    openButton.hidden = true;
    closeEditor(false);
    return true;
  }

  function closeEditor(focus = true) {
    media.pause();
    panel.hidden = true;
    for (const section of workbench) section.hidden = false;
    speechCard.hidden = !speechCard.open;
    if (focus) {
      openButton.focus({ preventScroll: true });
      openButton.scrollIntoView({ block: "center" });
    } else {
      resetPreview();
    }
  }

  async function loadCues(id, switchVersion) {
    if (current.saving || current.exportSubmitting) return;
    const controller = new AbortController();
    current.load?.abort();
    current.load = controller;
    if (!switchVersion) content.hidden = true;
    displayError("");
    refreshControls();
    try {
      const { signal } = controller;
      const [cues, job] = await Promise.all([
        fetch(path(id, "/cues"), { cache: "no-store", signal }).then(json),
        switchVersion ? fetch(path(id), { cache: "no-store", signal }).then(json) : Promise.resolve(null),
      ]);
      if (signal.aborted) return;
      importCues(cues);
      if (job) selectJob(job);
      renderVersions();
      content.hidden = false;
      get("preview").hidden = !current.videoUrl;
      if (media.getAttribute("src") !== current.videoUrl) resetPreview();
      loadWaveform();
      renderPage(0);
    } catch (cause) {
      if (!controller.signal.aborted) {
        displayError(cause.message || "Không đọc được phụ đề.");
        renderVersions();
      }
    } finally {
      if (current.load === controller) {
        current.load = null;
        refreshControls();
      }
    }
  }

  function openEditor() {
    if (!current.job) return;
    panel.hidden = false;
    for (const section of workbench) section.hidden = true;
    speechCard.hidden = true;
    heading.focus({ preventScroll: true });
    panel.scrollIntoView({ block: "start" });
    if (current.rows.length && !content.hidden) return;
    loadCues(current.job.id, false);
  }

  function input(labelText, field, row, index, multiline) {
    const label = document.createElement("label");
    label.textContent = labelText;
    const element = document.createElement(multiline ? "textarea" : "input");
    if (!multiline) element.type = "text";
    else element.rows = 2;
    element.value = row[field];
    element.dataset.field = field;
    element.setAttribute("aria-label", labelText + ", câu " + (index + 1));
    element.addEventListener("focus", () => {
      current.editing = null;
      if (multiline) current.selection = element;
    });
    element.addEventListener("input", () => {
      if (current.editing !== element) {
        rememberRows();
        current.editing = element;
      }
      const replacement = { ...current.rows[index], [field]: element.value };
      current.rows = current.rows.with(index, replacement);
      element.removeAttribute("aria-invalid");
      displayError("");
      refreshControls();
      syncPreview();
    });
    label.append(element);
    return label;
  }

  function action(label, run) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "button-outline";
    button.textContent = label;
    button.addEventListener("click", run);
    return button;
  }

  function renderCue(row, index) {
    const item = document.createElement("li");
    item.className = "editor-cue";
    item.dataset.index = index;
    const head = document.createElement("div");
    head.className = "editor-cue-head";
    const cueIndex = document.createElement("span");
    cueIndex.className = "editor-cue-index";
    cueIndex.textContent = "Câu " + (index + 1);
    const actions = document.createElement("div");
    actions.className = "editor-actions";
    if (current.videoUrl) {
      const jump = action("Xem", () => {
        const time = milliseconds(current.rows[index].start);
        if (time === null) {
          invalid(index, "start", "Mốc bắt đầu chưa hợp lệ ở câu " + (index + 1) + ".");
          return;
        }
        loadVideo(time);
      });
      jump.classList.add("editor-seek");
      jump.setAttribute("aria-label", "Xem từ đây");
      actions.append(jump);
    }
    if (current.exportable) {
      const select = action("Chọn đoạn", () => chooseSegment(index));
      select.dataset.exportCue = "";
      select.setAttribute("aria-label", "Chọn đoạn để xuất");
      actions.append(select);
    }
    const more = document.createElement("details");
    more.className = "cue-options";
    more.name = "cue-options";
    const summary = document.createElement("summary");
    summary.textContent = "Thêm";
    summary.setAttribute("aria-label", "Thao tác với câu " + (index + 1));
    const options = document.createElement("div");
    options.append(action("Tách câu", () => splitCue(index)));
    if (index + 1 < current.rows.length) {
      options.append(action("Gộp với câu sau", () => mergeCue(index)));
    }
    if (current.rows.length > 1) {
      options.append(action("Xóa câu", () => {
        const next = Math.min(index, current.rows.length - 2);
        runEdit(current.rows.toSpliced(index, 1), next);
        focusField(next, "source");
      }));
    }
    more.append(summary, options);
    actions.append(more);
    head.append(cueIndex, actions);
    const times = document.createElement("div");
    times.className = "editor-times";
    times.append(input("Bắt đầu", "start", row, index, false), input("Kết thúc", "end", row, index, false));
    const texts = document.createElement("div");
    texts.className = "editor-texts";
    texts.append(input("Bản gốc", "source", row, index, true));
    if (current.translated) {
      texts.classList.add("is-paired");
      texts.append(input("Bản dịch", "translated", row, index, true));
    }
    item.append(head, times, texts);
    return item;
  }

  function renderPage(page, scroll = true) {
    const lastPage = Math.max(0, Math.ceil(current.rows.length / pageSize) - 1);
    current.page = Math.max(0, Math.min(page, lastPage));
    const first = current.page * pageSize;
    list.replaceChildren(...current.rows.slice(first, first + pageSize).map((row, index) => renderCue(row, first + index)));
    if (scroll) list.scrollTop = 0;
    get("page").textContent = (current.page + 1) + " / " + (lastPage + 1);
    get("pages").hidden = lastPage === 0;
    get("previous").disabled = current.page === 0;
    get("next").disabled = current.page === lastPage;
    current.editing = null;
    current.selection = null;
    refreshControls();
    syncPreview();
  }

  function focusField(index, field) {
    const page = Math.floor(index / pageSize);
    if (page !== current.page) renderPage(page);
    const element = list.querySelector('[data-index="' + index + '"] [data-field="' + field + '"]');
    element?.focus();
    return element;
  }

  function invalid(index, field, message) {
    displayError(message);
    focusField(index, field)?.setAttribute("aria-invalid", "true");
  }

  function rememberRows() {
    current.history.push(current.rows);
    if (current.history.length > 24) current.history.shift();
    current.redo = [];
  }

  function runEdit(rows, index = current.page * pageSize) {
    rememberRows();
    current.rows = rows;
    current.found = null;
    displayError("");
    renderPage(Math.floor(index / pageSize), false);
  }

  function historyStep(from, to) {
    const previous = from.pop();
    if (!previous) return;
    to.push(current.rows);
    current.rows = previous;
    current.found = null;
    displayError("");
    renderPage(current.page, false);
  }

  function pieces(text, ratio, selection) {
    const trimmed = text.trim();
    const points = [];
    let position = 0;
    const chunks = typeof Intl.Segmenter === "function"
      ? [...new Intl.Segmenter().segment(trimmed)].map((part) => part.segment)
      : [...trimmed];
    for (const chunk of chunks.slice(0, -1)) {
      position += chunk.length;
      points.push(position);
    }
    if (!points.length) return null;
    const precise = Number.isInteger(selection) && selection > 0 && selection < text.length;
    const ideal = precise ? selection - (text.length - text.trimStart().length) : trimmed.length * ratio;
    const wordBreaks = points.filter((point) => /\s/u.test(trimmed[point - 1]) || /\s/u.test(trimmed[point]));
    const candidates = !precise && wordBreaks.length ? wordBreaks : points;
    const split = candidates.reduce((closest, point) => Math.abs(point - ideal) < Math.abs(closest - ideal) ? point : closest);
    return [trimmed.slice(0, split).trim(), trimmed.slice(split).trim()];
  }

  function splitCue(index) {
    const row = current.rows[index];
    const span = parseSpan(row);
    if (!span || span.end - span.start < 2) {
      invalid(index, "start", "Câu cần có mốc thời gian hợp lệ và dài ít nhất 2 ms để tách.");
      return;
    }
    const playerMs = Math.round(media.currentTime * 1000);
    const midpoint = span.start + Math.floor((span.end - span.start) / 2);
    const boundary = media.readyState > 0 && playerMs > span.start && playerMs < span.end ? playerMs : midpoint;
    const ratio = (boundary - span.start) / (span.end - span.start);
    const focused = current.selection?.closest(".editor-cue")?.dataset.index === String(index) ? current.selection : null;
    const take = (field) => pieces(row[field], ratio, focused?.dataset.field === field ? focused.selectionEnd : null);
    const source = take("source");
    const translated = current.translated ? take("translated") : ["", ""];
    if (!source || !translated) {
      displayError("Cần đủ nội dung để tách mỗi bản thành hai câu.");
      return;
    }
    runEdit(current.rows.toSpliced(
      index, 1,
      { ...row, end: formatTime(boundary), source: source[0], translated: translated[0] },
      { ...row, id: Symbol(), start: formatTime(boundary), source: source[1], translated: translated[1] },
    ), index);
    focusField(index + 1, "source");
  }

  function mergeCue(index) {
    const first = current.rows[index];
    const second = current.rows[index + 1];
    const firstSpan = parseSpan(first);
    const secondSpan = parseSpan(second);
    if (!firstSpan || !secondSpan) {
      invalid(firstSpan ? index + 1 : index, "start", "Sửa mốc thời gian của hai câu trước khi gộp.");
      return;
    }
    const join = (field) => [first[field].trim(), second[field].trim()].filter(Boolean).join("\n");
    runEdit(current.rows.toSpliced(index, 2, {
      id: first.id,
      start: formatTime(Math.min(firstSpan.start, secondSpan.start)),
      end: formatTime(Math.max(firstSpan.end, secondSpan.end)),
      source: join("source"),
      translated: join("translated"),
    }), index);
    focusField(index, "source");
  }

  function selectedFields() {
    const scope = current.translated ? get("search-scope").value : "source";
    return scope === "both" ? ["source", "translated"] : [scope];
  }

  function literalSearch() {
    const value = get("search").value;
    if (!value) return null;
    const escaped = [...value].map((character) => "\\^$.*+?()[]{}|".includes(character) ? "\\" + character : character).join("");
    return new RegExp(escaped, get("match-case").checked ? "gu" : "gui");
  }

  function findNext() {
    const query = literalSearch();
    const output = get("search-status");
    if (!query) {
      output.textContent = "Nhập nội dung cần tìm.";
      return;
    }
    const matches = [];
    current.rows.forEach((row, index) => {
      for (const field of selectedFields()) {
        for (const match of row[field].matchAll(query)) {
          matches.push({ index, field, from: match.index, to: match.index + match[0].length });
        }
      }
    });
    if (!matches.length) {
      output.textContent = "Không tìm thấy nội dung khớp.";
      return;
    }
    const selected = current.found;
    const previous = selected && matches.findIndex((item) => item.index === selected.index && item.field === selected.field && item.from === selected.from);
    const position = ((previous ?? -1) + 1) % matches.length;
    const match = matches[position];
    const element = focusField(match.index, match.field);
    element?.setSelectionRange(match.from, match.to);
    current.found = match;
    output.textContent = "Kết quả " + (position + 1) + " / " + matches.length;
  }

  function replaceAll() {
    const query = literalSearch();
    const output = get("search-status");
    if (!query) {
      output.textContent = "Nhập nội dung cần tìm.";
      return;
    }
    const replacement = get("replacement").value;
    let count = 0;
    const keys = selectedFields();
    const rows = current.rows.map((row) => {
      const next = { ...row };
      for (const field of keys) {
        next[field] = row[field].replace(query, (match) => {
          if (match !== replacement) count += 1;
          return replacement;
        });
      }
      return next;
    });
    if (count) runEdit(rows);
    output.textContent = count ? "Đã thay " + count + " chỗ." : "Không có thay đổi.";
  }

  function exportCues() {
    const source = [];
    const translated = [];
    for (const [index, row] of current.rows.entries()) {
      const span = parseSpan(row);
      if (!span) {
        invalid(index, "start", "Mốc thời gian không hợp lệ ở câu " + (index + 1) + ". Dùng HH:MM:SS.mmm.");
        return null;
      }
      const times = { start_ms: span.start, end_ms: span.end };
      for (const field of current.translated ? ["source", "translated"] : ["source"]) {
        const text = row[field].trim();
        if (!text) {
          invalid(index, field, "Câu " + (index + 1) + " cần có nội dung.");
          return null;
        }
        (field === "source" ? source : translated).push({ ...times, text });
      }
    }
    return current.translated ? { source, translated } : { source };
  }

  async function persistVersion(body) {
    const job = await fetch(path(current.job.id, "/versions"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    }).then(json);
    if (job?.stage !== "done" || typeof job.id !== "string") throw new Error("Phiên bản trả về không hợp lệ.");
    writeVersions([...current.projectVersions.filter((id) => id !== job.id), job.id]);
    current.saved = current.rows;
    current.savedNotice = true;
    selectJob(job);
    renderVersions();
    return job.id;
  }

  async function saveVersion() {
    if (!current.job || !dirty() || current.load || current.saving || current.exportSubmitting) return;
    const body = exportCues();
    if (!body) return;
    current.saving = true;
    displayError("");
    refreshControls();
    try {
      await persistVersion(body);
    } catch (cause) {
      displayError(cause.message || "Không lưu được phiên bản.");
    } finally {
      current.saving = false;
      refreshControls();
    }
  }

  function exportPending(job) {
    return job && !["done", "failed", "cancelled"].includes(job.stage);
  }

  function chooseSegment(index) {
    const span = parseSpan(current.rows[index]);
    if (!span) {
      invalid(index, "start", "Mốc thời gian không hợp lệ ở câu " + (index + 1) + ".");
      return;
    }
    displayError("");
    current.exportCue = current.rows[index].id;
    if (exportMode.value === "soft") exportMode.value = "horizontal";
    exportPanel.open = true;
    refreshControls();
    exportPanel.scrollIntoView({ block: "nearest" });
    if (!exportButton.disabled) exportButton.focus({ preventScroll: true });
  }

  function selectedSegment() {
    if (!current.exportCue) return null;
    const row = current.rows.find((cue) => cue.id === current.exportCue);
    const span = row && parseSpan(row);
    return span ? { start_ms: span.start, end_ms: span.end } : null;
  }

  function updateCropGuide() {
    const percent = Number(cutBottom.value);
    get("crop-value").textContent = percent + "%";
    cutBottom.setAttribute("aria-valuetext", percent ? percent + "%" : "Tắt");
    cropGuide.hidden = !percent || !exportPanel.open || !exportCleanup.open || exportCleanup.hidden
      || media.hidden || !media.videoWidth || !media.videoHeight;
    if (cropGuide.hidden) return;
    const scale = Math.min(media.clientWidth / media.videoWidth, media.clientHeight / media.videoHeight);
    const width = media.videoWidth * scale;
    const height = media.videoHeight * scale;
    const keep = (100 - percent) / 100;
    Object.assign(cropGuide.style, {
      left: (media.clientWidth - width * keep) / 2 + "px",
      top: (media.clientHeight - height) / 2 + "px",
      width: width * keep + "px",
      height: height * keep + "px",
    });
  }

  function refreshExport(locked) {
    exportPanel.hidden = !current.exportable && !current.exportJob;
    exportForm.hidden = !current.exportable;
    exportTrack.querySelector('option[value="translated"]').disabled = !current.translated;
    const selected = Boolean(current.exportCue);
    const segment = selectedSegment();
    const range = segment ? formatTime(segment.start_ms) + " đến " + formatTime(segment.end_ms)
      : "Chọn lại câu có mốc thời gian hợp lệ.";
    get("export-segment").hidden = !selected || !current.exportable;
    if (get("export-range").textContent !== range) get("export-range").textContent = range;
    exportMode.querySelector('option[value="soft"]').disabled = selected;
    exportCleanup.hidden = !current.exportable || exportMode.value === "soft";
    get("export-full").disabled = locked;
    const pending = Boolean(exportPending(current.exportJob));
    const blocked = locked || !current.tracksLoaded || pending;
    for (const control of [exportMode, exportTrack, exportAudio, exportButton]) control.disabled = blocked;
    cutBottom.disabled = blocked || exportCleanup.hidden;
    updateCropGuide();
    exportButton.disabled = blocked || (selected && !segment);
    exportCancel.hidden = !pending;
    exportCancel.disabled = current.cancellingExport === current.exportJob?.id;
    const label = selected ? "xuất đoạn" : "xuất video";
    get("export-title").textContent = selected ? "Xuất đoạn" : "Xuất video";
    for (const item of list.children) {
      const pressed = Boolean(current.exportCue && current.rows[Number(item.dataset.index)]?.id === current.exportCue);
      item.querySelector("[data-export-cue]")?.setAttribute("aria-pressed", String(pressed));
    }
    get("export-summary-state").textContent = pending ? "Đang xuất" : current.exportJob?.stage === "done"
      ? "Tệp đã sẵn sàng" : exportError.hidden ? "" : "Có lỗi";
    exportButton.textContent = dirty() ? "Lưu và " + label : label[0].toUpperCase() + label.slice(1);
  }

  function showExportError(message) {
    exportError.textContent = message;
    exportError.hidden = !message;
    if (message && !exportPending(current.exportJob)) get("export-summary-state").textContent = "Có lỗi";
  }

  function showExport(job, message) {
    current.exportJob = job;
    const text = job?.versionLabel ? message + " · " + job.versionLabel : message;
    if (exportStatus.textContent !== text) exportStatus.textContent = text;
    const name = job?.mode === "soft" ? "subtitled.mkv" : "rendered.mp4";
    const video = job?.stage === "done" && job.artifacts?.find((file) =>
      file.name === name && file.url === path(job.id, "/artifacts/" + name));
    exportDownload.hidden = !video;
    if (video) {
      exportDownload.href = video.url;
      exportDownload.download = name;
      exportDownload.textContent = job.segment ? "Tải đoạn MP4" : name.endsWith(".mkv") ? "Tải MKV" : "Tải MP4";
    } else {
      exportDownload.removeAttribute("href");
    }
    refreshControls();
  }

  async function followExport(job) {
    let failures = 0;
    while (exportPending(job) && current.exportJob?.id === job.id) {
      await new Promise((resolve) => setTimeout(resolve, failures ? 3000 : 850));
      if (current.exportJob?.id !== job.id) return;
      try {
        const response = await fetch(path(job.id), { cache: "no-store" });
        if (current.exportJob?.id !== job.id) return;
        if (response.status === 404) throw new Error("Không tìm thấy tác vụ xuất.");
        const latest = await json(response);
        if (latest.id !== job.id || typeof latest.stage !== "string") throw new Error("Trạng thái xuất không hợp lệ.");
        failures = 0;
        showExportError("");
        job = { ...job, ...latest };
        const messages = {
          queued: "Đang chờ xử lý…",
          subtitles: "Đang chuẩn bị phụ đề…",
          muxing: "Đang gắn phụ đề vào video…",
          rendering: "Đang kết xuất video…",
          separating: "Đang tách lời thoại gốc khỏi âm thanh nền…",
          dubbing: "Đang tạo giọng lồng tiếng…",
          mixing: "Đang trộn giọng lồng tiếng và âm thanh nền…",
          done: "Video đã sẵn sàng tải xuống.",
          failed: "Xuất video gặp lỗi.",
          cancelled: "Đã hủy xuất video.",
        };
        showExport(job, messages[job.stage] || "Đang xử lý video…");
        if (job.stage === "failed") showExportError(job.error || "Không xuất được video.");
        if (job.stage === "done" && exportDownload.hidden) showExportError("Chưa tìm thấy tệp video đã xuất.");
      } catch {
        if (current.exportJob?.id !== job.id) return;
        if (++failures >= 3) {
          showExport({ ...job, stage: "failed" }, "Không đọc được trạng thái xuất.");
          showExportError("Tác vụ có thể vẫn đang chạy. Mở Tác vụ gần đây để kiểm tra kết quả.");
          return;
        }
        exportStatus.textContent = "Đang kết nối lại để kiểm tra tiến độ…";
      }
    }
  }

  async function startExport(event) {
    event.preventDefault();
    if (!current.job || !current.exportable || exportButton.disabled) return;
    const hasChanges = dirty();
    const body = hasChanges ? exportCues() : null;
    if (hasChanges && !body) return;
    const options = {
      mode: exportMode.value,
      track: exportTrack.value,
      segment: selectedSegment(),
      dub: exportAudio.value !== "original",
      keep_background: exportAudio.value === "dubbed",
      cut_bottom_percent: exportMode.value === "soft" ? null : Number(cutBottom.value) || null,
    };
    current.exportSubmitting = true;
    showExportError("");
    displayError("");
    showExport(null, hasChanges ? "Đang lưu phiên bản trước khi xuất…" : "Đang gửi yêu cầu xuất…");
    let job;
    try {
      const versionId = hasChanges ? await persistVersion(body) : current.job.id;
      const queued = await fetch(path(versionId, "/exports"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(options),
      }).then(json);
      if (queued?.stage !== "queued" || typeof queued.id !== "string") throw new Error("Tác vụ xuất trả về không hợp lệ.");
      const versionLabel = versions.selectedIndex === 0 && current.job.parent_id
        ? "Phiên bản đã lưu"
        : versions.selectedOptions[0]?.textContent;
      job = { ...queued, mode: options.mode, versionLabel, segment: options.segment };
      showExport(job, "Đang chờ xử lý…");
    } catch (cause) {
      showExport(null, "Chưa tạo được tác vụ xuất.");
      showExportError(cause.message || "Không xuất được video.");
    } finally {
      current.exportSubmitting = false;
      refreshControls();
    }
    if (job) await followExport(job);
  }

  async function cancelExport() {
    const job = current.exportJob;
    if (!exportPending(job) || current.cancellingExport === job.id) return;
    current.cancellingExport = job.id;
    refreshControls();
    try {
      await fetch(path(job.id), { method: "DELETE" }).then(json);
    } catch (cause) {
      if (current.exportJob?.id === job.id) showExportError(cause.message);
    } finally {
      if (current.cancellingExport === job.id) current.cancellingExport = null;
      refreshControls();
    }
  }

  function resetPreview() {
    current.requestedSeek = null;
    media.pause();
    media.removeAttribute("src");
    media.load();
    media.hidden = true;
    get("video-wrap").hidden = false;
    get("video-empty").hidden = false;
    get("video-error").hidden = true;
    get("live-caption").hidden = true;
    updateCropGuide();
  }

  function loadVideo(start = null) {
    if (!current.videoUrl) return;
    current.requestedSeek = start;
    if (!media.getAttribute("src")) media.src = current.videoUrl;
    media.hidden = false;
    get("video-wrap").hidden = false;
    get("video-empty").hidden = true;
    get("video-error").hidden = true;
    if (media.readyState > 0) seekLoadedVideo();
  }

  function seekLoadedVideo() {
    if (current.requestedSeek !== null) {
      media.currentTime = Math.min(current.requestedSeek / 1000, media.duration);
      current.requestedSeek = null;
      syncPreview();
    }
  }

  async function loadWaveform() {
    if (!current.videoUrl || current.waveform || current.waveformLoad) return;
    const controller = new AbortController();
    current.waveformLoad = controller;
    try {
      const response = await fetch(path(current.job.id, "/waveform"), { signal: controller.signal });
      if (!response.ok) return;
      const data = await response.json();
      if (controller.signal.aborted || !Array.isArray(data.peaks) || !data.peaks.length
        || !Number.isFinite(data.duration_ms) || data.duration_ms <= 0) return;
      current.waveform = data;
      waveform.hidden = false;
      playhead.max = data.duration_ms;
      drawWaveform();
    } catch {
      // Seeking by cue remains available when no waveform could be read.
    } finally {
      if (current.waveformLoad === controller) current.waveformLoad = null;
    }
  }

  function drawWaveform() {
    if (waveform.hidden || !current.waveform) return;
    const { peaks, duration_ms } = current.waveform;
    const width = canvas.clientWidth;
    const height = canvas.clientHeight;
    if (width <= 0 || height <= 0) return;
    const pixelRatio = window.devicePixelRatio || 1;
    const pixelWidth = Math.round(width * pixelRatio);
    const pixelHeight = Math.round(height * pixelRatio);
    if (canvas.width !== pixelWidth) canvas.width = pixelWidth;
    if (canvas.height !== pixelHeight) canvas.height = pixelHeight;
    const context = canvas.getContext("2d");
    if (!context) return;
    context.setTransform(pixelRatio, 0, 0, pixelRatio, 0, 0);
    context.clearRect(0, 0, width, height);
    const time = current.requestedSeek ?? media.currentTime * 1000;
    const progress = Math.min(1, time / duration_ms);
    if (document.activeElement !== playhead) playhead.value = Math.round(time);
    playhead.setAttribute("aria-valuetext", formatTime(Number(playhead.value)));
    const bars = Math.max(1, Math.min(peaks.length, Math.floor(width / 3)));
    const step = width / bars;
    for (let index = 0; index < bars; index += 1) {
      const from = Math.floor(index * peaks.length / bars);
      const to = Math.floor((index + 1) * peaks.length / bars);
      let peak = 0;
      for (let sample = from; sample < to; sample += 1) {
        if (Number.isFinite(peaks[sample])) peak = Math.max(peak, peaks[sample]);
      }
      const barHeight = Math.max(2, Math.min(1, peak) * height);
      context.fillStyle = index / bars < progress ? "#3448bf" : "#a4b0e2";
      context.fillRect(index * step, (height - barHeight) / 2, Math.max(1, step - 1), barHeight);
    }
  }

  let timelineRows = null;
  let timeline = [];
  function syncPreview() {
    drawWaveform();
    if (media.hidden || !media.getAttribute("src")) return;
    if (current.rows !== timelineRows) {
      timelineRows = current.rows;
      timeline = current.rows.map((row) => parseSpan(row));
    }
    const time = media.currentTime * 1000;
    const indices = timeline.reduce((matches, span, index) => {
      if (span && span.start <= time && time < span.end) matches.push(index);
      return matches;
    }, []);
    for (const row of list.children) row.classList.toggle("is-playing", indices.includes(Number(row.dataset.index)));
    const mode = showCaptions.value;
    const text = indices.slice(0, 2).map((index) => {
      const row = current.rows[index];
      return mode === "both" ? row.source + "\n" + row.translated : row[mode];
    }).join("\n");
    const line = get("live-caption");
    if (line.textContent !== text) line.textContent = text;
    line.hidden = !text;
  }

  openButton.addEventListener("click", openEditor);
  closeButton.addEventListener("click", () => closeEditor());
  saveButton.addEventListener("click", saveVersion);
  exportForm.addEventListener("submit", startExport);
  exportMode.addEventListener("change", () => refreshControls());
  exportPanel.addEventListener("toggle", updateCropGuide);
  exportCleanup.addEventListener("toggle", updateCropGuide);
  cutBottom.addEventListener("input", updateCropGuide);
  exportCancel.addEventListener("click", cancelExport);
  get("export-full").addEventListener("click", () => {
    current.exportCue = null;
    refreshControls();
    if (!exportMode.disabled) exportMode.focus();
  });
  versions.addEventListener("change", () => {
    if (dirty() && !window.confirm("Bỏ các thay đổi chưa lưu và mở phiên bản khác?")) {
      renderVersions();
      return;
    }
    loadCues(versions.value, true);
  });
  get("previous").addEventListener("click", () => renderPage(current.page - 1));
  get("next").addEventListener("click", () => renderPage(current.page + 1));
  get("undo").addEventListener("click", () => historyStep(current.history, current.redo));
  get("redo").addEventListener("click", () => historyStep(current.redo, current.history));
  list.addEventListener("keydown", (event) => {
    const menu = event.target.closest(".cue-options[open]");
    if (event.key === "Escape" && menu) {
      menu.open = false;
      menu.querySelector("summary").focus();
    }
  });
  get("find-next").addEventListener("click", findNext);
  get("replace-all").addEventListener("click", replaceAll);
  for (const control of ["search", "search-scope", "match-case"]) {
    get(control).addEventListener("input", () => {
      current.found = null;
      get("search-status").textContent = "";
    });
  }
  get("search").addEventListener("keydown", (event) => {
    if (event.key === "Enter") findNext();
  });
  get("load-video").addEventListener("click", () => loadVideo());
  playhead.addEventListener("input", () => loadVideo(Number(playhead.value)));
  canvas.addEventListener("click", (event) => {
    if (!current.waveform) return;
    const bounds = canvas.getBoundingClientRect();
    const time = (event.clientX - bounds.left) / bounds.width * current.waveform.duration_ms;
    loadVideo(Math.max(0, Math.round(time)));
  });
  if (typeof ResizeObserver === "function") {
    new ResizeObserver(drawWaveform).observe(canvas);
    new ResizeObserver(updateCropGuide).observe(media);
  }
  media.addEventListener("loadedmetadata", seekLoadedVideo);
  media.addEventListener("loadedmetadata", updateCropGuide);
  media.addEventListener("timeupdate", syncPreview);
  showCaptions.addEventListener("change", syncPreview);
  media.addEventListener("error", () => {
    if (!media.getAttribute("src")) return;
    media.hidden = true;
    get("video-error").hidden = false;
    get("video-wrap").hidden = true;
    get("live-caption").hidden = true;
    updateCropGuide();
  });
  window.addEventListener("beforeunload", (event) => {
    if (!dirty() && !current.saving && !current.exportSubmitting) return;
    event.preventDefault();
    event.returnValue = "";
  });

  return { updateJob, allowNewJob, showResults: () => { if (!panel.hidden) closeEditor(false); } };
};
