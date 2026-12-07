"use strict";

const mediaControls = (() => {
  const find = (id) => document.getElementById(id);
  const link = find("input-url");
  const output = find("download-option");
  const inspect = find("inspect-media");
  const status = find("inspect-status");
  const dub = find("dub-video");
  const layout = find("render-layout");
  const title = find("render-title");
  const clipSettings = find("clip-settings");
  const clipEnabled = find("clip-enable");
  const clipOptions = find("clip-options");
  const speechForm = find("speech-form");
  let activeProbe = null;

  function clearFormats() {
    activeProbe?.abort();
    activeProbe = null;
    inspect.disabled = false;
    output.replaceChildren(new Option("Video · tự động", ""));
    status.textContent = "";
  }

  function describe(option) {
    const labels = { video: "Video", audio: "Âm thanh", subtitle: "Phụ đề" };
    const resolution = option.height ? option.height + "p" : "";
    const bitrate = option.bitrateKbps ? Math.round(option.bitrateKbps) + " kb/s" : "";
    const origin = option.subtitleSource === "automatic" ? "Tự động" : "";
    return [
      labels[option.mediaType], option.container?.toUpperCase(), resolution, bitrate,
      option.audioLanguage || option.subtitleName || option.subtitleLanguage, origin,
    ].filter(Boolean).join(" · ");
  }

  function sync(mode, downloadOnly, audioOnly, hasCaptions) {
    find("download-options").hidden = !downloadOnly;
    if (!downloadOnly && activeProbe) clearFormats();
    find("native-captions-row").hidden = mode !== "url" || hasCaptions;
    find("render-layout-row").hidden = mode === "captions" || audioOnly;
    syncRenderTitle();
    find("dubbing-options").hidden = !dub.checked;
    find("dub-background-row").hidden = mode === "captions";
    clipSettings.hidden = mode === "captions" || audioOnly || downloadOnly;
    syncClipOptions();
  }

  function syncRenderTitle() {
    find("render-title-row").hidden = find("render-layout-row").hidden || layout.value !== "vertical";
  }

  function syncClipOptions() {
    clipOptions.hidden = !clipEnabled.checked;
    for (const input of clipOptions.querySelectorAll("input")) {
      input.disabled = clipOptions.hidden || clipSettings.hidden;
    }
  }

  function append(data, mode, downloadOnly, audioOnly) {
    if (downloadOnly) {
      if (output.value) data.append("download_option", output.value);
      return;
    }
    if (mode === "url" && !find("native-captions-row").hidden && !find("native-captions").checked) {
      data.append("native_captions", "false");
    }
    if (dub.checked) {
      data.append("dub", "true");
      if (mode !== "captions" && find("dub-background").checked) data.append("keep_background", "true");
      const voice = find("dub-voice").value.trim();
      if (voice) data.append("voice", voice);
    }
    if (mode !== "captions" && !audioOnly && find("clip-enable").checked) {
      data.append("clips", find("clip-count").value || "3");
      data.append("min_clip_seconds", find("clip-min").value || "90");
      data.append("max_clip_seconds", find("clip-max").value || "180");
    }
    if (mode !== "captions" && !audioOnly && layout.value) {
      data.append("render", layout.value);
      if (layout.value === "vertical" && title.value.trim()) data.append("title", title.value.trim());
    }
  }

  link.addEventListener("input", clearFormats);
  find("sample").addEventListener("click", clearFormats);
  inspect.addEventListener("click", async () => {
    clearFormats();
    const url = link.value.trim();
    if (!url) {
      status.textContent = "Dán liên kết video để xem định dạng.";
      link.focus();
      return;
    }
    const controller = new AbortController();
    activeProbe = controller;
    inspect.disabled = true;
    status.textContent = "Đang đọc các định dạng…";
    try {
      const response = await fetch("/api/downloads/probe", {
        method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ url }), signal: controller.signal,
      });
      const value = await response.json().catch(() => null);
      if (!response.ok || !value) throw new Error(value?.error || "Không đọc được định dạng.");
      if (activeProbe !== controller) return;
      const groups = new Map();
      for (const option of value.options || []) {
        if (!["audio", "video", "subtitle"].includes(option.mediaType) || !option.id) continue;
        if (!groups.has(option.mediaType)) {
          const group = document.createElement("optgroup");
          group.label = { audio: "Âm thanh", video: "Video", subtitle: "Phụ đề" }[option.mediaType];
          groups.set(option.mediaType, group);
          output.append(group);
        }
        groups.get(option.mediaType).append(new Option(describe(option), option.id));
      }
      status.textContent = groups.size
        ? [value.title, value.platform].filter(Boolean).join(" · ")
        : "Không có định dạng riêng. Bạn có thể thử tải ở chế độ tự động.";
    } catch (error) {
      if (activeProbe === controller) status.textContent = error.message || "Không đọc được định dạng.";
    } finally {
      if (activeProbe === controller) {
        activeProbe = null;
        inspect.disabled = false;
      }
    }
  });
  layout.addEventListener("change", syncRenderTitle);
  clipEnabled.addEventListener("change", syncClipOptions);
  speechForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = find("speech-submit");
    const speechStatus = find("speech-status");
    const result = find("speech-result");
    const text = find("speech-text").value.trim();
    if (!text || button.disabled) return;
    result.hidden = true;
    button.disabled = true;
    speechStatus.textContent = "Đang tạo giọng đọc…";
    try {
      const response = await fetch("/api/tts", {
        method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          text,
          voice: find("speech-voice").value.trim() || null,
          speed: Number(find("speech-speed").value) || null,
          instructions: find("speech-instructions").disabled ? null : (find("speech-instructions").value.trim() || null),
        }),
      });
      const value = await response.json();
      if (!response.ok) throw new Error(value.error || "Không tạo được giọng đọc.");
      const file = value.artifacts?.find((item) => item.name === "narration.mp3");
      if (!file || !/^\/api\/jobs\/[a-f0-9-]+\/artifacts\/narration\.mp3$/.test(file.url)) {
        throw new Error("Máy chủ chưa trả tệp âm thanh phù hợp.");
      }
      find("speech-preview").src = file.url;
      find("speech-download").href = file.url;
      speechStatus.textContent = "Đã tạo giọng đọc.";
      result.hidden = false;
    } catch (error) {
      speechStatus.textContent = error.message || "Không tạo được giọng đọc.";
    } finally {
      button.disabled = false;
    }
  });

  function applySpeechSettings(settings) {
    const elevenLabs = settings.tts_engine === "elevenlabs";
    for (const id of ["speech-voice", "dub-voice"]) {
      const input = find(id);
      if (elevenLabs) input.removeAttribute("list");
      else input.setAttribute("list", "speech-voices");
      input.labels[0].textContent = elevenLabs ? "Voice ID ElevenLabs" : "Tên hoặc ID giọng";
      input.placeholder = elevenLabs ? "Dùng Voice ID mặc định" : "Giọng mặc định";
    }
    const speed = find("speech-speed");
    speed.min = elevenLabs ? "0.7" : "0.25";
    speed.max = elevenLabs ? "1.2" : "4";
    find("speech-instructions").disabled = elevenLabs;
    find("speech-instructions-row").hidden = elevenLabs;
    const provider = settings.providers?.find((entry) => entry.id === "ELEVENLABS");
    const needsKey = elevenLabs && provider?.test_status === "missing_configuration";
    find("dub-provider-setup").hidden = !needsKey;
    find("speech-provider-setup").hidden = !needsKey;
  }

  let settingsSaved = false;
  window.addEventListener("studio:settings-saved", ({ detail }) => {
    settingsSaved = true;
    applySpeechSettings(detail);
  });
  fetch("/api/settings", { cache: "no-store" })
    .then((response) => response.ok ? response.json() : null)
    .then((settings) => { if (settings && !settingsSaved) applySpeechSettings(settings); })
    .catch(() => {});

  return { append, sync };
})();
