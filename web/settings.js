"use strict";

const get = (id) => document.getElementById(id);
const form = get("settings-form");
const picker = get("settings-providers");
const tools = get("settings-tools");
const save = get("settings-save");
const reload = get("reload");
const confirmLine = get("settings-confirm-line");
const confirmation = get("settings-confirm");
const settingsMessage = get("settings-message");

const statusLabels = {
  not_run: ["Chưa kiểm tra kết nối", ""],
  missing_configuration: ["Thiếu cấu hình", "missing"],
  local_prerequisites_ready: ["Đủ điều kiện chạy cục bộ", "ready"],
  local_prerequisites_missing: ["Thiếu công cụ hoặc mô hình", "missing"],
  shared_configuration: ["Dùng chung", ""],
};
const authLabels = {
  none: "Chưa đặt khóa",
  stored: "Khóa đã lưu",
  environment: "Khóa từ biến môi trường",
  disabled: "Đã tắt gửi khóa",
  local: "Chạy trên máy này",
};
const fieldLabels = {
  name: "Tên nhà cung cấp",
  address: "Địa chỉ API",
  model: "Mã mô hình",
  asr_engine: "Cách nhận dạng",
  translation_engine: "Cách dịch",
  tts_engine: "Nhà cung cấp giọng đọc đang dùng",
  model_path: "Đường dẫn mô hình GGML",
  voice: "Mã giọng mặc định",
};

let settings = null;
let saving = false;
let controls = [];

function node(tag, className, label) {
  const element = document.createElement(tag);
  if (className) element.className = className;
  if (label) element.textContent = label;
  return element;
}

function showMessage(message, error = false) {
  settingsMessage.textContent = message;
  settingsMessage.dataset.error = String(error);
}

function addOption(select, value, label) {
  select.append(new Option(label, value));
}

function stateBadge(text, state) {
  const badge = node("span", "settings-state", text);
  badge.dataset.state = state;
  return badge;
}

function renderTools(items) {
  tools.replaceChildren();
  for (const tool of items) {
    const row = node("li", "settings-tool");
    const head = node("div", "settings-tool-top");
    head.append(
      node("strong", "", tool.id),
      stateBadge(tool.available ? "Tìm thấy" : "Chưa tìm thấy", tool.available ? "ready" : "missing"),
    );
    row.append(head, node("p", "settings-small", tool.capabilities.join(" · ")));
    tools.append(row);
  }
  get("tools-section").hidden = false;
}

function labelValue(list, label, value) {
  if (!value) return;
  const row = node("p", "settings-small");
  row.append(node("b", "", label + " "), document.createTextNode(value));
  list.append(row);
}

function renderProvider(provider, expanded) {
  const details = node("details", "settings-provider");
  details.dataset.provider = provider.id;
  details.open = expanded;
  const summary = node("summary");
  const [stateText, state] = statusLabels[provider.test_status] || ["", ""];
  summary.append(node("strong", "", provider.label), stateBadge(stateText, state));
  const body = node("div", "settings-provider-body");
  const meta = node("div", "settings-provider-meta");
  labelValue(meta, "Nhà cung cấp", provider.name);
  labelValue(meta, "Địa chỉ", provider.host);
  labelValue(meta, "Mô hình", provider.model);
  labelValue(meta, "Xác thực", authLabels[provider.auth]);
  labelValue(meta, "Chức năng", provider.capabilities.join(" · "));
  body.append(meta);
  if (provider.fields.length) {
    const fields = node("div", "settings-fields");
    for (const field of provider.fields) {
      fields.append(field.kind === "key" ? renderKey(field) : renderField(field));
    }
    body.append(fields);
  }
  details.append(summary, body);
  return details;
}

function renderField(field) {
  const container = node("div", "settings-field");
  const id = "option-" + field.name;
  const label = node("label", "", fieldLabels[field.kind]);
  label.htmlFor = id;
  const unlocked = field.source !== "environment";
  const input = node(["asr_engine", "translation_engine", "tts_engine"].includes(field.kind) ? "select" : "input");
  input.id = id;
  input.disabled = !unlocked;
  if (field.kind === "asr_engine") {
    addOption(input, "", "Mặc định");
    addOption(input, "openai", "API tương thích OpenAI");
    addOption(input, "whisper-cli", "whisper.cpp cục bộ");
  } else if (field.kind === "translation_engine") {
    addOption(input, "", "Mặc định");
    addOption(input, "openai", "API tương thích OpenAI");
    addOption(input, "claude-code", "Claude Code (gói Claude đã đăng nhập)");
  } else if (field.kind === "tts_engine") {
    addOption(input, "openai", "API tương thích OpenAI");
    addOption(input, "elevenlabs", "ElevenLabs");
  } else {
    input.type = field.kind === "address" ? "url" : "text";
    input.maxLength = { address: 2048, model_path: 4096 }[field.kind] || 256;
    input.autocomplete = "off";
    input.spellcheck = false;
    if (field.kind === "address") input.placeholder = "https://api.openai.com/v1";
  }
  const initialValue = field.value ?? (field.kind === "tts_engine" ? settings.tts_engine : "");
  input.value = initialValue;
  container.append(label, input);
  if (unlocked) {
    controls.push({
      name: field.name,
      sensitive: field.kind === "address",
      read() {
        const value = input.value.trim();
        return value === initialValue ? undefined : (value || null);
      },
    });
  } else {
    container.append(node("p", "settings-small", "Đang dùng biến môi trường " + field.name));
  }
  return container;
}

function renderKey(field) {
  const container = node("div", "settings-field");
  const group = node("fieldset");
  const select = node("select");
  select.setAttribute("aria-label", "Thay đổi API key");
  group.append(node("legend", "", "API key"), select);
  container.append(group);
  if (field.source === "environment") {
    addOption(select, "keep", "Dùng biến môi trường");
    select.disabled = true;
    group.append(node("p", "settings-small", "Đang dùng biến môi trường " + field.name));
    return container;
  }
  addOption(select, "keep", "Giữ cấu hình hiện tại");
  addOption(select, "replace", "Nhập khóa mới");
  addOption(select, "disable", "Tắt gửi khóa");
  if (field.saved) addOption(select, "remove", "Xóa cấu hình khóa đã lưu");
  const password = node("input", "settings-secret");
  password.type = "password";
  password.autocomplete = "new-password";
  password.setAttribute("aria-label", "Khóa API mới");
  password.maxLength = 4096;
  password.hidden = true;
  password.disabled = true;
  group.append(password);
  if (field.suspended) {
    group.append(node("p", "settings-small", "Địa chỉ đã đổi. Nhập lại khóa để dùng cấu hình mới."));
  }
  select.addEventListener("change", () => {
    const replacing = select.value === "replace";
    password.hidden = !replacing;
    password.disabled = !replacing;
    password.required = replacing;
    if (!replacing) password.value = "";
  });
  controls.push({
    name: field.name,
    sensitive: true,
    read() {
      if (select.value === "replace") return password.value.trim() || undefined;
      if (select.value === "remove") return null;
      if (select.value === "disable") return "";
      return undefined;
    },
  });
  return container;
}

function changeSet() {
  const changes = {};
  let sensitive = false;
  for (const control of controls) {
    const value = control.read();
    if (value === undefined) continue;
    changes[control.name] = value;
    sensitive ||= control.sensitive;
  }
  return { changes, sensitive };
}

function updateActions() {
  const { changes, sensitive } = changeSet();
  confirmLine.hidden = !sensitive;
  confirmation.required = sensitive;
  if (!sensitive) confirmation.checked = false;
  save.disabled = saving || Object.keys(changes).length === 0;
}

function render(data) {
  const open = new Set(Array.from(picker.querySelectorAll("[open]"), (item) => item.dataset.provider));
  settings = data;
  controls = [];
  renderTools(data.tools);
  picker.replaceChildren(...data.providers.map((provider) => renderProvider(provider, open.has(provider.id))));
  form.hidden = false;
  get("settings-readonly").hidden = data.editable;
  get("settings-actions").hidden = !data.editable;
  confirmation.checked = false;
  updateActions();
}

async function loadSettings() {
  reload.disabled = true;
  try {
    const response = await fetch("/api/settings", { cache: "no-store" });
    if (!response.ok) throw new Error("Không thể tải cài đặt.");
    render(await response.json());
    showMessage("");
  } catch (error) {
    showMessage(error.message || "Không thể tải cài đặt.", true);
  } finally {
    reload.disabled = false;
  }
}

async function saveSettings(event) {
  event.preventDefault();
  if (saving || !settings?.editable) return;
  const { changes } = changeSet();
  saving = true;
  reload.disabled = true;
  updateActions();
  showMessage("Đang lưu…");
  try {
    const response = await fetch("/api/settings", {
      method: "PATCH",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        revision: settings.revision,
        changes,
        confirm_credentials: confirmation.checked,
      }),
    });
    const data = await response.json();
    if (!response.ok) throw new Error(data.error || "Không thể lưu cài đặt.");
    render(data);
    window.parent.dispatchEvent(new CustomEvent("studio:settings-saved", { detail: data }));
    showMessage("Đã lưu cài đặt.");
  } catch (error) {
    showMessage(error.message || "Không thể lưu cài đặt.", true);
  } finally {
    saving = false;
    reload.disabled = false;
    updateActions();
  }
}

form.addEventListener("input", updateActions);
form.addEventListener("change", updateActions);
form.addEventListener("submit", saveSettings);
reload.addEventListener("click", loadSettings);
loadSettings();
