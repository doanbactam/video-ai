'use strict';

const element = (id) => document.getElementById(id);
const printButton = element('print-document');
if (printButton) printButton.addEventListener('click', () => window.print());
if (element('studio-main')) initWorkspace();

function initWorkspace() {
  const base = '/api/workspace';
  const output = element('writing-output');
  const projectList = element('project-list');
  const documentList = element('document-list');
  const status = element('notice');
  const stage = element('writing-stage');
  const template = element('writing-template');
  const generateButton = element('generate-button');
  const saveButton = element('save-writing');
  const cancelButton = element('cancel-writing');
  const kindNames = { article: 'Bài viết', post: 'Bài đăng', script: 'Kịch bản video ngắn', assistant: 'Hội thoại trợ lý' };
  const labels = { topics: 'Gợi ý chủ đề', outline: 'Lập dàn ý', draft: 'Viết bản nháp', revise: 'Chỉnh phiên bản đã chọn' };
  let templates = [];
  let projects = [];
  let documents = [];
  let projectId = '';
  let documentId = '';
  let versionId = '';
  let priorText = '';
  let runId = '';
  let selection = 0;
  let versionSelection = 0;
  let requestPending = false;

  function announce(message, error = false) {
    status.textContent = message;
    status.hidden = !message;
    status.dataset.error = String(error);
  }

  function storageGet(key) {
    try { return localStorage.getItem(`opencreator-writing:${key}`); } catch { return null; }
  }

  function storageSet(key, value) {
    try {
      if (value) localStorage.setItem(`opencreator-writing:${key}`, value);
      else localStorage.removeItem(`opencreator-writing:${key}`);
    } catch { /* Session remains usable when browser storage is unavailable. */ }
  }

  async function request(path, options = {}) {
    const response = await fetch(path, { cache: 'no-store', ...options });
    const result = await response.json().catch(() => null);
    if (!response.ok) throw new Error(result?.error || `Máy chủ trả HTTP ${response.status}.`);
    return result;
  }

  function post(path, payload) {
    return request(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(payload) });
  }

  function documentPath() {
    return `${base}/projects/${projectId}/documents/${documentId}`;
  }

  function options(select, values, empty) {
    select.replaceChildren();
    if (!values.length) select.append(new Option(empty, ''));
    for (const [value, label] of values) select.append(new Option(label, value));
  }

  function setBusy() {
    const busy = Boolean(runId) || requestPending;
    generateButton.disabled = busy;
    saveButton.disabled = busy || !output.value.trim() || output.value === priorText;
    cancelButton.hidden = !runId;
    output.readOnly = busy;
    element('copy-writing').disabled = !output.value.trim();
    element('version-list').querySelectorAll('button').forEach((button) => { button.disabled = busy; });
  }

  function setExports() {
    const exports = [
      [element('export-markdown'), 'md'],
      [element('export-html'), 'html'],
      [element('export-print'), 'print'],
    ];
    const canExport = Boolean(versionId) && priorText === output.value;
    for (const [link, format] of exports) {
      link.hidden = !canExport;
      if (canExport) link.href = `${documentPath()}/versions/${versionId}/export/${format}`;
      else link.removeAttribute('href');
    }
  }

  async function loadProjects(preferred = storageGet('project')) {
    projects = await request(`${base}/projects`);
    options(projectList, projects.map(({ id, title }) => [id, title]), 'Chưa có dự án');
    projectList.value = projects.find(({ id }) => id === preferred)?.id || projects[0]?.id || '';
    await selectProject(projectList.value);
  }

  async function selectProject(id) {
    const current = ++selection;
    projectId = id;
    storageSet('project', id);
    element('document-details').hidden = !id;
    const result = id ? await request(`${base}/projects/${id}/documents`) : [];
    if (current !== selection) return;
    documents = result;
    options(documentList, documents.map(({ id: value, title }) => [value, title]), 'Chưa có tài liệu');
    documentList.disabled = !documents.length;
    const preferred = storageGet(`document:${id}`);
    documentList.value = documents.find(({ id: value }) => value === preferred)?.id || documents[0]?.id || '';
    await selectDocument(documentList.value);
  }

  async function selectDocument(id) {
    const current = ++selection;
    documentId = id;
    storageSet(`document:${projectId}`, id);
    runId = '';
    requestPending = false;
    versionId = '';
    priorText = '';
    output.value = '';
    element('writing-prompt').value = '';
    element('writing-source').value = '';
    element('version-name').textContent = '';
    element('version-list').replaceChildren();
    setExports();
    announce('');
    const documentInfo = documents.find((item) => item.id === id);
    const available = Boolean(documentInfo);
    element('writing-fields').hidden = !available;
    element('writing-output-pane').hidden = !available;
    element('history-section').hidden = !available;
    element('writing-empty').hidden = available;
    element('writing-start').textContent = projectId ? 'Tạo tài liệu' : 'Tạo dự án';
    if (!available) {
      const title = element('writing-empty').querySelector('h2');
      const message = element('writing-empty').querySelector('p');
      title.textContent = projectId ? 'Tạo tài liệu trong dự án' : 'Bắt đầu từ một dự án';
      message.textContent = projectId ? 'Chọn loại nội dung cần viết.' : 'Tạo dự án và tài liệu để mở bàn soạn thảo.';
      return;
    }
    const { title, kind } = documentInfo;
    element('active-document').textContent = title;
    element('active-kind').textContent = kindNames[kind];
    options(template, templates.filter((item) => item.kind === kind).map((item) => [item.id, item.name]), 'Mặc định');
    const stages = kind === 'article' ? ['draft', 'topics', 'outline', 'revise'] : ['draft', 'revise'];
    options(stage, stages.map((value) => [value, kind === 'assistant' && value === 'draft' ? 'Phản hồi' : labels[value]]), 'Mặc định');
    const path = documentPath();
    await loadVersions(current, path, storageGet(`version:${id}`));
    if (current !== selection) return;
    const pending = storageGet(`run:${path}`);
    if (pending) {
      runId = pending;
      followRun(current, path, pending).catch(report);
    }
    setBusy();
  }

  async function loadVersions(current, path, preferred) {
    const versions = await request(`${path}/versions`);
    if (current !== selection) return;
    const list = element('version-list');
    list.replaceChildren();
    element('no-versions').hidden = versions.length > 0;
    for (const version of versions) {
      const item = document.createElement('li');
      const button = document.createElement('button');
      button.type = 'button';
      button.dataset.version = version.id;
      button.textContent = version.title;
      const date = new Date(version.created_ms);
      const time = document.createElement('time');
      time.dateTime = date.toISOString();
      time.textContent = date.toLocaleString('vi-VN');
      button.append(time);
      button.addEventListener('click', () => showVersion(current, path, version.id).catch(report));
      item.append(button);
      list.append(item);
    }
    const chosen = versions.find(({ id }) => id === preferred)?.id || versions[0]?.id;
    if (chosen) await showVersion(current, path, chosen);
  }

  async function showVersion(current, path, id) {
    const selected = ++versionSelection;
    const version = await request(`${path}/versions/${id}`);
    if (current !== selection || selected !== versionSelection) return;
    versionId = version.id;
    storageSet(`version:${documentId}`, versionId);
    priorText = version.text;
    output.value = version.text;
    element('version-name').textContent = version.title;
    element('version-list').querySelectorAll('button').forEach((button) => {
      button.setAttribute('aria-current', String(button.dataset.version === versionId));
    });
    if (version.input) {
      element('writing-source').value = version.input.source;
      for (const name of ['language', 'audience', 'platform', 'tone', 'length']) {
        element(`writing-${name}`).value = version.input[name] || '';
      }
      if (version.input.template) template.value = version.input.template;
    }
    setExports();
    setBusy();
  }

  async function followRun(current, path, id) {
    announce('Đang tạo nội dung…');
    let retries = 0;
    while (current === selection && runId === id) {
      let view;
      try {
        view = await request(`${path}/runs/${id}`);
        retries = 0;
      } catch (error) {
        if (++retries < 3) {
          await new Promise((resolve) => window.setTimeout(resolve, 750));
          continue;
        }
        if (current === selection) {
          runId = '';
          setBusy();
        }
        throw error;
      }
      if (current !== selection) return;
      if (view.status !== 'generating') {
        storageSet(`run:${path}`, null);
        runId = '';
        if (view.status === 'saved') {
          await loadVersions(current, path, id);
          if (current === selection) announce('Đã lưu phiên bản mới.');
        } else if (view.status === 'cancelled') {
          announce('Đã hủy tác vụ.');
        } else {
          announce(view.error || 'Không thể hoàn thành tác vụ.', true);
        }
        setBusy();
        return;
      }
      if (view.text && output.value !== view.text) {
        output.value = view.text;
        output.scrollTop = output.scrollHeight;
        setExports();
        setBusy();
      }
      await new Promise((resolve) => window.setTimeout(resolve, 330));
    }
  }

  function report(error) { announce(error.message || 'Có lỗi khi truy cập máy chủ.', true); }

  element('writing-start').addEventListener('click', () => {
    element(projectId ? 'document-details' : 'project-details').open = true;
    element(projectId ? 'document-title' : 'project-title').focus();
  });
  projectList.addEventListener('change', () => selectProject(projectList.value).catch(report));
  documentList.addEventListener('change', () => selectDocument(documentList.value).catch(report));
  output.addEventListener('input', () => { setBusy(); setExports(); });

  element('new-project').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = event.currentTarget;
    const button = form.querySelector('button');
    button.disabled = true;
    try {
      const project = await post(`${base}/projects`, {
        title: element('project-title').value,
        notes: element('project-notes').value,
      });
      form.reset();
      element('project-details').open = false;
      await loadProjects(project.id);
      element('document-details').open = true;
      element('document-title').focus();
    } catch (error) { report(error); }
    finally { button.disabled = false; }
  });

  element('new-document').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = event.currentTarget;
    const project = projectId;
    const button = form.querySelector('button');
    button.disabled = true;
    try {
      const newDocument = await post(`${base}/projects/${project}/documents`, {
        title: element('document-title').value,
        kind: element('document-kind').value,
      });
      if (project !== projectId) return;
      form.reset();
      element('document-details').open = false;
      storageSet(`document:${project}`, newDocument.id);
      await selectProject(project);
      element('writing-prompt').focus();
    } catch (error) { report(error); }
    finally { button.disabled = false; }
  });

  element('generate-writing').addEventListener('submit', async (event) => {
    event.preventDefault();
    if (requestPending || runId) return;
    const path = documentPath();
    const current = selection;
    const payload = {
      prompt: element('writing-prompt').value, source: element('writing-source').value,
      stage: stage.value, template: template.value, parent: versionId || null,
    };
    for (const name of ['language', 'audience', 'platform', 'tone', 'length']) {
      payload[name] = element(`writing-${name}`).value;
    }
    requestPending = true;
    setBusy();
    try {
      const run = await post(`${path}/runs`, payload);
      storageSet(`run:${path}`, run.id);
      if (current !== selection) return;
      runId = run.id;
      setBusy();
      await followRun(current, path, run.id);
    } catch (error) { report(error); }
    finally {
      if (current === selection) {
        requestPending = false;
        setBusy();
      }
    }
  });

  cancelButton.addEventListener('click', async () => {
    if (!runId) return;
    cancelButton.disabled = true;
    try { await request(`${documentPath()}/runs/${runId}`, { method: 'DELETE' }); }
    catch (error) { report(error); }
    finally { cancelButton.disabled = false; }
  });

  saveButton.addEventListener('click', async () => {
    const current = selection;
    const path = documentPath();
    requestPending = true;
    setBusy();
    try {
      const version = await post(`${path}/versions`, { parent: versionId || null, text: output.value });
      if (current !== selection) return;
      await loadVersions(current, path, version.id);
      announce('Đã lưu phiên bản chỉnh sửa.');
    } catch (error) { report(error); }
    finally {
      if (current === selection) {
        requestPending = false;
        setBusy();
      }
    }
  });

  element('copy-writing').addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText(output.value);
      announce('Đã sao chép nội dung.');
    } catch {
      output.select();
      announce('Nội dung đã được chọn để sao chép.');
    }
  });

  element('import-source').addEventListener('change', async (event) => {
    const input = event.currentTarget;
    const file = input.files[0];
    if (!file) return;
    const current = selection;
    const data = new FormData();
    data.append('file', file);
    element('import-source').disabled = true;
    try {
      announce('Đang đọc tư liệu…');
      const imported = await request(`${base}/import`, { method: 'POST', body: data });
      if (current !== selection) return;
      appendSource(imported.text);
      announce(`Đã thêm tư liệu từ ${file.name}.`);
    } catch (error) { report(error); }
    finally {
      input.disabled = false;
      input.value = '';
    }
  });

  function appendSource(text) {
    const source = element('writing-source');
    source.value = [source.value.trim(), text].filter(Boolean).join('\n\n');
  }

  element('import-video').addEventListener('click', async (event) => {
    const input = element('import-video-url');
    const button = event.currentTarget;
    if (!input.value.trim()) { input.focus(); return; }
    const current = selection;
    button.disabled = true;
    try {
      announce('Đang đọc phụ đề video…');
      const imported = await post(`${base}/import/video`, { url: input.value });
      if (current !== selection) return;
      appendSource(imported.text);
      input.value = '';
      announce('Đã thêm phụ đề video vào tư liệu.');
    } catch (error) { report(error); }
    finally { button.disabled = false; }
  });

  async function initialize() {
    templates = await request(`${base}/templates`);
    await loadProjects();
  }
  initialize().catch(report);
}
