'use strict';

const byId = (id) => document.getElementById(id);
const API = '/api/agent';
const terminal = new Set(['completed', 'cancelled', 'failed']);
const projectSelect = byId('agent-project');
const threadSelect = byId('agent-thread');
const transcript = byId('agent-transcript');
const prompt = byId('agent-prompt');
const submit = byId('agent-submit');
const stop = byId('agent-cancel');
const notice = byId('agent-notice');
const turns = new Map();
let channel;
let projectId = '';
let threadId = '';
let runId = '';
let selection = 0;
let sending = false;

function alertStatus(message, error = false) {
  notice.textContent = message;
  notice.hidden = !message;
  notice.dataset.error = String(error);
}
function report(error) { alertStatus(error.message || 'Không thể kết nối máy chủ.', true); }

function stored(key, value) {
  try {
    const name = `opencreator-agent:${key}`;
    if (value === undefined) return localStorage.getItem(name);
    if (value) localStorage.setItem(name, value);
    else localStorage.removeItem(name);
  } catch { /* Browser storage is optional. */ }
  return null;
}

async function request(path, options = {}) {
  const response = await fetch(path, { cache: 'no-store', ...options });
  const body = await response.json().catch(() => null);
  if (!response.ok) throw new Error(body?.error || `Máy chủ trả HTTP ${response.status}.`);
  return body;
}
function post(path, body) {
  return request(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
}
function projectPath() { return `${API}/projects/${projectId}`; }
function runsPath() { return `${projectPath()}/threads/${threadId}/runs`; }

function setOptions(select, records, preferred, empty) {
  select.replaceChildren(...records.map(({ id, title }) => new Option(title, id)));
  if (!records.length) select.append(new Option(empty, ''));
  select.value = records.find(({ id }) => id === preferred)?.id || records[0]?.id || '';
}

function state() {
  submit.disabled = sending || Boolean(runId);
  stop.hidden = !runId;
}

function stopUpdates() {
  if (channel) channel.close();
  channel = null;
}

function showTurn(run) {
  let item = turns.get(run.id);
  const stickBottom = transcript.scrollHeight - transcript.clientHeight - transcript.scrollTop < 72;
  if (!item) {
    item = byId('agent-turn-template').content.firstElementChild.cloneNode(true);
    item.querySelector('.agent-user-text').textContent = run.prompt;
    turns.set(run.id, item);
    transcript.append(item);
  }
  const status = item.querySelector('.agent-turn-state');
  const statuses = { starting: 'Đang mở Codex…', running: 'Đang xử lý…', cancelling: 'Đang dừng…', cancelled: 'Đã dừng.' };
  status.textContent = statuses[run.status] || '';
  status.hidden = !status.textContent;
  item.querySelector('.agent-answer').textContent = run.output || '';
  const summary = item.querySelector('.agent-summary');
  summary.hidden = !run.summary;
  summary.querySelector('p').textContent = run.summary || '';
  const activity = item.querySelector('.agent-activity');
  activity.hidden = !run.activity.length;
  activity.querySelector('ol').replaceChildren(...run.activity.map(({ label }) => {
    const entry = document.createElement('li');
    entry.textContent = label;
    return entry;
  }));
  const error = item.querySelector('.agent-error');
  error.hidden = !run.error;
  error.textContent = run.error || '';
  if (stickBottom) transcript.scrollTop = transcript.scrollHeight;
}

function watchRun(run, path, current) {
  stopUpdates();
  runId = run.id;
  state();
  const source = new EventSource(`${path}/${run.id}/events`);
  channel = source;
  function update(snapshot) {
    if (current !== selection || channel !== source) return;
    showTurn(snapshot);
    if (terminal.has(snapshot.status)) {
      stopUpdates();
      runId = '';
      state();
    }
  }
  source.addEventListener('run', (event) => {
    try { update(JSON.parse(event.data)); } catch (error) { report(error); }
  });
  source.addEventListener('error', async () => {
    try { update(await request(`${path}/${run.id}`)); }
    catch (error) { if (current === selection) report(error); }
  });
}

async function loadProjects(preferred = stored('project')) {
  const projects = await request(`${API}/projects`);
  setOptions(projectSelect, projects, preferred, 'Chưa có dự án');
  await selectProject(projectSelect.value);
}

async function loadFiles(path, current) {
  const files = await request(`${path}/files`);
  if (current !== selection) return;
  byId('agent-file-list').replaceChildren(...files.map((name) => {
    const entry = document.createElement('li');
    entry.textContent = name;
    return entry;
  }));
}

async function selectProject(id) {
  stopUpdates();
  const current = ++selection;
  projectId = id;
  stored('project', id);
  byId('agent-thread-panel').hidden = !id;
  byId('agent-files-panel').hidden = !id;
  const path = projectPath();
  const threads = id ? await request(`${path}/threads`) : [];
  if (current !== selection) return;
  setOptions(threadSelect, threads, stored(`thread:${id}`), 'Chưa có hội thoại');
  await selectThread(threadSelect.value);
}

async function selectThread(id) {
  stopUpdates();
  const current = ++selection;
  threadId = id;
  stored(`thread:${projectId}`, id);
  runId = '';
  sending = false;
  prompt.value = '';
  turns.clear();
  transcript.replaceChildren();
  alertStatus('');
  byId('agent-empty').hidden = Boolean(id);
  byId('agent-start').textContent = projectId ? 'Tạo hội thoại' : 'Tạo dự án';
  byId('agent-conversation').hidden = !id;
  const query = new URLSearchParams({ project: projectId });
  if (id) query.set('thread', id);
  byId('agent-memory-link').href = `/extensions?${query}#memory`;
  const path = projectPath();
  if (projectId) loadFiles(path, current).catch(report);
  if (!id) return;
  byId('agent-active-title').textContent = threadSelect.selectedOptions[0]?.textContent || 'Hội thoại';
  const activePath = runsPath();
  state();
  const history = await request(activePath);
  if (current !== selection) return;
  for (const run of history) showTurn(run);
  const active = history.find((run) => !terminal.has(run.status));
  if (active) watchRun(active, activePath, current);
}

byId('agent-start').addEventListener('click', () => {
  byId(projectId ? 'agent-create-thread' : 'agent-create-project').open = true;
  byId(projectId ? 'agent-thread-name' : 'agent-project-name').focus();
});
projectSelect.addEventListener('change', () => selectProject(projectSelect.value).catch(report));
threadSelect.addEventListener('change', () => selectThread(threadSelect.value).catch(report));

byId('agent-project-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const button = event.currentTarget.querySelector('button');
  button.disabled = true;
  try {
    const field = byId('agent-project-name');
    const project = await post(`${API}/projects`, { title: field.value });
    field.value = '';
    byId('agent-create-project').open = false;
    await loadProjects(project.id);
    byId('agent-create-thread').open = true;
    byId('agent-thread-name').focus();
  } catch (error) { report(error); }
  finally { button.disabled = false; }
});

byId('agent-thread-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const current = selection;
  const button = event.currentTarget.querySelector('button');
  button.disabled = true;
  try {
    const field = byId('agent-thread-name');
    const thread = await post(`${projectPath()}/threads`, { title: field.value });
    if (current !== selection) return;
    field.value = '';
    stored(`thread:${projectId}`, thread.id);
    byId('agent-create-thread').open = false;
    await selectProject(projectId);
    prompt.focus();
  } catch (error) { report(error); }
  finally { button.disabled = false; }
});

byId('agent-send').addEventListener('submit', async (event) => {
  event.preventDefault();
  if (sending || runId) return;
  const current = selection;
  const path = runsPath();
  const skills = Array.from(byId('agent-skills').querySelectorAll('input:checked'), (skill) => skill.value);
  sending = true;
  state();
  alertStatus('');
  try {
    const run = await post(path, { text: prompt.value, skills, use_memory: byId('agent-use-memory').checked });
    if (current !== selection) return;
    prompt.value = '';
    showTurn(run);
    watchRun(run, path, current);
  } catch (error) { report(error); }
  finally {
    if (current === selection) {
      sending = false;
      state();
    }
  }
});

stop.addEventListener('click', async () => {
  if (!runId) return;
  stop.disabled = true;
  try { await request(`${runsPath()}/${runId}`, { method: 'DELETE' }); }
  catch (error) { report(error); }
  finally { stop.disabled = false; }
});

byId('agent-file').addEventListener('change', async (event) => {
  const input = event.currentTarget;
  const file = input.files[0];
  if (!file) return;
  const path = projectPath();
  const current = selection;
  input.disabled = true;
  try {
    if (file.size > 700 * 1024) throw new Error('Tệp văn bản vượt 700 KiB.');
    const text = new TextDecoder('utf-8', { fatal: true }).decode(await file.arrayBuffer());
    await post(`${path}/files`, { name: file.name, text });
    if (current === selection) {
      await loadFiles(path, current);
      alertStatus(`Đã thêm ${file.name}.`);
    }
  } catch (error) { report(error); }
  finally {
    input.value = '';
    input.disabled = false;
  }
});

byId('agent-copy-ids').addEventListener('click', async () => {
  const ids = `Dự án ${projectId}\nHội thoại ${threadId}`;
  try { await navigator.clipboard.writeText(ids); alertStatus('Đã sao chép mã dự án và hội thoại.'); }
  catch { alertStatus(ids); }
});

async function loadSkills() {
  const body = await request('/api/extensions/skills');
  const skills = Array.isArray(body) ? body : body?.skills || [];
  const list = byId('agent-skills');
  for (const skill of skills) {
    if (!skill?.id || !skill.title) continue;
    const label = document.createElement('label');
    const box = document.createElement('input');
    box.type = 'checkbox';
    box.value = skill.id;
    label.title = skill.description || '';
    label.append(box, skill.title);
    list.append(label);
  }
}

loadProjects().catch(report);
loadSkills().catch(() => {});
