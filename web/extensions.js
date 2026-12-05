"use strict";

const item = id => document.getElementById(id);
const params = new URLSearchParams(location.search);
const root = "/api/extensions/";
async function api(path, method = "GET", body) {
  const response = await fetch(root + path, {method, headers: {"Content-Type": "application/json"}, body: body === undefined ? undefined : JSON.stringify(body)});
  if (response.status === 204 || response.status === 201) return;
  const value = await response.json();
  if (!response.ok) throw new Error(value.error || "Không thể thực hiện thao tác.");
  return value;
}
function button(label, action) {
  const node = document.createElement("button");
  node.type = "button";
  node.className = "text-button";
  node.textContent = label;
  node.addEventListener("click", () => attempt(action));
  return node;
}
function attempt(action) {
  Promise.resolve().then(action).catch(error => { item("status").textContent = error.message; });
}
function fillNote(note = {}) {
  item("note-id").value = note.id || "";
  item("note-title").value = note.title || "";
  item("note-text").value = note.text || "";
  item("note-project").value = note.project || params.get("project") || "";
  item("note-thread").value = note.thread || params.get("thread") || "";
  item("note-active").checked = Boolean(note.include_in_agent);
}
async function refresh() {
  const [skills, notes] = await Promise.all([api("skills"), api("memory")]);
  item("skills").replaceChildren(...skills.map(skill => {
    const row = document.createElement("li");
    row.textContent = skill.title + (skill.description ? " · " + skill.description : "");
    if (skill.managed) row.append(button("Xóa", async () => {
      if (confirm("Xóa Skill này?")) { await api("skills/" + encodeURIComponent(skill.id), "DELETE"); await refresh(); }
    }));
    return row;
  }));
  item("notes").replaceChildren(...notes.map(note => {
    const row = document.createElement("li");
    row.append(button(note.title, () => fillNote(note)), button("Xóa", async () => {
      if (confirm("Xóa bộ nhớ này?")) { await api("memory/" + encodeURIComponent(note.id), "DELETE"); fillNote(); await refresh(); }
    }));
    return row;
  }));
}
item("skill-form").addEventListener("submit", event => {
  event.preventDefault();
  attempt(async () => {
    await api("skills", "POST", Object.fromEntries(["id", "title", "description", "body"].map(key => [key, item("skill-" + key).value.trim()])));
    item("skill-form").reset();
    await refresh();
  });
});
item("note-form").addEventListener("submit", event => {
  event.preventDefault();
  attempt(async () => {
    const id = item("note-id").value;
    const note = Object.fromEntries(["id", "title", "text", "project", "thread"].map(key => [key, item("note-" + key).value.trim()]));
    note.project ||= null;
    note.thread ||= null;
    note.include_in_agent = item("note-active").checked;
    await api(id ? "memory/" + encodeURIComponent(id) : "memory", id ? "PUT" : "POST", note);
    fillNote();
    await refresh();
  });
});
item("note-new").addEventListener("click", () => fillNote());
fillNote();
attempt(refresh);

item("mcp-load").addEventListener("click", () => attempt(async () => {
  item("mcp-status").textContent = "Đang đọc cấu hình…";
  item("mcp-list").replaceChildren();
  try {
    const list = await api("mcp");
    item("mcp-status").textContent = list.length ? "" : "Chưa cấu hình máy chủ MCP.";
    item("mcp-list").replaceChildren(...list.map(server => {
      const row = document.createElement("li");
      row.textContent = server.name + " · " + server.transport + " · " + (server.enabled ? "Đã bật" : "Đã tắt");
      return row;
    }));
  } catch (error) {
    item("mcp-status").textContent = error.message;
  }
}));
