'use strict';

const byId = (id) => document.getElementById(id);
const form = byId('schedule-form');
const sourceType = byId('source-type');
const mode = byId('schedule-mode');
const jobPicker = byId('source-job');
const videoPicker = byId('source-video');
const captionsPicker = byId('source-captions');
const saving = byId('save-schedule');
const notice = byId('notice');
const modeNames = { download: 'Tải video', captions: 'Tạo phụ đề gốc', translate: 'Dịch phụ đề' };
const runNames = { running: 'Đang xử lý', done: 'Hoàn thành', failed: 'Thất bại', cancelled: 'Đã hủy', skipped: 'Bỏ qua' };
const dateLabel = new Intl.DateTimeFormat('vi-VN', { dateStyle: 'medium', timeStyle: 'short' });
const videoName = /\.(mp4|mkv|webm|mov|avi|m4v|mpeg|mpg|ts|flv|ogv|wav|mp3|m4a|aac|flac|opus|ogg|oga|aif|aiff|wma|weba)$/i;
const captionsName = /\.(srt|vtt)$/;
let schedules = [];
let jobs = [];
let activeId = null;
let lastPayload = '';
let mutating = false;
let loading = false;

function element(tag, text, className) {
  const node = document.createElement(tag);
  if (text) node.textContent = text;
  if (className) node.className = className;
  return node;
}

function notify(message, error = false) {
  notice.hidden = !message;
  notice.dataset.error = String(error);
  notice.textContent = message;
}

async function request(path, method = 'GET', data) {
  const result = await fetch(path, {
    method,
    cache: 'no-store',
    headers: data === undefined ? {} : { 'Content-Type': 'application/json' },
    body: data === undefined ? undefined : JSON.stringify(data),
  });
  if (!result.ok) {
    const error = await result.json().catch(() => null);
    throw new Error(error?.error || `Yêu cầu thất bại (${result.status}).`);
  }
  return result.status === 204 ? null : result.json();
}

function option(select, value, label) {
  const item = element('option', label);
  item.value = value;
  select.append(item);
}

function updateArtifacts(selectedVideo = '', selectedCaptions = '') {
  const artifacts = jobs.find(({ id }) => id === jobPicker.value)?.artifacts ?? [];
  videoPicker.replaceChildren();
  captionsPicker.replaceChildren();
  option(videoPicker, '', 'Không chọn video');
  option(captionsPicker, '', 'Không chọn phụ đề');
  for (const artifact of artifacts) {
    if (videoName.test(artifact)) option(videoPicker, artifact, artifact);
    if (captionsName.test(artifact)) option(captionsPicker, artifact, artifact);
  }
  if (selectedVideo && !artifacts.includes(selectedVideo)) option(videoPicker, selectedVideo, selectedVideo);
  if (selectedCaptions && !artifacts.includes(selectedCaptions)) option(captionsPicker, selectedCaptions, selectedCaptions);
  videoPicker.value = selectedVideo;
  captionsPicker.value = selectedCaptions;
}

async function loadJobs(selected = jobPicker.value, video = videoPicker.value, captions = captionsPicker.value) {
  jobs = (await request('/api/jobs')).filter(({ artifacts }) => artifacts.some((name) => videoName.test(name) || captionsName.test(name)));
  jobPicker.replaceChildren();
  option(jobPicker, '', jobs.length ? 'Chọn một tác vụ' : 'Chưa có video hoặc phụ đề');
  for (const job of jobs) option(jobPicker, job.id, `${dateLabel.format(job.updated_ms)} · ${job.id.slice(0, 8)}`);
  if (selected && !jobs.some(({ id }) => id === selected)) option(jobPicker, selected, selected);
  jobPicker.value = selected;
  updateArtifacts(video, captions);
}

function syncFields() {
  const remote = sourceType.value === 'remote';
  const translated = mode.value === 'translate';
  byId('url-fields').hidden = !remote;
  byId('source-url').required = remote;
  byId('artifact-fields').hidden = remote;
  jobPicker.required = !remote;
  mode.options[0].disabled = !remote;
  if (!remote && mode.value === 'download') mode.value = 'captions';
  byId('language-fields').hidden = mode.value === 'download';
  byId('target-field').hidden = !translated;
  byId('target-language').required = translated;
}

function timeNode(ms) {
  const date = new Date(ms);
  const node = element('time', dateLabel.format(date));
  node.dateTime = date.toISOString();
  return node;
}

function action(label, name, disabled = false) {
  const node = element('button', label, `button-outline${name === 'delete' ? ' schedule-delete' : ''}`);
  node.type = 'button';
  node.dataset.action = name;
  node.disabled = disabled;
  return node;
}

function runRow(run) {
  const item = element('li');
  item.append(timeNode(run.started_ms), ` · ${run.manual ? 'Thủ công' : 'Theo lịch'} · `, element('span', runNames[run.state] || run.state, 'schedule-run-status'));
  if (run.error) item.append(element('div', run.error, 'schedule-hint'));
  if (run.job_id && run.state === 'done') {
    const artifacts = element('div');
    const button = element('button', 'Xem tệp kết quả', 'text-button');
    button.type = 'button';
    button.addEventListener('click', async () => {
      button.disabled = true;
      try {
        const job = await request(`/api/jobs/${encodeURIComponent(run.job_id)}`);
        const files = element('ul');
        for (const artifact of job.artifacts) {
          const url = new URL(artifact.url, window.location.origin);
          if (url.origin !== window.location.origin || !url.pathname.startsWith('/api/jobs/')) continue;
          const row = element('li');
          const link = element('a', artifact.name, 'schedule-history-link');
          link.href = url.pathname;
          row.append(link);
          files.append(row);
        }
        artifacts.replaceChildren(files);
      } catch (error) {
        notify(error.message, true);
        button.disabled = false;
      }
    });
    artifacts.append(button);
    item.append(artifacts);
  }
  return item;
}

function render() {
  const list = byId('schedule-list');
  const expanded = new Set([...list.querySelectorAll('article:has(details[open])')].map((node) => node.dataset.id));
  const focused = document.activeElement?.closest('article')?.dataset.id;
  const focusedAction = document.activeElement?.dataset.action;
  list.replaceChildren();
  byId('empty-schedules').hidden = schedules.length > 0;
  for (const schedule of schedules) {
    const { settings } = schedule;
    const running = schedule.history.some((entry) => entry.state === 'running');
    const card = element('article', null, 'card schedule-entry');
    card.dataset.id = schedule.id;
    const header = element('header');
    const heading = element('h3', settings.name);
    const state = element('span', running ? 'Đang xử lý' : schedule.paused ? 'Đã tạm dừng' : 'Đang bật', 'status-badge');
    if (running) state.dataset.tone = 'working';
    header.append(heading, state);
    card.append(header);
    const source = settings.input.type === 'remote' ? settings.input.url : [settings.input.video, settings.input.captions].filter(Boolean).join(' · ');
    card.append(element('p', `${modeNames[settings.mode]} · Mỗi ${settings.every_minutes} phút`, 'schedule-hint'), element('p', source, 'schedule-hint'));
    if (!schedule.paused) {
      const next = element('p', 'Lần tới ', 'schedule-hint');
      next.append(timeNode(schedule.next_run_ms));
      card.append(next);
    }
    const actions = element('div', null, 'schedule-actions');
    actions.append(action('Chạy ngay', 'run', running), action(schedule.paused ? 'Tiếp tục' : 'Tạm dừng', 'pause'), action('Sửa', 'edit', running), action('Xóa', 'delete', running));
    card.append(actions);
    const history = element('details');
    history.open = expanded.has(schedule.id);
    history.append(element('summary', 'Lịch sử chạy'));
    if (schedule.history.length) {
      const items = element('ul');
      for (const run of schedule.history) items.append(runRow(run));
      history.append(items);
    } else {
      history.append(element('p', 'Chưa có lượt chạy.', 'schedule-hint'));
    }
    card.append(history);
    list.append(card);
    if (focused === schedule.id && focusedAction) [...actions.children].find((child) => child.dataset.action === focusedAction)?.focus();
  }
}

async function refresh(showError = false) {
  if (loading) return;
  loading = true;
  try {
    const next = await request('/api/schedules');
    const payload = JSON.stringify(next);
    if (payload !== lastPayload) {
      lastPayload = payload;
      schedules = next;
      render();
    }
  } catch (error) {
    if (showError) notify(error.message, true);
  } finally {
    loading = false;
  }
}

function resetForm() {
  activeId = null;
  form.reset();
  updateArtifacts();
  syncFields();
  byId('composer-title').textContent = 'Tạo lịch chạy';
  byId('start-label').textContent = 'Lần đầu tiên';
  byId('time-hint').textContent = 'Giờ thiết bị. Để trống để bắt đầu sau một chu kỳ.';
  saving.textContent = 'Tạo lịch';
  byId('reset-schedule').hidden = true;
}

async function edit(schedule) {
  const { settings } = schedule;
  activeId = schedule.id;
  byId('schedule-name').value = settings.name;
  sourceType.value = settings.input.type;
  mode.value = settings.mode;
  byId('source-url').value = settings.input.url || '';
  byId('source-language').value = settings.source_language || '';
  byId('target-language').value = settings.target_language || '';
  byId('interval').value = settings.every_minutes;
  byId('first-time').value = '';
  syncFields();
  if (settings.input.type === 'artifact') await loadJobs(settings.input.job_id, settings.input.video || '', settings.input.captions || '');
  byId('composer-title').textContent = 'Sửa lịch chạy';
  byId('start-label').textContent = 'Đặt lại lần chạy tiếp theo';
  byId('time-hint').textContent = 'Giờ thiết bị. Để trống để dùng lịch hiện tại nếu chu kỳ giữ nguyên.';
  saving.textContent = 'Lưu thay đổi';
  byId('reset-schedule').hidden = false;
  byId('schedule-name').focus();
}

sourceType.addEventListener('change', () => {
  syncFields();
  if (sourceType.value === 'artifact') void loadJobs().catch((error) => notify(error.message, true));
});
mode.addEventListener('change', syncFields);
jobPicker.addEventListener('change', () => updateArtifacts());
byId('reset-schedule').addEventListener('click', resetForm);
byId('refresh-schedules').addEventListener('click', () => void refresh(true));

form.addEventListener('submit', async (event) => {
  event.preventDefault();
  if (mutating) return;
  const input = sourceType.value === 'remote'
    ? { type: 'remote', url: byId('source-url').value.trim() }
    : { type: 'artifact', job_id: jobPicker.value, video: videoPicker.value || null, captions: captionsPicker.value || null };
  if (input.type === 'artifact' && !input.video && !input.captions) {
    notify('Chọn video hoặc tệp phụ đề để tạo lịch.', true);
    return;
  }
  const start = byId('first-time').value;
  const data = {
    settings: {
      name: byId('schedule-name').value.trim(),
      every_minutes: Number(byId('interval').value),
      input,
      mode: mode.value,
      source_language: mode.value === 'download' ? null : byId('source-language').value.trim() || null,
      target_language: mode.value === 'translate' ? byId('target-language').value.trim() : null,
    },
    first_run_ms: start ? new Date(start).getTime() : null,
  };
  mutating = true;
  saving.disabled = true;
  try {
    const suffix = activeId ? `/${encodeURIComponent(activeId)}` : '';
    await request(`/api/schedules${suffix}`, activeId ? 'PUT' : 'POST', data);
    notify(activeId ? 'Đã cập nhật lịch.' : 'Đã tạo lịch.');
    resetForm();
    await refresh(true);
  } catch (error) {
    notify(error.message, true);
  } finally {
    mutating = false;
    saving.disabled = false;
  }
});

byId('schedule-list').addEventListener('click', async (event) => {
  const button = event.target.closest('button[data-action]');
  if (!button || mutating) return;
  const selected = schedules.find(({ id }) => id === button.closest('article').dataset.id);
  if (!selected) return;
  const actionName = button.dataset.action;
  const path = `/api/schedules/${encodeURIComponent(selected.id)}`;
  if (actionName === 'delete' && !window.confirm(`Xóa lịch “${selected.settings.name}”?`)) return;
  mutating = true;
  button.disabled = true;
  try {
    if (actionName === 'edit') await edit(selected);
    if (actionName === 'run') {
      await request(`${path}/run`, 'POST');
      notify('Đã bắt đầu lượt chạy.');
    }
    if (actionName === 'pause') {
      await request(`${path}/pause`, 'POST', { paused: !selected.paused });
      notify(selected.paused ? 'Đã bật lịch.' : 'Đã tạm dừng lịch.');
    }
    if (actionName === 'delete') {
      await request(path, 'DELETE');
      if (activeId === selected.id) resetForm();
      notify('Đã xóa lịch.');
    }
    await refresh(true);
  } catch (error) {
    notify(error.message, true);
  } finally {
    mutating = false;
    button.disabled = false;
  }
});

syncFields();
void refresh(true);
window.setInterval(() => { if (!document.hidden && !mutating) void refresh(); }, 3000);
