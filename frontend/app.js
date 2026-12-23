/* YouTube Studio frontend — plain JS, no build step. */
(function () {
  'use strict';

  // ---------------- token & API ----------------
  let TOKEN = '';
  (function initToken() {
    const params = new URLSearchParams(location.search);
    const fromQuery = params.get('token');
    if (fromQuery) {
      localStorage.setItem('studio_token', fromQuery);
      params.delete('token');
      const q = params.toString();
      history.replaceState(null, '', location.pathname + (q ? '?' + q : '') + location.hash);
    }
    TOKEN = localStorage.getItem('studio_token') || '';
  })();

  const state = {
    view: 'dashboard',
    jobId: null,
    job: null,
    jobFingerprint: null,
    selectedStage: null,
    pollTimer: null,
    pollFn: null,
    busy: false,
    settings: null,
    personas: null,
    viewPane: null,
    settingsAnchor: null,
  };

  function mediaUrl(path) {
    const sep = path.includes('?') ? '&' : '?';
    return path + sep + 'token=' + encodeURIComponent(TOKEN);
  }

  async function api(path, opts) {
    opts = opts || {};
    const headers = Object.assign({ 'Accept': 'application/json' }, opts.headers || {});
    if (TOKEN) headers['Authorization'] = 'Bearer ' + TOKEN;
    if (opts.body && !(opts.body instanceof FormData)) headers['Content-Type'] = 'application/json';
    let resp;
    try {
      resp = await fetch(path, { method: opts.method || 'GET', headers, body: opts.body });
    } catch (e) {
      throw { code: 'network_error', message: 'Cannot reach studio-daemon. Is it running?', guidance: 'Start it with `studio-daemon serve` or launch the desktop app.', retryable: true };
    }
    const text = await resp.text();
    let data = null;
    try { data = text ? JSON.parse(text) : null; } catch (e) { data = { raw: text }; }
    if (!resp.ok) {
      const err = (data && data.error) || { code: 'http_' + resp.status, message: (text || '').slice(0, 300) };
      throw err;
    }
    return data;
  }

  function h(s) {
    return String(s == null ? '' : s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');
  }
  function el(id) {
    // View renderers write into a detached pane before it is mounted, so always search the
    // current pane first (connected or not), then fall back to the document (nav/modal/toasts).
    const pane = state.viewPane;
    if (pane) {
      const found = pane.querySelector('#' + id);
      if (found) return found;
    }
    return document.getElementById(id);
  }
  function all(selector) {
    const pane = state.viewPane;
    if (pane) return Array.from(pane.querySelectorAll(selector));
    return Array.from(document.querySelectorAll(selector));
  }
  function fmtTime(iso) {
    if (!iso) return '—';
    const d = new Date(iso);
    if (isNaN(d.getTime())) return iso;
    const now = Date.now();
    const diff = Math.round((now - d.getTime()) / 1000);
    if (diff >= 0 && diff < 60) return diff + 's ago';
    if (diff >= 0 && diff < 3600) return Math.floor(diff / 60) + 'm ago';
    if (diff >= 0 && diff < 86400) return Math.floor(diff / 3600) + 'h ago';
    return d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' }) + ' ' + d.toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
  }
  function fmtBytes(n) {
    n = Number(n || 0);
    if (n < 1024) return n + ' B';
    if (n < 1048576) return (n / 1024).toFixed(1) + ' KB';
    if (n < 1073741824) return (n / 1048576).toFixed(1) + ' MB';
    return (n / 1073741824).toFixed(2) + ' GB';
  }
  function fmtDur(ms) {
    if (ms == null) return '—';
    if (ms < 1000) return ms + ' ms';
    if (ms < 60000) return (ms / 1000).toFixed(1) + ' s';
    return Math.floor(ms / 60000) + 'm ' + Math.round((ms % 60000) / 1000) + 's';
  }
  function shortId(id) { return (id || '').split('_').pop().slice(0, 8); }
  function statusLabel(s) { return String(s || '').replace(/_/g, ' '); }
  function chip(status, text) { return '<span class="chip ' + h(status) + '">' + h(text || statusLabel(status)) + '</span>'; }

  // ---------------- toast & modal ----------------
  function toast(msg, kind) {
    const root = el('toast-root');
    const div = document.createElement('div');
    div.className = 'toast ' + (kind || '');
    div.textContent = msg;
    root.appendChild(div);
    setTimeout(() => { div.style.opacity = '0'; div.style.transition = 'opacity .3s'; setTimeout(() => div.remove(), 320); }, kind === 'error' ? 6500 : 3800);
  }
  function toastErr(e) {
    let msg = e && e.message ? e.message : String(e);
    if (e && e.code) msg = '[' + e.code + '] ' + msg;
    if (e && e.guidance) msg += ' — ' + e.guidance;
    toast(msg, 'error');
  }
  let modalPrevFocus = null;
  let modalKeyHandler = null;
  function openModal(html, wide) {
    const root = document.getElementById('modal-root');
    modalPrevFocus = document.activeElement;
    root.innerHTML = '<div class="modal-backdrop" id="modal-backdrop"><div class="modal ' + (wide ? 'wide' : '') + '" role="dialog" aria-modal="true" tabindex="-1">' + html + '</div></div>';
    const bd = document.getElementById('modal-backdrop');
    const modal = bd.querySelector('.modal');
    bd.addEventListener('mousedown', (ev) => { if (ev.target === bd) closeModal(); });
    const focusables = () => Array.from(modal.querySelectorAll('a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])')).filter(n => n.getClientRects().length > 0);
    const first = focusables()[0];
    (first || modal).focus();
    modalKeyHandler = (ev) => {
      if (ev.key === 'Escape') { ev.preventDefault(); closeModal(); return; }
      if (ev.key !== 'Tab') return;
      const list = focusables();
      if (!list.length) { ev.preventDefault(); modal.focus(); return; }
      const firstEl = list[0];
      const lastEl = list[list.length - 1];
      const active = document.activeElement;
      if (ev.shiftKey) {
        if (active === firstEl || !modal.contains(active)) { ev.preventDefault(); lastEl.focus(); }
      } else if (active === lastEl || !modal.contains(active)) {
        ev.preventDefault(); firstEl.focus();
      }
    };
    document.addEventListener('keydown', modalKeyHandler, true);
  }
  function closeModal() {
    if (modalKeyHandler) { document.removeEventListener('keydown', modalKeyHandler, true); modalKeyHandler = null; }
    const root = document.getElementById('modal-root');
    if (root) root.innerHTML = '';
    const prev = modalPrevFocus;
    modalPrevFocus = null;
    if (prev && document.contains(prev) && typeof prev.focus === 'function') { try { prev.focus(); } catch (e) {} }
  }
  window.closeModal = closeModal;

  // ---------------- navigation ----------------
  const TITLES = {
    dashboard: ['Dashboard', 'Studio overview, active productions and items waiting on you'],
    job: ['Production Workspace', '24-stage checkpointed pipeline with reviews and artifacts'],
    activity: ['Activity', 'Audit trail of workflow events, approvals and delivery'],
    assets: ['Asset Library', 'Managed storage with provenance, checksums and license tracking'],
    personas: ['Voice Personas', 'Pinned Qwen3-TTS voice profiles with approval, model revision and sample preview'],
    scheduler: ['Scheduler', 'Persisted cron/interval schedules with missed-run recovery'],
    settings: ['Settings', 'Engine, integrations, voice and approval policy configuration'],
    diagnostics: ['Diagnostics', 'Dependency checks, paths, resources and connection tests'],
  };

  function setHeader(view) {
    const t = TITLES[view] || TITLES.dashboard;
    el('view-title').textContent = t[0];
    el('view-sub').textContent = t[1];
    document.querySelectorAll('#nav a').forEach(a => a.classList.toggle('active', a.dataset.nav === view));
  }

  function route() {
    const hash = location.hash.replace(/^#\/?/, '');
    const parts = hash.split('/').filter(Boolean);
    let view = parts[0] || 'dashboard';
    if (view === 'configuration') view = 'settings';
    if (view === 'tools') view = 'diagnostics';
    state.settingsAnchor = null;
    if (view === 'job' && parts[1]) {
      if (state.jobId !== parts[1]) {
        state.job = null;
        state.selectedStage = null;
        state.jobFingerprint = null;
      }
      state.view = 'job';
      state.jobId = parts[1];
    } else if (TITLES[view]) {
      state.view = view;
      if (view === 'settings' && parts[1]) state.settingsAnchor = decodeURIComponent(parts[1]);
    } else {
      state.view = 'dashboard';
    }
    stopPolling();
    setHeader(state.view);
    render();
  }

  function stopPolling() {
    if (state.pollTimer) { clearInterval(state.pollTimer); state.pollTimer = null; }
    state.pollFn = null;
  }
  function startPolling(fn, ms) {
    stopPolling();
    state.pollFn = fn;
    state.pollTimer = setInterval(() => { if (!document.hidden) fn(); }, ms || 3000);
  }

  async function refresh() {
    if (state.view === 'job' && state.pollFn) { await state.pollFn(); return; }
    await render();
  }

  async function render() {
    const host = document.getElementById('view');
    const seq = state.renderSeq = (state.renderSeq || 0) + 1;
    const isCurrent = () => seq === state.renderSeq;
    // Each render owns a detached pane until it completes. A stale async renderer writes only to
    // its discarded pane and can never overwrite the currently displayed view or bind to its DOM.
    const pane = document.createElement('div');
    pane.className = 'view-pane';
    state.viewPane = pane;
    try {
      if (state.view === 'dashboard') await renderDashboard(pane);
      else if (state.view === 'job') await renderJob(pane);
      else if (state.view === 'activity') await renderActivity(pane);
      else if (state.view === 'assets') await renderAssets(pane);
      else if (state.view === 'personas') await renderPersonas(pane);
      else if (state.view === 'scheduler') await renderScheduler(pane);
      else if (state.view === 'settings') await renderSettings(pane);
      else if (state.view === 'diagnostics') await renderDiagnostics(pane);
      if (!isCurrent()) return;
      host.replaceChildren(pane);
      // Scroll settings deep links only after the pane is mounted (scrollIntoView is a no-op on
      // detached nodes).
      if (state.view === 'settings' && state.settingsAnchor) {
        const target = pane.querySelector('#set-' + state.settingsAnchor.replace(/[^a-zA-Z0-9_-]/g, ''));
        if (target) requestAnimationFrame(() => { try { target.scrollIntoView({ behavior: 'smooth', block: 'start' }); } catch (e) { target.scrollIntoView(); } });
      }
    } catch (e) {
      if (!isCurrent()) return;
      pane.innerHTML = (e && e.code === 'unauthorized')
        ? '<div class="banner bad"><strong>Not authenticated.</strong> Open the studio using the tokenized URL from the desktop app or <span class="mono">studio-daemon open</span>.</div>'
        : '<div class="banner bad"><strong>Could not load this view.</strong><br>' + h(e && e.message ? e.message : e) + '</div>';
      host.replaceChildren(pane);
    }
  }

  // ---------------- dashboard ----------------
  async function renderDashboard(view) {
    const data = await api('/api/overview');
    const res = data.resources || {};
    const counts = data.jobs.by_status || {};
    const gpu = res.gpu;
    const resHtml = [
      res.cpu_load_1m != null ? 'CPU load ' + Number(res.cpu_load_1m).toFixed(2) : null,
      res.memory_available_mb != null ? 'RAM free ' + (res.memory_available_mb / 1024).toFixed(1) + ' / ' + (res.memory_total_mb / 1024).toFixed(1) + ' GB' : null,
      res.disk_free_gb != null ? 'Disk free ' + Number(res.disk_free_gb).toFixed(1) + ' / ' + Number(res.disk_total_gb).toFixed(1) + ' GB' : null,
      gpu && gpu.name ? 'GPU ' + gpu.name + (gpu.vram_used_mb != null ? ' · ' + Math.round(gpu.vram_used_mb) + '/' + Math.round(gpu.vram_total_mb || 0) + ' MB VRAM' : '') + (gpu.utilization_pct != null ? ' · ' + gpu.utilization_pct + '%' : '') : null,
    ].filter(Boolean).join('  ·  ');

    const attention = (data.awaiting_attention || []).map(j => {
      const cls = j.status === 'failed' ? 'failed' : 'waiting';
      const action = j.status === 'failed' ? 'Review failure' : (j.status === 'waiting_manual' ? 'Open manual edit' : 'Review now');
      return '<div class="attention-item ' + cls + '">' +
        '<div><div style="font-weight:650">' + h(j.title) + '</div>' +
        '<div class="muted tiny" style="margin-top:3px">' + h(shortId(j.id)) + ' · ' + h(statusLabel(j.status)) + ' · ' + h(statusLabel(j.current_stage || '')) + (j.error_message ? ' · ' + h(j.error_message.slice(0, 90)) : '') + '</div></div>' +
        '<a class="btn small" href="#/job/' + h(j.id) + '">' + action + '</a></div>';
    }).join('') || '<div class="empty"><strong>Nothing needs your attention</strong>Active jobs run on their own; you will be notified when a review or failure needs a decision.</div>';

    let jobsHtml;
    if (!data.awaiting_attention) jobsHtml = '';
    // Fetch job list for cards
    const jobsData = await api('/api/jobs');
    const jobs = jobsData.jobs || [];
    const activeJobs = jobs.filter(j => ['running', 'waiting_approval', 'waiting_manual', 'paused', 'failed'].includes(j.status));
    const doneJobs = jobs.filter(j => ['completed', 'cancelled'].includes(j.status));
    const jobCard = (j) => '<a class="job-card" href="#/job/' + h(j.id) + '">' +
      '<div class="job-card-top"><div><div class="job-title">' + h(j.title) + '</div>' +
      '<div class="job-meta"><span>' + h(j.short_id) + '</span><span>' + h(j.approval_profile) + '</span><span>' + (j.engine_mode === 'simulated' ? '<span class="chip test-run">test run</span>' : '<span>' + h(j.engine_mode) + '</span>') + '</span>' + (j.engine_mode === 'live' ? '<span title="OpenCode model pinned at job creation">' + h(j.model ? 'AI ' + j.model : 'AI model unset') + '</span>' : '') + '<span>' + h(j.resolution) + '</span>' + (j.sensitive ? '<span>sensitive → strict</span>' : '') + '</div></div>' +
      chip(j.status) + '</div>' +
      '<div class="progress"><span style="width:' + Math.round((j.progress || 0) * 100) + '%"></span></div>' +
      '<div class="job-card-foot"><span>' + h(j.stages_done) + '/' + h(j.stages_total) + ' stages · ' + h(statusLabel(j.waiting_stage || j.current_stage || 'done')) + '</span><span>' + h(fmtTime(j.updated_at)) + '</span></div></a>';

    view.innerHTML =
      '<div class="grid cols-4">' +
        '<div class="stat-card"><div class="stat-label">Active productions</div><div class="stat-value">' + (data.jobs.active || 0) + '</div><div class="stat-sub">' + (counts.running || 0) + ' running · ' + (counts.paused || 0) + ' paused</div></div>' +
        '<div class="stat-card"><div class="stat-label">Awaiting you</div><div class="stat-value" style="color:var(--amber)">' + (data.awaiting_attention || []).length + '</div><div class="stat-sub">' + (counts.waiting_approval || 0) + ' approvals · ' + (counts.waiting_manual || 0) + ' manual · ' + (counts.failed || 0) + ' failed</div></div>' +
        '<div class="stat-card"><div class="stat-label">Asset library</div><div class="stat-value">' + data.assets.count + '</div><div class="stat-sub">' + fmtBytes(data.assets.total_bytes) + ' managed</div></div>' +
        '<div class="stat-card"><div class="stat-label">Automation</div><div class="stat-value">' + data.schedules.enabled + '<span style="font-size:16px;color:var(--ink-faint)"> / ' + data.schedules.count + '</span></div><div class="stat-sub">' + data.personas.count + ' voice personas · ' + data.dependencies_ok + '/' + data.dependencies_total + ' deps ok</div></div>' +
      '</div>' +
      '<div class="banner" style="margin-top:16px;display:flex;justify-content:space-between;gap:12px;flex-wrap:wrap"><span><strong>System</strong> &nbsp;' + h(resHtml || 'Resource data unavailable') + '</span><span class="muted tiny">daemon v' + h(data.daemon.version) + ' · port ' + h(data.daemon.port) + ' · default engine ' + h(data.engine_mode_default) + '</span></div>' +
      '<div class="section"><div class="section-head"><div><div class="section-title">Needs attention</div><div class="section-sub">Approvals, manual edits and failures</div></div></div>' + attention + '</div>' +
      '<div class="section"><div class="section-head"><div><div class="section-title">Active productions</div><div class="section-sub">' + activeJobs.length + ' in flight</div></div><button class="btn small" onclick="openNewJob()">＋ New Production</button></div>' +
        '<div class="grid cols-2">' + (activeJobs.map(jobCard).join('') || '<div class="empty"><strong>No active productions</strong>Create one to start the 24-stage pipeline.</div>') + '</div></div>' +
      (doneJobs.length ? '<div class="section"><div class="section-head"><div><div class="section-title">Finished</div><div class="section-sub">Completed or cancelled jobs</div></div></div><div class="grid cols-2">' + doneJobs.slice(0, 8).map(jobCard).join('') + '</div></div>' : '') +
      '<div class="section"><div class="section-head"><div><div class="section-title">Recent activity</div><div class="section-sub">Latest studio events</div></div><a class="btn small ghost" href="#/activity">View all →</a></div>' +
        '<div class="card">' + renderActivityRows((data.recent_activity || []).slice(0, 12)) + '</div></div>';
  }

  function renderActivityRows(items) {
    if (!items.length) return '<div class="empty">No activity recorded yet.</div>';
    return items.map(a => '<div class="activity-row"><span class="activity-dot ' + h(a.level) + '"></span><div class="activity-main"><div class="activity-msg">' + h(a.message) + '</div>' +
      '<div class="activity-meta">' + (a.job_id ? '<a class="link" href="#/job/' + h(a.job_id) + '">' + h(shortId(a.job_id)) + '</a>' : '') + '<span>' + h(a.event) + '</span>' + (a.stage_id ? '<span>' + h(a.stage_id) + '</span>' : '') + '</div></div>' +
      '<div class="activity-time">' + h(fmtTime(a.created_at)) + '</div></div>').join('');
  }

  // ---------------- new job modal ----------------
  window.openNewJob = async function () {
    let personas = [], settings = {};
    try {
      const p = await api('/api/personas');
      personas = p.personas || [];
      const s = await api('/api/settings');
      settings = s.settings || {};
    } catch (e) { toastErr(e); return; }
    const defaultProfile = settings['approval.default_profile'] || 'balanced';
    const defaultMode = settings['engine.mode'] || 'live';
    const studioModel = (settings['opencode.model'] || '').trim();
    const allowedModels = parseModelList(settings['opencode.allowed_models'] || '');
    const modelAllowed = !!studioModel && (allowedModels.length === 0 || allowedModels.includes(studioModel));
    const modelNoteHtml = (mode) => {
      if (modelAllowed) return 'Live AI stages use <span class="mono">' + h(studioModel) + '</span>' + (mode === 'simulated' ? ' (not called in simulated mode).' : '.') + ' <a class="link" href="#/settings" onclick="closeModal()">Change in Settings →</a>';
      return '<strong>No allowed OpenCode model is selected.</strong> Live productions cannot start until you choose one in <a class="link" href="#/settings" onclick="closeModal()">Settings → OpenCode</a>.' + (studioModel ? ' Current model <span class="mono">' + h(studioModel) + '</span> is not in the allowlist.' : '');
    };
    const personaOptions = personas.map(p => '<option value="' + h(p.id) + '"' + (p.is_default ? ' selected' : '') + '>' + h(p.name) + ' · ' + h(p.language) + (p.is_default ? ' (default)' : '') + '</option>').join('');
    openModal(
      '<h3>New Production</h3><div class="sub">Creates a job and starts the deterministic 24-stage pipeline. Final publishing always requires your explicit approval.</div>' +
      '<div class="form-grid">' +
        '<div class="field span-2"><label>Topic</label><input class="input" id="nj-topic" placeholder="e.g. Why the ocean floor is still mostly unmapped" maxlength="300" /></div>' +
        '<div class="field span-2"><label>Description / angle</label><textarea class="input" id="nj-desc" placeholder="Optional extra direction for research and script"></textarea></div>' +
        '<div class="field"><label>Approval profile</label><select class="input" id="nj-profile">' +
          ['balanced', 'strict', 'autonomous'].map(p => '<option value="' + p + '"' + (p === defaultProfile ? ' selected' : '') + '>' + p + (p === 'balanced' ? ' — key reviews human' : p === 'strict' ? ' — every review human' : ' — routine reviews auto') + '</option>').join('') + '</select><div class="hint">Sensitive topics are automatically escalated to Strict.</div></div>' +
        '<div class="field"><label>Engine mode</label><select class="input" id="nj-mode">' +
          '<option value="live"' + (defaultMode === 'live' ? ' selected' : '') + '>live — OpenCode, Qwen3-TTS, Hyperframes</option><option value="simulated"' + (defaultMode === 'simulated' ? ' selected' : '') + '>simulated — deterministic local test pipeline</option></select><div class="hint">Simulated runs are isolated test runs (separate artifacts/projects under test-runs) and never contact AI/YouTube.</div></div>' +
        '<div class="field span-2"><label>OpenCode studio model</label><div class="banner ' + (modelAllowed ? 'ok' : 'warn') + '" id="nj-model-note" style="padding:9px 12px">' + modelNoteHtml(defaultMode) + '</div></div>' +
        '<div class="field"><label>Voice persona</label><select class="input" id="nj-persona">' + (personaOptions || '<option value="">(no personas)</option>') + '</select></div>' +
        '<div class="field"><label>Resolution</label><select class="input" id="nj-res"><option value="landscape">landscape — 1920×1080</option><option value="portrait">portrait — 1080×1920</option><option value="square">square — 1080×1080</option></select></div>' +
        '<div class="field"><label>Categories</label><input class="input" id="nj-cats" placeholder="science, technology" /></div>' +
        '<div class="field"><label>Source URLs (one per line)</label><textarea class="input" id="nj-sources" placeholder="https://…"></textarea><div class="hint">Research claims can only be confirmed when they cite one of these fetched sources.</div></div>' +
        '<div class="field span-2"><label>Asset URLs (one per line) — optional</label><textarea class="input" id="nj-assets" placeholder="https://… (direct image/video/audio URLs or webpages containing media)"></textarea><div class="hint">Leave empty and the studio will automatically discover openly licensed assets after script approval. Explicit URLs are inspected (webpages are scanned for media) and downloaded with creator/license attribution. Downloads larger than the configured threshold need explicit confirmation in the Asset Library.</div></div>' +
        '<div class="field span-2"><label class="checkbox-row"><input type="checkbox" id="nj-sensitive" /> Mark as sensitive (forces Strict approvals on every review)</label></div>' +
      '</div>' +
      '<div class="modal-foot"><button class="btn ghost" onclick="closeModal()">Cancel</button><button class="btn primary" id="nj-submit">Create &amp; Start</button></div>'
    );
    el('nj-mode').addEventListener('change', () => {
      const note = el('nj-model-note');
      note.className = 'banner ' + (modelAllowed ? 'ok' : 'warn');
      note.innerHTML = modelNoteHtml(el('nj-mode').value);
    });
    el('nj-submit').addEventListener('click', async () => {
      const lines = (id) => el(id).value.split('\n').map(s => s.trim()).filter(Boolean);
      const payload = {
        topic: el('nj-topic').value.trim(),
        description: el('nj-desc').value.trim(),
        categories: el('nj-cats').value.split(',').map(s => s.trim()).filter(Boolean),
        source_urls: lines('nj-sources'),
        asset_urls: lines('nj-assets'),
        approval_profile: el('nj-profile').value,
        engine_mode: el('nj-mode').value,
        resolution: el('nj-res').value,
        voice_persona_id: el('nj-persona').value || undefined,
        sensitive: el('nj-sensitive').checked,
      };
      if (!payload.topic) { toast('Topic is required', 'error'); return; }
      if (payload.engine_mode === 'live' && !modelAllowed) { toast('Choose an allowed OpenCode studio model in Settings before starting a live production', 'error'); return; }
      const btn = el('nj-submit');
      btn.disabled = true; btn.innerHTML = '<span class="spinner"></span> Creating…';
      try {
        const res = await api('/api/jobs', { method: 'POST', body: JSON.stringify(payload) });
        closeModal();
        toast('Production created', 'ok');
        location.hash = '#/job/' + res.job.id;
      } catch (e) { toastErr(e); btn.disabled = false; btn.textContent = 'Create & Start'; }
    });
  };

  // ---------------- job workspace ----------------
  const STAGE_PHASE = {
    job_creation: 'Intake', research: 'Research', research_review: 'Research', script: 'Script', script_review: 'Script',
    voice_persona_selection: 'Voice', voice_sample: 'Voice', sample_review: 'Voice', narration: 'Voice', narration_review: 'Voice',
    asset_discovery: 'Assets', asset_review: 'Assets', asset_acquisition: 'Assets', media_preparation: 'Media', hyperframe_prepare: 'Media', render: 'Media', render_review: 'Media',
    manual_edit: 'Edit', metadata: 'Publish', thumbnail: 'Publish', publishing_review: 'Publish', final_publishing_approval: 'Publish', upload: 'Publish', publication_confirmation: 'Publish',
  };

  async function renderJob(view) {
    if (!state.job) view.innerHTML = '<div class="loading"><span class="spinner"></span>Loading production…</div>';
    await loadJob(true, true);
    startPolling(() => loadJob(false, false), 2500);
  }

  function isMediaPlaying(root) {
    return Array.from(root.querySelectorAll('video, audio')).some(m => !m.paused && !m.ended);
  }

  function isEditingInside(root) {
    const a = document.activeElement;
    if (!a || !root.contains(a)) return false;
    const tag = a.tagName;
    if (tag === 'TEXTAREA' || tag === 'SELECT') return true;
    if (tag === 'INPUT') {
      const type = (a.getAttribute('type') || 'text').toLowerCase();
      return !['checkbox', 'radio', 'button', 'submit', 'file', 'range'].includes(type);
    }
    return false;
  }

  async function loadJob(initial, force) {
    let data;
    try { data = await api('/api/jobs/' + state.jobId); }
    catch (e) {
      if (e && e.code === 'not_found') { (state.viewPane || document.getElementById('view')).innerHTML = '<div class="banner bad">Production not found. <a class="link" href="#/dashboard">Back to dashboard</a></div>'; stopPolling(); return; }
      throw e;
    }
    const view = state.viewPane || document.getElementById('view');
    const fingerprint = JSON.stringify(data);
    state.job = data;
    if (!state.selectedStage) {
      const active = data.stages.find(s => ['awaiting_approval', 'awaiting_manual', 'failed', 'running'].includes(s.state)) || data.stages.find(s => s.state === 'pending') || data.stages[0];
      state.selectedStage = active ? active.stage_id : null;
    }
    if (!force) {
      // Background polling must never interrupt media playback, wipe a form the user is
      // typing into, or rebuild an unchanged DOM (which would reload <video>/<audio>).
      if (fingerprint === state.jobFingerprint) return;
      if (isMediaPlaying(view) || isEditingInside(view)) return;
    }
    state.jobFingerprint = fingerprint;
    paintJob(data);
  }

  function paintJob(data) {
    const view = state.viewPane || document.getElementById('view');
    // Snapshot media playback + unsaved review feedback so a data refresh keeps them intact.
    const mediaState = {};
    view.querySelectorAll('video[data-media-key], audio[data-media-key]').forEach(m => {
      mediaState[m.dataset.mediaKey] = {
        t: m.currentTime || 0, paused: m.paused, ended: m.ended,
        volume: m.volume, muted: m.muted, rate: m.playbackRate || 1,
      };
    });
    const feedbackBefore = el('review-feedback');
    const feedbackValue = feedbackBefore ? feedbackBefore.value : null;
    const feedbackFocused = feedbackBefore && document.activeElement === feedbackBefore;
    const selStart = feedbackBefore ? feedbackBefore.selectionStart : null;
    const selEnd = feedbackBefore ? feedbackBefore.selectionEnd : null;
    const job = data.job;
    const stages = data.stages;
    const snap = job.settings_snapshot || {};
    const jobModel = typeof snap['opencode.model'] === 'string' ? snap['opencode.model'].trim() : '';
    const activeStage = stages.find(s => s.stage_id === state.selectedStage) || stages[0];
    const canPause = job.status === 'running';
    const canResume = job.status === 'paused';
    const canCancel = !['completed', 'cancelled', 'archived'].includes(job.status) && !job.archived;
    const canArchive = ['paused', 'completed', 'cancelled', 'failed'].includes(job.status) && !job.archived;

    const pipelineHtml = stages.map((s, i) => {
      const prevPhase = i > 0 ? STAGE_PHASE[stages[i - 1].stage_id] : null;
      const phase = STAGE_PHASE[s.stage_id] || '';
      const phaseHead = phase !== prevPhase ? '<div class="muted tiny" style="text-transform:uppercase;letter-spacing:.14em;font-weight:700;padding:10px 10px 2px">' + h(phase) + '</div>' : '';
      const reqChip = s.is_review || s.kind === 'manual' ? '<span class="chip ' + h(s.requirement) + '" style="padding:1px 6px;font-size:9.5px">' + h(s.requirement) + '</span>' : '';
      return phaseHead +
        '<div class="stage-item stage-' + h(s.state) + (state.selectedStage === s.stage_id ? ' selected' : '') + '" data-stage="' + h(s.stage_id) + '">' +
          '<div class="stage-num">' + (s.state === 'completed' ? '✓' : s.state === 'skipped' ? '–' : (i + 1)) + '</div>' +
          '<div style="min-width:0"><div class="stage-name"><span>' + h(s.label) + '</span>' + reqChip + '</div>' +
          '<div class="stage-sub">' + chip(s.state, statusLabel(s.state)) + (s.attempt ? '<span>attempt ' + s.attempt + '</span>' : '') + '</div>' +
          (s.state === 'running' ? '<div class="progress thin"><span style="width:' + Math.round((s.progress || 0) * 100) + '%"></span></div>' : '') +
          '</div></div>';
    }).join('');

    let detailHtml = '';
    if (activeStage) {
      const s = activeStage;
      const isApprovalStage = s.is_review || s.stage_id === 'final_publishing_approval';
      const isFinal = s.stage_id === 'final_publishing_approval';
      let actionBox = '';
      if (s.state === 'awaiting_approval') {
        const cps = data.checkpoints.filter(c => c.stage_id === s.stage_id);
        const lastReview = (data.approvals || []).filter(a => a.stage_id === s.stage_id).slice(-1)[0];
        actionBox = '<div class="approval-box"><h4>' + (isFinal ? '🔒 Final publishing approval — explicit human decision required' : '🔔 Human review required') + '</h4>' +
          '<div class="muted" style="font-size:12.5px">' + (isFinal
            ? 'Approving binds your decision to the exact current versions and SHA-256 hashes of the video, metadata and thumbnail. If any of them changes, this approval is invalidated automatically and upload is blocked.'
            : 'Approve to continue, request changes with feedback to regenerate this step and everything downstream, or reject to stop the job.') + '</div>' +
          '<div class="field" style="margin-top:10px"><label>Feedback (required for Request changes, optional otherwise)</label><textarea class="input" id="review-feedback" placeholder="Tell the studio what to change…"></textarea></div>' +
          '<div class="approval-actions">' +
            '<button class="btn ok" onclick="stageAct(\'' + h(s.stage_id) + '\',\'approve\')">' + (isFinal ? '✓ Approve final publish' : '✓ Approve') + '</button>' +
            (isFinal ? '' : '<button class="btn warn" onclick="stageAct(\'' + h(s.stage_id) + '\',\'request-changes\')">✎ Request changes</button>') +
            '<button class="btn danger" onclick="stageAct(\'' + h(s.stage_id) + '\',\'reject\')">✕ Reject</button>' +
          '</div>' +
          (lastReview && lastReview.invalidated_at ? '<div class="banner warn" style="margin-top:10px">Previous ' + h(lastReview.decision) + ' by ' + h(lastReview.actor) + ' was invalidated: ' + h(lastReview.invalidation_reason || 'artifact changed') + '</div>' : '') +
          '</div>';
      } else if (s.state === 'awaiting_manual') {
        actionBox = '<div class="approval-box"><h4>✏️ Manual edit step</h4><div class="muted" style="font-size:12.5px">Edit the Hyperframes project directly on disk if you want custom changes. The studio detects external file changes, records the new project hash and never overwrites your edits.</div>' +
          (data.project ? '<div class="code-block" style="margin-top:10px">' + h(data.project.project_dir) + '</div>' : '') +
          '<div class="field" style="margin-top:10px"><label>Note (optional)</label><input class="input" id="review-feedback" placeholder="What did you change?" /></div>' +
          '<div class="approval-actions"><button class="btn ok" onclick="stageAct(\'' + h(s.stage_id) + '\',\'complete-manual\')">✓ Finish editing &amp; continue</button>' +
          '<button class="btn ghost" onclick="stageAct(\'' + h(s.stage_id) + '\',\'skip\')">Skip manual edit</button></div></div>';
      } else if (s.state === 'failed') {
        actionBox = '<div class="error-box"><strong>[' + h(s.error_code || 'error') + '] ' + h(s.error_message || 'Stage failed') + '</strong>' +
          (s.guidance ? '<div class="guidance">↳ ' + h(s.guidance) + '</div>' : '') +
          '<div class="approval-actions"><button class="btn primary" onclick="stageAct(\'' + h(s.stage_id) + '\',\'retry\')">↻ Retry stage</button>' +
          (s.skippable ? '<button class="btn ghost" onclick="stageAct(\'' + h(s.stage_id) + '\',\'skip\')">Skip stage</button>' : '') + '</div></div>';
      } else if (s.state === 'running') {
        actionBox = '<div class="banner"><span class="spinner"></span> &nbsp;Stage is running — ' + Math.round((s.progress || 0) * 100) + '% complete. Progress and checkpoints are persisted; closing the window does not stop the daemon.</div>';
      } else if (s.state === 'completed') {
        actionBox = '<div class="row"><button class="btn small" onclick="stageAct(\'' + h(s.stage_id) + '\',\'rerun\')">↻ Rerun stage (invalidates downstream)</button>' +
          (s.skippable ? '<button class="btn small ghost" onclick="stageAct(\'' + h(s.stage_id) + '\',\'skip\')">Skip</button>' : '') + '</div>';
      } else if (s.state === 'pending' || s.state === 'skipped' || s.state === 'rejected') {
        actionBox = '<div class="row">' + (s.skippable && s.state !== 'skipped' ? '<button class="btn small ghost" onclick="stageAct(\'' + h(s.stage_id) + '\',\'skip\')">Skip stage</button>' : '') +
          (s.state !== 'pending' ? '<button class="btn small" onclick="stageAct(\'' + h(s.stage_id) + '\',\'rerun\')">↻ Rerun from here</button>' : '') + '</div>';
      }
      const stageCheckpoints = data.checkpoints.filter(c => c.stage_id === s.stage_id);
      const cp = stageCheckpoints.length ? stageCheckpoints[stageCheckpoints.length - 1] : null;
      const boundItems = stageCheckpoints.map(c => c && c.approval_info && c.approval_info.bound_items).filter(Boolean).slice(-1)[0] || null;
      const stageArtifacts = data.artifacts.filter(a => a.source_stage_id === s.stage_id);
      detailHtml =
        '<div class="card"><div class="card-title"><span>Stage ' + String(s.ordinal + 1).padStart(2, '0') + ' · ' + h(s.label) + '</span>' + chip(s.state, statusLabel(s.state)) + '</div>' +
          actionBox +
          (boundItems && boundItems.length ? '<div style="margin-top:14px"><div class="card-title">Approval bound to</div>' + boundItems.map(b => '<div class="row" style="justify-content:space-between;padding:6px 0;border-bottom:1px solid var(--line-soft)"><span>' + h(b.kind) + '/' + h(b.name) + ' <span class="muted">v' + h(b.version) + '</span></span><span class="mono muted">' + h(String(b.content_hash || '').slice(0, 16)) + '…</span></div>').join('') + '</div>' : '') +
          '<dl class="kv" style="margin-top:14px">' +
            '<dt>Kind</dt><dd>' + h(s.kind) + (s.is_review ? ' · approval requirement: ' + h(s.requirement) : '') + '</dd>' +
            '<dt>Attempts</dt><dd>' + s.attempt + '</dd>' +
            '<dt>Input hash</dt><dd class="mono">' + h(s.input_hash ? s.input_hash.slice(0, 24) + '…' : '—') + '</dd>' +
            '<dt>Output hash</dt><dd class="mono">' + h(s.output_hash ? s.output_hash.slice(0, 24) + '…' : '—') + '</dd>' +
            '<dt>Config hash</dt><dd class="mono">' + h(s.config_hash ? s.config_hash.slice(0, 24) + '…' : '—') + '</dd>' +
            '<dt>Started / finished</dt><dd>' + h(fmtTime(s.started_at)) + ' → ' + h(fmtTime(s.completed_at)) + '</dd>' +
            '<dt>Last duration</dt><dd>' + h(cp ? fmtDur(cp.duration_ms) : '—') + '</dd>' +
            (cp && cp.ai_session_ref ? '<dt>AI session ref</dt><dd class="mono">' + h(cp.ai_session_ref) + '</dd>' : '') +
            (['research', 'script', 'metadata'].includes(s.stage_id) && s.kind === 'automatic' ? '<dt>OpenCode model</dt><dd class="mono">' + h(jobModel || (job.engine_mode === 'live' ? 'not pinned (legacy job; uses current setting)' : '— (simulated)')) + '</dd>' : '') +
            (s.feedback ? '<dt>Review feedback</dt><dd>' + h(s.feedback) + '</dd>' : '') +
          '</dl>' +
          (cp && cp.logs ? '<div class="card-title" style="margin-top:16px">Latest checkpoint log</div><div class="code-block">' + h(cp.logs) + '</div>' : '') +
          (stageArtifacts.length ? '<div class="card-title" style="margin-top:16px">Artifacts produced here</div>' + stageArtifacts.map(a => '<div class="row" style="justify-content:space-between;padding:6px 0;border-bottom:1px solid var(--line-soft)"><span>' + h(a.kind) + '/' + h(a.name) + ' <span class="muted">v' + a.version + '</span></span><span><button class="btn tiny-btn" onclick="viewArtifact(\'' + h(a.version_id) + '\')">View</button> <a class="btn tiny-btn" href="' + h(mediaUrl('/api/artifact-versions/' + a.version_id + '/file')) + '" target="_blank">Download</a></span></div>').join('') : '') +
        '</div>' +
        (stageCheckpoints.length > 1 ? '<div class="card"><div class="card-title">Checkpoint history</div>' + stageCheckpoints.slice().reverse().map(c => '<div class="activity-row"><span class="activity-dot ' + (c.status === 'completed' ? 'info' : c.status === 'failed' ? 'error' : 'warn') + '"></span><div class="activity-main"><div class="activity-msg">Attempt ' + c.attempt + ' · ' + h(c.status) + (c.error_code ? ' · [' + h(c.error_code) + '] ' + h((c.error_message || '').slice(0, 140)) : '') + '</div><div class="activity-meta"><span>' + h(fmtTime(c.started_at)) + '</span><span>' + h(fmtDur(c.duration_ms)) + '</span><span class="mono">in ' + h((c.input_hash || '').slice(0, 10)) + ' → out ' + h((c.output_hash || '').slice(0, 10)) + '</span></div></div></div>').join('') + '</div>' : '');
    }

    const artifactsHtml = data.artifacts.length ? '<div class="grid cols-2">' + data.artifacts.map(a => artifactCard(a)).join('') + '</div>' :
      '<div class="empty"><strong>No artifacts yet</strong>Artifacts appear here as each stage checkpoints its output.</div>';

    const approvalsHtml = (data.approvals || []).length ? data.approvals.slice().reverse().map(a => '<div class="activity-row"><span class="activity-dot ' + (a.invalidated_at ? 'warn' : a.decision === 'approved' ? 'info' : 'error') + '"></span><div class="activity-main"><div class="activity-msg">' +
      '<strong>' + h(statusLabel(a.decision)) + '</strong> at ' + h(a.stage_id) + ' by ' + h(a.actor) + (a.invalidated_at ? ' <span class="chip warn">invalidated</span>' : '') + '</div>' +
      '<div class="activity-meta"><span>' + h(fmtTime(a.created_at)) + '</span>' + (a.artifact_hash ? '<span class="mono">' + h(a.artifact_hash.slice(0, 14)) + '…</span>' : '') + (a.feedback ? '<span>“' + h(a.feedback.slice(0, 140)) + '”</span>' : '') + (a.invalidation_reason ? '<span>reason: ' + h(a.invalidation_reason) + '</span>' : '') + '</div></div></div>').join('') :
      '<div class="empty">No approvals recorded yet.</div>';

    view.innerHTML =
      '<div class="job-header"><div class="row spread" style="align-items:flex-start"><div style="min-width:0"><h2>' + h(job.display_title || job.title || job.topic) + '</h2>' +
        '<div class="muted" style="font-size:12.5px">' + h(job.topic) + '</div>' +
        '<div class="chips">' + chip(job.status) + '<span class="chip accent">' + h(job.approval_profile) + '</span>' + (job.sensitive ? '<span class="chip warn">sensitive → strict</span>' : '') +
          (job.engine_mode === 'simulated' ? '<span class="chip test-run">test run · simulated</span>' : '<span class="chip">' + h(job.engine_mode) + '</span>') +
          (jobModel ? '<span class="chip" title="OpenCode model pinned at job creation">AI ' + h(jobModel) + '</span>' : (job.engine_mode === 'live' ? '<span class="chip warn" title="No OpenCode model pinned; configure one in Settings">AI model unset</span>' : '')) +
          '<span class="chip">' + h(job.resolution) + '</span><span class="chip">' + h(job.voice_persona_name) + ' · ' + h(job.voice_language) + '</span><span class="chip">' + h(data.short_id) + '</span>' +
          (job.youtube_video_id ? '<span class="chip accent">YouTube ' + h(job.youtube_video_id) + '</span>' : '') + '</div></div>' +
        '<div style="text-align:right"><div class="stat-label">Pipeline progress</div><div class="stat-value" style="font-size:28px">' + Math.round((job.progress || 0) * 100) + '%</div></div></div>' +
        '<div class="progress"><span style="width:' + Math.round((job.progress || 0) * 100) + '%"></span></div>' +
        (job.error_message ? '<div class="error-box" style="margin-top:12px"><strong>[' + h(job.error_code || 'error') + '] ' + h(job.error_message) + '</strong>' + (activeStage && activeStage.guidance ? '<div class="guidance">↳ ' + h(activeStage.guidance) + '</div>' : '') + '</div>' : '') +
        '<div class="job-controls">' +
          (canPause ? '<button class="btn small" onclick="jobAct(\'pause\')">⏸ Pause</button>' : '') +
          (canResume ? '<button class="btn small primary" onclick="jobAct(\'resume\')">▶ Resume</button>' : '') +
          (canCancel ? '<button class="btn small danger" onclick="jobAct(\'cancel\')">■ Cancel job</button>' : '') +
          (canArchive ? '<button class="btn small ghost" onclick="jobAct(\'archive\')">Archive</button>' : '') +
          (job.archived ? '<button class="btn small primary" onclick="jobAct(\'restore\')">Restore from archive</button>' : '') +
          '<span style="flex:1"></span><span class="muted tiny">Created ' + h(fmtTime(job.created_at)) + ' · Updated ' + h(fmtTime(job.updated_at)) + '</span>' +
        '</div></div>' +
      (job.engine_mode === 'simulated' ? '<div class="banner test-run-banner" style="margin-top:14px"><strong>TEST RUN (simulated).</strong> This job is isolated under <span class="mono">artifacts/test-runs</span>, <span class="mono">projects/test-runs</span> and <span class="mono">tmp/jobs/test-runs</span>. No AI models, external APIs or YouTube publishing are called; approvals here never touch production data.</div>' : '') +
      '<div class="job-layout">' +
        '<div class="card pad-sm" style="max-height:calc(100vh - 260px);overflow-y:auto"><div class="card-title"><span>Pipeline · 24 stages</span><span class="muted" style="letter-spacing:0;text-transform:none;font-weight:500">click a stage</span></div><div class="pipeline" id="pipeline">' + pipelineHtml + '</div></div>' +
        '<div class="detail-panel">' + detailHtml +
          (data.project ? '<div class="card"><div class="card-title"><span>Hyperframes project</span>' + (data.project.external_changes ? '<span class="chip warn">external changes detected</span>' : '<span class="chip accent">in sync</span>') + '</div>' +
            '<dl class="kv"><dt>Project directory</dt><dd class="mono">' + h(data.project.project_dir) + '</dd><dt>Prepared hash</dt><dd class="mono">' + h(String(data.project.prepared_hash || '').slice(0, 24)) + '…</dd><dt>Live hash</dt><dd class="mono">' + h(String(data.project.live_hash || '').slice(0, 24)) + '…</dd><dt>Files</dt><dd>' + h(data.project.live_file_count) + '</dd><dt>Canvas</dt><dd>' + h(data.project.width) + '×' + h(data.project.height) + ' @ ' + h(data.project.fps) + ' fps · ' + h(data.project.scene_count) + ' scenes</dd></dl>' +
            '<div class="muted tiny" style="margin-top:8px">Manual edits to this folder are detected by hash and never overwritten; the next render uses your edited project.</div></div>' : '') +
          '<div class="card"><div class="card-title">Artifacts &amp; versions</div>' + artifactsHtml + '</div>' +
          '<div class="card"><div class="card-title">Approvals &amp; review history</div>' + approvalsHtml + '</div>' +
        '</div>' +
      '</div>';

    // Restore feedback text and media position/playback across the repaint.
    const feedbackAfter = el('review-feedback');
    if (feedbackAfter && feedbackValue) feedbackAfter.value = feedbackValue;
    view.querySelectorAll('video[data-media-key], audio[data-media-key]').forEach(m => {
      const st = mediaState[m.dataset.mediaKey];
      if (!st) return;
      try { m.volume = st.volume; m.muted = st.muted; m.playbackRate = st.rate; } catch (e) {}
      const restoreTime = () => {
        try {
          if (st.t > 0 && isFinite(m.duration) && st.t < m.duration - 0.05) m.currentTime = st.t;
        } catch (e) {}
      };
      if (m.readyState >= 1) restoreTime(); else m.addEventListener('loadedmetadata', restoreTime, { once: true });
      if (!st.paused && !st.ended) {
        const p = m.play();
        if (p && p.catch) p.catch(() => {});
      }
    });
    if (feedbackFocused && feedbackAfter) {
      feedbackAfter.focus();
      try { feedbackAfter.setSelectionRange(selStart, selEnd); } catch (e) {}
    }

    all('#pipeline .stage-item').forEach(node => {
      node.addEventListener('click', () => { state.selectedStage = node.dataset.stage; paintJob(state.job); });
    });
  }

  function artifactCard(a) {
    let preview = '';
    const fileUrl = mediaUrl('/api/artifact-versions/' + a.version_id + '/file');
    if (a.mime.startsWith('image/')) preview = '<img src="' + h(fileUrl) + '" alt="" />';
    else if (a.mime.startsWith('video/')) preview = '<video data-media-key="' + h(a.version_id) + '" src="' + h(fileUrl) + '" controls preload="metadata"></video>';
    else if (a.mime.startsWith('audio/')) preview = '<audio data-media-key="' + h(a.version_id) + '" src="' + h(fileUrl) + '" controls preload="metadata"></audio>';
    else preview = '<div class="json-preview">' + h(a.mime.includes('json') ? JSON.stringify(a.metadata || {}, null, 1).slice(0, 400) : 'Binary artifact — open to inspect') + '</div>';
    return '<div class="artifact-card"><div class="artifact-preview">' + preview + '</div><div class="artifact-body">' +
      '<div class="artifact-name"><span>' + h(a.name) + '</span><span class="chip">v' + a.version + '</span></div>' +
      '<div class="artifact-meta">' + h(a.kind) + ' · ' + fmtBytes(a.size) + ' · ' + h(a.created_by) + ' · ' + h(fmtTime(a.created_at)) + '</div>' +
      '<div class="artifact-meta mono">sha256 ' + h(String(a.content_hash || '').slice(0, 20)) + '…</div>' +
      '<div class="artifact-actions"><button class="btn tiny-btn" onclick="viewArtifact(\'' + h(a.version_id) + '\')">View / JSON</button>' +
      '<button class="btn tiny-btn" onclick="showVersions(\'' + h(a.artifact_id) + '\',\'' + h(a.kind + '/' + a.name) + '\')">Versions (' + a.versions_count + ')</button>' +
      '<a class="btn tiny-btn" href="' + h(fileUrl) + '" target="_blank">Open ↗</a></div></div></div>';
  }

  window.viewArtifact = async function (versionId) {
    try {
      const data = await api('/api/artifact-versions/' + versionId);
      const v = data.version;
      const content = data.content != null ? (v.mime.includes('json') ? prettyJson(data.content) : data.content) : '(binary artifact — use Open to view or download)';
      openModal('<h3>' + h(v.kind) + ' / ' + h(v.name) + ' <span class="chip">v' + v.version + '</span></h3><div class="sub mono">' + h(v.content_hash) + ' · ' + fmtBytes(v.size) + ' · ' + h(v.created_at) + '</div>' +
        '<div class="code-block" style="max-height:60vh">' + h(content) + '</div>' +
        '<div class="modal-foot"><a class="btn" href="' + h(mediaUrl('/api/artifact-versions/' + v.id + '/file')) + '" target="_blank">Open file ↗</a><button class="btn primary" onclick="closeModal()">Close</button></div>', true);
    } catch (e) { toastErr(e); }
  };

  window.showVersions = async function (artifactId, label) {
    try {
      const job = state.job;
      const data = await api('/api/jobs/' + job.job.id + '/artifacts/' + artifactId + '/versions');
      const rows = (data.versions || []).slice().reverse().map(v => '<div class="activity-row"><span class="activity-dot info"></span><div class="activity-main"><div class="activity-msg"><strong>v' + v.version + '</strong> · ' + h(v.created_by) + ' · ' + h(v.source_stage_id || '') + '</div><div class="activity-meta"><span>' + h(fmtTime(v.created_at)) + '</span><span>' + fmtBytes(v.size) + '</span><span class="mono">' + h(v.content_hash.slice(0, 24)) + '…</span></div></div><span><button class="btn tiny-btn" onclick="viewArtifact(\'' + h(v.id) + '\')">View</button> <a class="btn tiny-btn" href="' + h(mediaUrl('/api/artifact-versions/' + v.id + '/file')) + '" target="_blank">Open ↗</a></span></div>').join('');
      openModal('<h3>Versions — ' + h(label) + '</h3><div class="sub">Every version is immutable and content-addressed. Identical regenerated output is deduplicated.</div>' + rows + '<div class="modal-foot"><button class="btn primary" onclick="closeModal()">Close</button></div>');
    } catch (e) { toastErr(e); }
  };

  function prettyJson(text) {
    try { return JSON.stringify(JSON.parse(text), null, 2); } catch (e) { return text; }
  }

  window.jobAct = async function (action) {
    try {
      await api('/api/jobs/' + state.jobId + '/' + action, { method: 'POST', body: '{}' });
      toast('Job ' + action + ' requested', 'ok');
      await loadJob(false, true);
    } catch (e) { toastErr(e); }
  };

  window.stageAct = async function (stage, action) {
    const fbEl = el('review-feedback');
    const feedback = fbEl ? fbEl.value.trim() : '';
    if ((action === 'request-changes' || action === 'reject') && !feedback) {
      toast('Please write feedback first', 'error'); if (fbEl) fbEl.focus(); return;
    }
    const labels = { approve: 'Approving…', 'request-changes': 'Requesting changes…', reject: 'Rejecting…', retry: 'Retrying stage…', rerun: 'Rerunning stage…', skip: 'Skipping stage…', 'complete-manual': 'Saving manual edit…' };
    toast(labels[action] || 'Working…');
    try {
      await api('/api/jobs/' + state.jobId + '/stages/' + stage + '/' + action, { method: 'POST', body: JSON.stringify({ actor: 'local-user', feedback: feedback || undefined }) });
      toast('Done', 'ok');
      await loadJob(false, true);
    } catch (e) { toastErr(e); }
  };

  // ---------------- activity ----------------
  async function renderActivity(view) {
    const level = state.activityLevel || '';
    const data = await api('/api/activity?limit=400' + (level ? '&level=' + level : ''));
    view.innerHTML = '<div class="row spread" style="margin-bottom:14px"><div class="pill-toggle" id="level-toggle">' +
      [['', 'All'], ['info', 'Info'], ['warn', 'Warnings'], ['error', 'Errors']].map(([v, l]) => '<button data-level="' + v + '" class="' + (level === v ? 'active' : '') + '">' + l + '</button>').join('') +
      '</div><span class="muted tiny">' + (data.activity || []).length + ' events · audit log persisted in SQLite</span></div>' +
      '<div class="card">' + renderActivityRows(data.activity || []) + '</div>';
    all('#level-toggle button').forEach(b => b.addEventListener('click', () => { state.activityLevel = b.dataset.level; render(); }));
  }

  // ---------------- assets ----------------
  async function renderAssets(view) {
    const data = await api('/api/assets');
    const assets = data.assets || [];
    const downloads = data.downloads || [];
    const dlRows = downloads.slice().reverse().map(d => {
      const pct = Math.round((d.progress || 0) * 100);
      let actions = '';
      if (d.status === 'needs_confirmation') actions = '<button class="btn small warn" onclick="confirmDownload(\'' + h(d.id) + '\')">Confirm large download</button>';
      else if (d.status === 'failed') actions = '<button class="btn small" onclick="confirmDownload(\'' + h(d.id) + '\')">Retry</button>';
      const dmeta = d.metadata || {};
      const dattrib = [d.source && d.source !== 'user' ? 'via ' + d.source : null, d.license ? 'license: ' + d.license + (d.license_status ? ' (' + d.license_status + ')' : '') : null, dmeta.creator ? 'by ' + dmeta.creator : null, dmeta.publisher ? 'publisher: ' + dmeta.publisher : null].filter(Boolean).join(' · ');
      return '<tr><td style="max-width:300px;word-break:break-all"><div class="mono" style="font-size:11.5px">' + h(d.url) + '</div>' + (dattrib ? '<div class="muted tiny" style="margin-top:4px">' + h(dattrib) + '</div>' : '') + (d.error ? '<div class="muted tiny" style="margin-top:4px;color:var(--amber)">' + h(d.error) + '</div>' : '') + '</td>' +
        '<td>' + chip(d.status === 'completed' ? 'completed' : d.status === 'failed' ? 'failed' : d.status === 'needs_confirmation' ? 'waiting_approval' : 'running', statusLabel(d.status)) + '</td>' +
        '<td style="min-width:130px"><div class="progress thin"><span style="width:' + pct + '%"></span></div><div class="muted tiny" style="margin-top:3px">' + pct + '% · ' + fmtBytes(d.bytes_downloaded) + (d.total_bytes ? ' / ' + fmtBytes(d.total_bytes) : '') + '</div></td>' +
        '<td>' + actions + '</td></tr>';
    }).join('') || '<tr><td colspan="4" class="muted">No downloads yet.</td></tr>';

    const assetCards = assets.map(a => {
      const isImage = a.mime.startsWith('image/');
      const isVideo = a.mime.startsWith('video/');
      const isAudio = a.mime.startsWith('audio/');
      const url = mediaUrl('/api/assets/' + a.id + '/file');
      let thumb = '<div class="muted">' + h(a.mime) + '</div>';
      if (isImage) thumb = '<img src="' + h(url) + '" alt="" loading="lazy" />';
      else if (isVideo) thumb = '<video src="' + h(url) + '" controls preload="metadata"></video>';
      else if (isAudio) thumb = '<audio src="' + h(url) + '" controls style="width:88%"></audio>';
      const licCls = a.license_status === 'verified' || a.license_status === 'user_declared' ? 'accent' : 'warn';
      return '<div class="asset-card"><div class="asset-thumb">' + thumb + '</div><div class="asset-body">' +
        '<div class="asset-name">' + h(a.filename) + '</div>' +
        '<div class="artifact-meta">' + fmtBytes(a.size) + ' · ' + h(a.mime) + ' · ' + h(fmtTime(a.created_at)) + '</div>' +
        '<div class="mono muted" style="font-size:10.5px">sha256 ' + h(a.checksum.slice(0, 20)) + '…</div>' +
        '<div class="row" style="gap:5px"><span class="chip ' + licCls + '">license: ' + h(a.license) + ' (' + h(a.license_status) + ')</span></div>' +
        '<div class="row" style="gap:5px">' + (a.tags.length ? a.tags.map(t => '<span class="tag">' + h(t) + '</span>').join('') : '<span class="muted tiny">no tags</span>') + '</div>' +
        (() => {
          const pv = a.provenance || {};
          const lines = [];
          if (pv.creator) lines.push('<strong>Creator:</strong> ' + h(pv.creator));
          if (pv.publisher) lines.push('<strong>Publisher:</strong> ' + h(pv.publisher));
          if (pv.title) lines.push('<strong>Title:</strong> ' + h(pv.title));
          if (pv.attribution) lines.push('<strong>Attribution:</strong> ' + h(pv.attribution));
          if (pv.license_url) lines.push('<strong>License URL:</strong> ' + h(pv.license_url));
          if (pv.page_url || pv.landing_url) lines.push('<strong>Page:</strong> ' + h(pv.page_url || pv.landing_url));
          if (pv.retrieved_at) lines.push('<strong>Retrieved:</strong> ' + h(fmtTime(pv.retrieved_at)));
          if (pv.provider || pv.provider_source) lines.push('<strong>Provider:</strong> ' + h(pv.provider || pv.provider_source));
          return lines.length ? '<div class="asset-attrib">' + lines.join('<br>') + '</div>' : '';
        })() +
        (a.source_url ? '<div class="muted tiny" style="word-break:break-all">source: ' + h(a.source_url) + '</div>' : '') +
        '<div class="row" style="margin-top:4px"><button class="btn tiny-btn" onclick="editAsset(\'' + h(a.id) + '\')">Edit tags / license</button><button class="btn tiny-btn danger" onclick="deleteAsset(\'' + h(a.id) + '\')">Delete</button></div>' +
        '</div></div>';
    }).join('') || '<div class="empty"><strong>Library is empty</strong>Download an asset by URL (including yt-dlp supported video platforms) to get started.</div>';

    view.innerHTML =
      '<div class="card"><div class="card-title">Add asset by URL</div><div class="form-grid">' +
        '<div class="field span-2"><label>URL</label><input class="input" id="dl-url" placeholder="https://example.com/image.jpg or a YouTube/Vimeo URL (yt-dlp)" /></div>' +
        '<div class="field"><label>Tags (comma separated)</label><input class="input" id="dl-tags" placeholder="job:abc12345, b-roll" /></div>' +
        '<div class="field"><label>License (optional — otherwise marked unknown / unverified)</label><input class="input" id="dl-license" placeholder="e.g. CC BY 4.0" /></div>' +
        '<div class="field span-2"><label class="checkbox-row"><input type="checkbox" id="dl-confirm" /> Confirm large downloads (&gt; 1 GB) without asking again</label></div>' +
      '</div><div class="row" style="margin-top:12px"><button class="btn primary" id="dl-start">↓ Start download</button><span class="muted tiny">Files are stored in managed storage, checksum-deduplicated, and progress is persisted.</span></div></div>' +
      '<div class="section"><div class="section-head"><div><div class="section-title">Downloads</div><div class="section-sub">Progress, retries and large-file confirmations</div></div><button class="btn small ghost" onclick="render()">↻ Refresh</button></div><div class="card"><table class="table"><thead><tr><th>URL</th><th>Status</th><th>Progress</th><th>Action</th></tr></thead><tbody>' + dlRows + '</tbody></table></div></div>' +
      '<div class="section"><div class="section-head"><div><div class="section-title">Managed assets</div><div class="section-sub">' + assets.length + ' assets · ' + fmtBytes(assets.reduce((s, a) => s + a.size, 0)) + '</div></div></div><div class="asset-grid">' + assetCards + '</div></div>';

    el('dl-start').addEventListener('click', async () => {
      const url = el('dl-url').value.trim();
      if (!url) { toast('URL is required', 'error'); return; }
      const btn = el('dl-start'); btn.disabled = true;
      try {
        const res = await api('/api/downloads', { method: 'POST', body: JSON.stringify({ url, tags: el('dl-tags').value.split(',').map(s => s.trim()).filter(Boolean), license: el('dl-license').value.trim() || undefined, confirm_large: el('dl-confirm').checked }) });
        if (res.download.status === 'needs_confirmation') toast('Large download needs explicit confirmation — use the Confirm button in the table.', 'error');
        else toast('Download started', 'ok');
        render();
      } catch (e) { toastErr(e); btn.disabled = false; }
    });
    if (downloads.some(d => ['queued', 'downloading'].includes(d.status))) setTimeout(() => { const host = document.getElementById('view'); if (state.view === 'assets' && !document.hidden && host && !isEditingInside(host)) render(); }, 1500);
  }

  window.confirmDownload = async function (id) {
    try {
      await api('/api/downloads/' + id + '/confirm', { method: 'POST', body: JSON.stringify({}) });
      toast('Download confirmed', 'ok');
      render();
    } catch (e) { toastErr(e); }
  };
  window.deleteAsset = async function (id) {
    if (!confirm('Delete this asset from managed storage? Jobs that already referenced it keep their own artifact copies.')) return;
    try { await api('/api/assets/' + id, { method: 'DELETE' }); toast('Asset deleted', 'ok'); render(); } catch (e) { toastErr(e); }
  };
  window.editAsset = async function (id) {
    try {
      const data = await api('/api/assets');
      const a = (data.assets || []).find(x => x.id === id);
      if (!a) return;
      openModal('<h3>Edit asset</h3><div class="sub">' + h(a.filename) + '</div>' +
        '<div class="form-grid"><div class="field span-2"><label>Tags (comma separated — use job:xxxxxxxx to attach to a production)</label><input class="input" id="ea-tags" value="' + h(a.tags.join(', ')) + '" /></div>' +
        '<div class="field"><label>License</label><input class="input" id="ea-license" value="' + h(a.license) + '" /></div>' +
        '<div class="field"><label>License status</label><select class="input" id="ea-status">' + ['unverified', 'user_declared', 'verified', 'rejected'].map(s => '<option value="' + s + '"' + (a.license_status === s ? ' selected' : '') + '>' + s + '</option>').join('') + '</select></div></div>' +
        '<div class="modal-foot"><button class="btn ghost" onclick="closeModal()">Cancel</button><button class="btn primary" id="ea-save">Save</button></div>');
      el('ea-save').addEventListener('click', async () => {
        try {
          await api('/api/assets/' + id, { method: 'PATCH', body: JSON.stringify({ tags: el('ea-tags').value.split(',').map(s => s.trim()).filter(Boolean), license: el('ea-license').value.trim() || 'unknown', license_status: el('ea-status').value }) });
          closeModal(); toast('Asset updated', 'ok'); render();
        } catch (e) { toastErr(e); }
      });
    } catch (e) { toastErr(e); }
  };

  // ---------------- personas ----------------
  async function renderPersonas(view) {
    const data = await api('/api/personas');
    const s = state.settings || {};
    state.personas = data.personas || [];
    const fallbackModel = (s['qwen.model'] || 'Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign').trim();
    const cards = state.personas.map(p => {
      const sampleUrl = mediaUrl('/api/personas/' + p.id + '/sample.wav') + '&t=' + encodeURIComponent(p.sample_updated_at || '');
      const model = (p.model || fallbackModel || '').trim();
      const rev = (p.model_revision || '').trim();
      const approved = !!p.approved_at;
      return '<div class="persona-card ' + (p.is_default ? 'default' : '') + '">' +
        '<div class="row spread"><div class="persona-name">' + h(p.name) + '</div><div class="row" style="gap:5px">' + (p.is_default ? '<span class="chip accent">default</span>' : '') + '<span class="chip">' + h(p.language) + '</span>' + (approved ? '<span class="chip completed" title="Approved ' + h(p.approved_by || '') + ' at ' + h(p.approved_at) + '">approved voice profile</span>' : '<span class="chip warn">not yet approved</span>') + '</div></div>' +
        (p.description ? '<div class="muted" style="font-size:12.5px">' + h(p.description) + '</div>' : '') +
        '<div class="persona-instruct"><span class="muted tiny" style="display:block;margin-bottom:4px;text-transform:uppercase;letter-spacing:.1em;font-weight:700">VoiceDesign instruct</span>' + h(p.instruct) + '</div>' +
        '<div class="profile-grid">' +
          '<div><span>Provider</span>' + h(p.provider || 'qwen_tts') + '</div>' +
          '<div><span>Model</span><span class="mono" style="display:inline;color:var(--ink)">' + h(model || '—') + '</span></div>' +
          '<div><span>Model revision</span><span class="mono" style="display:inline;color:var(--ink)">' + h(rev ? rev.slice(0, 16) + (rev.length > 16 ? '…' : '') : 'resolved at approval') + '</span></div>' +
          '<div><span>Speaker identity</span>' + h(p.speaker_identity || 'designed') + '</div>' +
          '<div><span>Dialect / accent</span>' + h(p.dialect_accent || 'from instruction') + '</div>' +
          '<div><span>Speed · seed</span>' + h(Number(p.speed || 1).toFixed(2)) + '× · ' + h(p.seed == null ? 'auto' : p.seed) + '</div>' +
          '<div><span>Reproducibility</span>' + h(p.reproducibility || 'deterministic_greedy') + '</div>' +
          '<div><span>Approved</span>' + h(approved ? fmtTime(p.approved_at) + ' by ' + (p.approved_by || 'local-user') : 'not approved') + '</div>' +
        '</div>' +
        '<div class="muted tiny">Local Qwen3-TTS VoiceDesign · no cloud fallback · jobs pin this exact profile so later edits never silently change an existing production.</div>' +
        (p.has_sample ? '<div><div class="muted tiny" style="margin-bottom:4px">Sample · ' + h(fmtTime(p.sample_updated_at)) + '</div><audio controls preload="none" style="width:100%" src="' + h(sampleUrl) + '"></audio>' + (p.sample_text ? '<div class="muted tiny" style="margin-top:4px">“' + h(p.sample_text.slice(0, 160)) + '”</div>' : '') + '</div>' : '<div class="banner">No sample yet — generate one to preview this voice before using it.</div>') +
        '<div class="row" style="margin-top:auto;padding-top:6px">' +
          '<button class="btn small primary" onclick="genSample(\'' + h(p.id) + '\')">◉ Generate sample</button>' +
          (approved ? '<button class="btn small" onclick="approvePersona(\'' + h(p.id) + '\')">Re-approve</button>' : '<button class="btn small ok" onclick="approvePersona(\'' + h(p.id) + '\')">✓ Approve profile</button>') +
          '<button class="btn small" onclick="editPersona(\'' + h(p.id) + '\')">Edit</button>' +
          '<button class="btn small ghost" onclick="dupPersona(\'' + h(p.id) + '\')">Duplicate</button>' +
          (p.is_default ? '' : '<button class="btn small ghost" onclick="defaultPersona(\'' + h(p.id) + '\')">Set default</button>') +
          '<button class="btn small danger" onclick="delPersona(\'' + h(p.id) + '\')">Delete</button>' +
        '</div></div>';
    }).join('') || '<div class="empty"><strong>No personas</strong>Create a VoiceDesign persona to start producing.</div>';
    view.innerHTML = '<div class="banner" style="margin-bottom:16px">Voice synthesis uses a <strong>pinned local Qwen3-TTS model</strong>. Each approved profile records provider, exact model ID + local revision, speaker identity, language, dialect/accent, speed, seed, supported parameters and reproducibility. Jobs snapshot the full profile so sample and narration always use the same voice; if the model or voice becomes unavailable the stage stops and reports it instead of silently switching.</div>' +
      '<div class="row spread" style="margin-bottom:14px"><div class="muted tiny">' + state.personas.length + ' personas</div><button class="btn primary" onclick="newPersona()">＋ New persona</button></div>' +
      '<div class="grid cols-2">' + cards + '</div>';
  }

  window.newPersona = function () { personaForm(null); };
  window.editPersona = function (id) { const p = (state.personas || []).find(x => x.id === id); if (p) personaForm(p); };
  window.approvePersona = async function (id) {
    try { await api('/api/personas/' + id + '/approve', { method: 'POST', body: JSON.stringify({ approved_by: 'local-user' }) }); toast('Voice profile approved and pinned', 'ok'); render(); }
    catch (e) { toastErr(e); }
  };
  function personaForm(p) {
    const s = state.settings || {};
    const fallbackModel = (s['qwen.model'] || 'Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign').trim();
    openModal('<h3>' + (p ? 'Edit persona / voice profile' : 'New voice persona') + '</h3><div class="sub">Describe the voice in natural language (VoiceDesign) and pin the profile fields used for every segment.</div>' +
      '<div class="form-grid">' +
        '<div class="field"><label>Name</label><input class="input" id="pf-name" value="' + h(p ? p.name : '') + '" placeholder="e.g. Night Signal" /></div>' +
        '<div class="field"><label>Language</label><input class="input" id="pf-lang" value="' + h(p ? p.language : 'English') + '" placeholder="English" /></div>' +
        '<div class="field span-2"><label>VoiceDesign instruction</label><textarea class="input" id="pf-instruct" rows="4" placeholder="Describe age, gender, timbre, accent, pace and emotion">' + h(p ? p.instruct : '') + '</textarea></div>' +
        '<div class="field span-2"><label>Description (optional)</label><input class="input" id="pf-desc" value="' + h(p ? p.description : '') + '" /></div>' +
        '<div class="field"><label>Model ID (pinned)</label><input class="input" id="pf-model" value="' + h(p && p.model ? p.model : fallbackModel) + '" /><div class="hint">Exact Hugging Face model ID in the local model cache. Changing it clears approval.</div></div>' +
        '<div class="field"><label>Speaker identity</label><input class="input" id="pf-speaker" value="' + h(p && p.speaker_identity ? p.speaker_identity : 'designed') + '" /></div>' +
        '<div class="field"><label>Dialect / accent</label><input class="input" id="pf-dialect" value="' + h(p && p.dialect_accent ? p.dialect_accent : '') + '" placeholder="e.g. neutral British English" /></div>' +
        '<div class="field"><label>Speed (0.5–2.0)</label><input class="input" id="pf-speed" type="number" step="0.05" min="0.5" max="2" value="' + h(p && p.speed ? p.speed : 1.0) + '" /></div>' +
        '<div class="field"><label>Seed (optional)</label><input class="input" id="pf-seed" type="number" value="' + h(p && p.seed != null ? p.seed : '') + '" placeholder="auto" /></div>' +
        '<div class="field"><label>Reference audio path (optional clone config)</label><input class="input" id="pf-ref" value="' + h(p && p.reference_audio ? p.reference_audio : '') + '" placeholder="Only if a local clone model is installed" /></div>' +
        '<div class="field"><label>Tags (comma separated)</label><input class="input" id="pf-tags" value="' + h(p ? (p.tags || []).join(', ') : '') + '" /></div>' +
        '<div class="field"><label class="checkbox-row" style="margin-top:22px"><input type="checkbox" id="pf-default" ' + (p && p.is_default ? 'checked' : '') + ' /> Default persona for new jobs</label></div>' +
      '</div><div class="modal-foot"><button class="btn ghost" onclick="closeModal()">Cancel</button><button class="btn primary" id="pf-save">' + (p ? 'Save changes' : 'Create persona') + '</button></div>', true);
    el('pf-save').addEventListener('click', async () => {
      const payload = {
        name: el('pf-name').value.trim(), language: el('pf-lang').value.trim() || 'English', instruct: el('pf-instruct').value.trim(),
        description: el('pf-desc').value.trim(), tags: el('pf-tags').value.split(',').map(s => s.trim()).filter(Boolean), is_default: el('pf-default').checked,
        model: el('pf-model').value.trim() || fallbackModel, speaker_identity: el('pf-speaker').value.trim(), dialect_accent: el('pf-dialect').value.trim(),
        speed: Number(el('pf-speed').value || 1), seed: el('pf-seed').value.trim() === '' ? null : Number(el('pf-seed').value),
        reference_audio: el('pf-ref').value.trim(),
      };
      if (!payload.name || !payload.instruct) { toast('Name and voice instruction are required', 'error'); return; }
      if (!(payload.speed >= 0.5 && payload.speed <= 2.0)) { toast('Speed must be between 0.5 and 2.0', 'error'); return; }
      if (payload.seed != null && !Number.isInteger(payload.seed)) { toast('Seed must be a whole number or blank', 'error'); return; }
      try {
        if (p) await api('/api/personas/' + p.id, { method: 'PUT', body: JSON.stringify(payload) });
        else await api('/api/personas', { method: 'POST', body: JSON.stringify(payload) });
        closeModal(); toast('Persona saved', 'ok'); render();
      } catch (e) { toastErr(e); }
    });
  }
  window.dupPersona = async function (id) { try { await api('/api/personas/' + id + '/duplicate', { method: 'POST', body: '{}' }); toast('Persona duplicated', 'ok'); render(); } catch (e) { toastErr(e); } };
  window.defaultPersona = async function (id) { try { await api('/api/personas/' + id, { method: 'PUT', body: JSON.stringify({ is_default: true }) }); toast('Default persona updated', 'ok'); render(); } catch (e) { toastErr(e); } };
  window.delPersona = async function (id) { if (!confirm('Delete this persona and its cached sample?')) return; try { await api('/api/personas/' + id, { method: 'DELETE' }); toast('Persona deleted', 'ok'); render(); } catch (e) { toastErr(e); } };
  window.genSample = function (id) {
    const p = (state.personas || []).find(x => x.id === id);
    openModal('<h3>Generate voice sample</h3><div class="sub">Runs the pinned local Qwen3-TTS VoiceDesign worker on GPU. First load can take 10–40 seconds.</div>' +
      '<div class="field"><label>Sample text</label><textarea class="input" id="gs-text" rows="3">' + h("Hello, I'm " + (p ? p.name : 'your narrator') + ". This is a preview of how I sound as your video narrator.") + '</textarea><div class="hint">Model: ' + h(p && p.model ? p.model : ((state.settings && state.settings['qwen.model']) || 'Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign')) + ' · Language: ' + h(p ? p.language : '') + ' · instruct: ' + h(p ? p.instruct.slice(0, 120) : '') + '…</div></div>' +
      '<div class="modal-foot"><button class="btn ghost" onclick="closeModal()">Cancel</button><button class="btn primary" id="gs-run">◉ Generate</button></div>');
    el('gs-run').addEventListener('click', async () => {
      const btn = el('gs-run'); btn.disabled = true; btn.innerHTML = '<span class="spinner"></span> Synthesizing…';
      try {
        const res = await api('/api/personas/' + id + '/sample', { method: 'POST', body: JSON.stringify({ text: el('gs-text').value.trim() }) });
        closeModal(); toast('Sample generated in ' + Number(res.seconds || 0).toFixed(1) + 's', 'ok'); render();
      } catch (e) { toastErr(e); btn.disabled = false; btn.textContent = '◉ Generate'; }
    });
  };

  // ---------------- scheduler ----------------
  async function renderScheduler(view) {
    const data = await api('/api/schedules');
    const schedules = data.schedules || [];
    const rows = schedules.map(s => '<tr>' +
      '<td><div style="font-weight:650">' + h(s.name) + '</div><div class="muted tiny" style="margin-top:2px">' + h(s.topic) + '</div></td>' +
      '<td class="mono">' + h(s.cron_expr || ('every ' + s.interval_minutes + ' min')) + '</td>' +
      '<td>' + h(fmtTime(s.next_run_at)) + '<div class="muted tiny">' + h(s.next_run_at ? new Date(s.next_run_at).toLocaleString() : 'not scheduled') + '</div></td>' +
      '<td>' + h(fmtTime(s.last_run_at)) + (s.last_job_id ? '<div class="tiny"><a class="link" href="#/job/' + h(s.last_job_id) + '">' + h(shortId(s.last_job_id)) + '</a></div>' : '') + '</td>' +
      '<td>' + (s.catch_up ? '<span class="chip accent">catch-up on</span>' : '<span class="chip">skip missed</span>') + '</td>' +
      '<td>' + chip(s.enabled ? 'completed' : 'paused', s.enabled ? 'enabled' : 'disabled') + '</td>' +
      '<td><div class="row" style="gap:5px"><button class="btn tiny-btn" onclick="runScheduleNow(\'' + h(s.id) + '\')">▶ Run now</button>' +
      '<button class="btn tiny-btn" onclick="toggleSchedule(\'' + h(s.id) + '\',' + (!s.enabled) + ')">' + (s.enabled ? 'Disable' : 'Enable') + '</button>' +
      '<button class="btn tiny-btn danger" onclick="delSchedule(\'' + h(s.id) + '\')">Delete</button></div></td></tr>').join('') ||
      '<tr><td colspan="7" class="muted">No schedules yet. Create one to produce videos automatically.</td></tr>';
    view.innerHTML = '<div class="card"><div class="card-title">New schedule</div><div class="form-grid">' +
      '<div class="field"><label>Name</label><input class="input" id="sc-name" placeholder="Weekly science explainer" /></div>' +
      '<div class="field"><label>Topic</label><input class="input" id="sc-topic" placeholder="Topic for each scheduled job" /></div>' +
      '<div class="field"><label>Interval (minutes) — or use cron below</label><input class="input" id="sc-interval" type="number" min="1" placeholder="e.g. 1440" /></div>' +
      '<div class="field"><label>Cron expression (5 fields, local time)</label><input class="input" id="sc-cron" placeholder="0 9 * * 1 (Mondays 09:00)" /></div>' +
      '<div class="field"><label>Description / angle</label><input class="input" id="sc-desc" placeholder="Optional direction" /></div>' +
      '<div class="field"><label>Engine mode</label><select class="input" id="sc-mode"><option value="">Use studio default</option><option value="live">live</option><option value="simulated">simulated</option></select></div>' +
      '<div class="field span-2"><label class="checkbox-row"><input type="checkbox" id="sc-catchup" checked /> Catch up one missed run if the daemon was offline at the scheduled time</label></div>' +
      '</div><div class="row" style="margin-top:12px"><button class="btn primary" id="sc-create">＋ Create schedule</button><span class="muted tiny">Schedules are persisted in SQLite; missed runs are recovered on daemon start (one catch-up run, never a backlog).</span></div></div>' +
      '<div class="section"><div class="section-head"><div><div class="section-title">Schedules</div><div class="section-sub">' + schedules.length + ' configured · times shown in ' + h(Intl.DateTimeFormat().resolvedOptions().timeZone) + '</div></div><button class="btn small ghost" onclick="render()">↻ Refresh</button></div>' +
      '<div class="card" style="overflow-x:auto"><table class="table"><thead><tr><th>Schedule</th><th>Trigger</th><th>Next run</th><th>Last run</th><th>Missed runs</th><th>Status</th><th></th></tr></thead><tbody>' + rows + '</tbody></table></div></div>';
    el('sc-create').addEventListener('click', async () => {
      const btn = el('sc-create'); btn.disabled = true;
      const interval = el('sc-interval').value.trim();
      const payload = { name: el('sc-name').value.trim(), topic: el('sc-topic').value.trim(), interval_minutes: interval ? parseInt(interval, 10) : undefined, cron_expr: el('sc-cron').value.trim() || undefined, catch_up: el('sc-catchup').checked, enabled: true, config: { description: el('sc-desc').value.trim(), engine_mode: el('sc-mode').value || undefined } };
      try { await api('/api/schedules', { method: 'POST', body: JSON.stringify(payload) }); toast('Schedule created', 'ok'); render(); }
      catch (e) { toastErr(e); btn.disabled = false; }
    });
  }
  window.runScheduleNow = async function (id) { try { const r = await api('/api/schedules/' + id + '/run', { method: 'POST', body: '{}' }); toast('Schedule triggered', 'ok'); location.hash = '#/job/' + r.job_id; } catch (e) { toastErr(e); } };
  window.toggleSchedule = async function (id, enabled) { try { await api('/api/schedules/' + id, { method: 'PUT', body: JSON.stringify({ enabled }) }); render(); } catch (e) { toastErr(e); } };
  window.delSchedule = async function (id) { if (!confirm('Delete this schedule? Existing jobs are not affected.')) return; try { await api('/api/schedules/' + id, { method: 'DELETE' }); toast('Schedule deleted', 'ok'); render(); } catch (e) { toastErr(e); } };

  // ---------------- settings ----------------
  const SETTING_FIELDS = [
    ['Engine', [
      ['engine.mode', 'Default engine mode', 'select', ['live', 'simulated'], 'Live uses OpenCode + Qwen3-TTS + Hyperframes. Simulated runs a deterministic local pipeline for testing checkpoints and recovery.'],
      ['approval.default_profile', 'Default approval profile', 'select', ['balanced', 'strict', 'autonomous'], 'Final publishing approval is always explicit human approval, regardless of profile.'],
      ['approval.asset_review_human', 'Require human asset review', 'select', ['false', 'true'], 'When true, asset_review waits for a human in every profile.'],
      ['approval.manual_edit_enabled', 'Enable manual edit step', 'select', ['true', 'false'], 'When enabled (and not Autonomous), the job pauses at manual_edit so you can edit the Hyperframes project.'],
      ['sensitive.keywords', 'Sensitive topic keywords', 'text', null, 'Comma-separated. Topics/descriptions matching these are escalated to Strict approvals.'],
    ]],
    ['Qwen3-TTS (local voice synthesis)', [
      ['qwen.python', 'Python executable', 'text', null, 'uv-managed environment containing qwen-tts and the cached VoiceDesign model.'],
      ['qwen.model', 'Model', 'text', null, 'Only the locally cached VoiceDesign model is supported.'],
      ['qwen.device', 'Device', 'text', null, 'cuda:0 or cpu'],
      ['qwen.dtype', 'Dtype', 'select', ['bfloat16', 'float16', 'float32'], ''],
      ['qwen.timeout_seconds', 'Worker timeout (seconds)', 'number', null, ''],
    ]],
    ['Hyperframes & FFmpeg', [
      ['hyperframes.bin', 'Hyperframes CLI', 'text', null, ''],
      ['hyperframes.quality', 'Render quality', 'select', ['draft', 'looks', 'delivery'], ''],
      ['hyperframes.fps', 'FPS', 'number', null, ''],
      ['render.timeout_seconds', 'Render timeout (seconds)', 'number', null, ''],
    ]],
    ['YouTube publishing', [
      ['youtube.visibility', 'Default visibility', 'select', ['unlisted', 'private', 'public'], 'New uploads default to unlisted unless you change this.'],
      ['youtube.client_secret_path', 'OAuth client secret JSON path', 'text', null, 'Path to a Google OAuth client_secret_*.json. The secret contents are never exposed by the API.'],
      ['youtube.category_id', 'Category ID', 'text', null, 'YouTube category id (28 = Science & Technology).'],
      ['youtube.timeout_seconds', 'Upload timeout (seconds)', 'number', null, ''],
    ]],
    ['Hermes / WhatsApp', [
      ['hermes.enabled', 'Enable WhatsApp notifications', 'select', ['false', 'true'], 'Outbound messages use the transport-only `hermes send` CLI.'],
      ['hermes.bin', 'Hermes CLI', 'text', null, ''],
      ['hermes.target', 'Target', 'text', null, 'Run `hermes send --list whatsapp` or use Diagnostics to list targets.'],
      ['hermes.allowed_senders', 'Inbound sender allowlist', 'text', null, 'Comma-separated sender names/ids allowed to send approve/reject/changes/status commands.'],
    ]],
    ['Storage & scheduler', [
      ['assets.confirm_large_bytes', 'Large download confirmation threshold (bytes)', 'number', null, 'Downloads larger than this require explicit confirmation. Default 1 GiB.'],
      ['scheduler.poll_seconds', 'Scheduler poll seconds', 'number', null, 'Informational; the scheduler ticks every 15 seconds.'],
    ]],
  ];

  const OPENCODE_FIELDS = [
    ['opencode.allow_tools', 'Allow OpenCode tools (web/files/shell)', 'select', ['false', 'true'], 'Off by default. With tools off the model cannot browse, fetch pages, read files or run commands, and any tool call aborts the stage. Leave off for research, script and metadata.'],
    ['opencode.max_tool_calls', 'Max tool calls per AI stage', 'number', null, 'Only applies when tools are enabled. Default 4.'],
    ['opencode.timeout_seconds', 'Prompt timeout for script/metadata (seconds)', 'number', null, 'Default 240.'],
    ['research.timeout_seconds', 'Research timeout (seconds)', 'number', null, 'Hard limit for the research prompt. On timeout the OpenCode session is interrupted and deleted. Default 120, allowed 5–3600.'],
    ['research.max_sources', 'Max user-provided sources fetched', 'number', null, 'Only the first N source URLs from the job are fetched, concurrently with a 15 s cap each. Default 5, allowed 1–50.'],
  ];

  function parseModelList(raw) {
    const out = [];
    const seen = new Set();
    String(raw || '').split(/[,\n;]/).forEach(part => {
      const m = part.trim();
      if (m && !seen.has(m)) { seen.add(m); out.push(m); }
    });
    return out;
  }

  function renderSettingsField(s, key, label, type, options, hint) {
    const val = s[key] != null ? String(s[key]) : '';
    let input;
    if (type === 'select') input = '<select class="input" data-setting="' + key + '">' + options.map(o => '<option value="' + h(o) + '"' + (o === val ? ' selected' : '') + '>' + h(o) + '</option>').join('') + '</select>';
    else if (key === 'hermes.target') input = '<input class="input" data-setting="' + key + '" list="hermes-targets" value="' + h(val) + '" placeholder="whatsapp:…" /><datalist id="hermes-targets">' + (renderSettingsField._targets || []).map(t => '<option value="' + h(t) + '"></option>').join('') + '</datalist>';
    else input = '<input class="input" data-setting="' + key + '" type="' + (type === 'number' ? 'number' : 'text') + '" value="' + h(val) + '" />';
    return '<div class="field' + (key === 'sensitive.keywords' ? ' span-2' : '') + '"><label>' + h(label) + ' <span class="muted mono" style="font-weight:400">' + h(key) + '</span></label>' + input + (hint ? '<div class="hint">' + h(hint) + '</div>' : '') + '</div>';
  }

  function opencodeCardHtml(s) {
    const fields = OPENCODE_FIELDS.map(([key, label, type, options, hint]) => renderSettingsField(s, key, label, type, options, hint)).join('');
    return '<div class="card" id="set-opencode" style="margin-bottom:16px"><div class="card-title"><span>OpenCode (AI research, script, metadata)</span><span class="chip" id="oc-active-chip">model required</span></div>' +
      '<div id="oc-model-box">' +
        '<div id="oc-model-status"></div>' +
        '<div class="field" style="margin-top:12px"><label>Active studio model <span class="muted mono" style="font-weight:400">opencode.model</span></label>' +
          '<select class="input" id="oc-active-select" data-setting="opencode.model"></select>' +
          '<div class="hint">Pinned into the settings snapshot of every new live production and logged on every AI stage. The OpenCode default model is never used silently.</div></div>' +
        '<div class="model-manager">' +
          '<div class="row spread" style="align-items:flex-start;gap:10px"><div><strong>Allowed studio models</strong> <span class="muted tiny" id="oc-allowed-count"></span></div>' +
            '<button type="button" class="btn tiny-btn" id="oc-clear-allowlist">Clear allowlist</button></div>' +
          '<div class="hint" style="margin:6px 0 8px" id="oc-allowlist-note"></div>' +
          '<input class="input" id="oc-model-search" placeholder="Search models by provider or name…" autocomplete="off" />' +
          '<div class="model-list" id="oc-model-list"></div>' +
        '</div>' +
      '</div>' +
      '<input type="hidden" data-setting="opencode.allowed_models" id="oc-allowed-hidden" value="' + h(parseModelList(s['opencode.allowed_models'] || '').join(', ')) + '" />' +
      '<div class="form-grid" style="margin-top:14px">' + fields + '</div></div>';
  }

  function mountOpenCodeCard(s, models) {
    const activeInit = (s['opencode.model'] || '').trim();
    const allowedInit = parseModelList(s['opencode.allowed_models'] || '');
    const allModels = models.slice();
    allowedInit.forEach(m => { if (!allModels.includes(m)) allModels.push(m); });
    if (activeInit && !allModels.includes(activeInit)) allModels.unshift(activeInit);
    let activeModel = activeInit;
    const allowed = new Set(allowedInit);
    let search = '';
    const box = el('oc-model-box');
    if (!box) return;
    const select = el('oc-active-select');
    const hidden = el('oc-allowed-hidden');
    const status = el('oc-model-status');
    const chip = el('oc-active-chip');
    const count = el('oc-allowed-count');
    const note = el('oc-allowlist-note');
    const list = el('oc-model-list');
    const searchInput = el('oc-model-search');

    function sync() {
      hidden.value = Array.from(allowed).join(', ');
      const pool = allowed.size ? allModels.filter(m => allowed.has(m)) : allModels.slice();
      if (activeModel && !pool.includes(activeModel)) pool.unshift(activeModel);
      let opts = '<option value="">Choose a model…</option>' + pool.map(m => '<option value="' + h(m) + '"' + (m === activeModel ? ' selected' : '') + '>' + h(m) + '</option>').join('');
      select.innerHTML = opts;
      select.value = activeModel;
      count.textContent = allowed.size ? (allowed.size + ' allowed') : ('no allowlist — all ' + allModels.length + ' models selectable');
      note.textContent = allowed.size
        ? 'Only ticked models appear in the active-model picker. Uncheck a model to keep it out of studio productions; press Use on a row to both allow and activate it.'
        : 'No allowlist is set, so every model listed by OpenCode can be selected above. Tick trusted models below (or press Use) to restrict the picker to them.';
      let banner;
      if (!allModels.length) {
        banner = '<div class="banner bad">OpenCode returned no models. Check that OpenCode is installed and `opencode models` works, then reload Settings.</div>';
        chip.textContent = 'no models found';
        chip.className = 'chip failed';
      } else if (!activeModel) {
        banner = '<div class="banner warn"><strong>No studio model selected.</strong> New live productions are blocked with <span class="mono">opencode_model_required</span> until you choose an allowed model here.</div>';
        chip.textContent = 'model required';
        chip.className = 'chip warn';
      } else if (allowed.size && !allowed.has(activeModel)) {
        banner = '<div class="banner bad"><strong>Active model is not in the allowlist.</strong> Tick <span class="mono">' + h(activeModel) + '</span> below, choose another allowed model, or clear the allowlist. Saving this mismatch is rejected.</div>';
        chip.textContent = 'not allowed';
        chip.className = 'chip failed';
      } else if (!models.includes(activeModel)) {
        banner = '<div class="banner warn"><strong>' + h(activeModel) + '</strong> is not currently listed by OpenCode. It may fail when a stage runs; pick a listed model unless you know this ID is valid.</div>';
        chip.textContent = activeModel;
        chip.className = 'chip warn';
      } else {
        banner = '<div class="banner ok">Live productions will use <span class="mono">' + h(activeModel) + '</span> and log it with elapsed time, tool-call count and tokens on every AI stage.</div>';
        chip.textContent = activeModel;
        chip.className = 'chip accent';
      }
      status.innerHTML = banner;
    }

    function paintList() {
      const q = search.trim().toLowerCase();
      const filtered = allModels.filter(m => !q || m.toLowerCase().includes(q));
      if (!filtered.length) {
        list.innerHTML = '<div class="empty" style="padding:18px"><strong>No models match “' + h(search.trim()) + '”</strong>Try a provider name like <span class="mono">anthropic</span> or <span class="mono">openrouter</span>.</div>';
        return;
      }
      let html = '';
      let provider = '';
      filtered.forEach(m => {
        const p = m.split('/')[0];
        if (p !== provider) {
          provider = p;
          const total = allModels.filter(x => x.split('/')[0] === p).length;
          html += '<div class="model-provider"><span>' + h(p) + '</span><span class="muted tiny">' + total + '</span></div>';
        }
        const isActive = m === activeModel;
        html += '<div class="model-row' + (isActive ? ' active' : '') + '">' +
          '<label class="model-check"><input type="checkbox" data-model="' + h(m) + '"' + (allowed.has(m) ? ' checked' : '') + ' /><span class="mono">' + h(m) + '</span></label>' +
          '<button type="button" class="btn tiny-btn' + (isActive ? ' primary' : '') + '" data-use="' + h(m) + '">' + (isActive ? '✓ Active' : 'Use') + '</button></div>';
      });
      list.innerHTML = html;
    }

    select.addEventListener('change', () => {
      activeModel = select.value;
      sync();
    });
    searchInput.addEventListener('input', () => { search = searchInput.value; paintList(); });
    list.addEventListener('change', (ev) => {
      const cb = ev.target.closest('input[data-model]');
      if (!cb) return;
      const m = cb.dataset.model;
      if (cb.checked) allowed.add(m); else allowed.delete(m);
      sync();
    });
    list.addEventListener('click', (ev) => {
      const btn = ev.target.closest('button[data-use]');
      if (!btn) return;
      const m = btn.dataset.use;
      activeModel = m;
      allowed.add(m);
      sync();
      paintList();
    });
    el('oc-clear-allowlist').addEventListener('click', () => {
      allowed.clear();
      sync();
      paintList();
    });

    sync();
    paintList();
  }

  async function renderSettings(view) {
    const data = await api('/api/settings');
    const s = data.settings || {};
    state.settings = s;
    let models = [];
    let modelsError = '';
    try { models = (await api('/api/opencode/models')).models || []; } catch (e) { modelsError = (e && e.message) || 'unavailable'; }
    let targets = [];
    try { targets = (await api('/api/hermes/targets')).targets || []; } catch (e) { /* optional */ }
    renderSettingsField._targets = targets;
    const GROUP_IDS = {
      'Engine': 'engine',
      'Qwen3-TTS (local voice synthesis)': 'qwen',
      'Hyperframes & FFmpeg': 'hyperframes',
      'YouTube publishing': 'youtube',
      'Hermes / WhatsApp': 'hermes',
      'Storage & scheduler': 'storage',
    };
    const groups = SETTING_FIELDS.map(([title, fields]) => {
      const body = fields.map(([key, label, type, options, hint]) => renderSettingsField(s, key, label, type, options, hint)).join('');
      const id = GROUP_IDS[title] || title.toLowerCase().replace(/[^a-z0-9]+/g, '-');
      return '<div class="card" id="set-' + h(id) + '" style="margin-bottom:16px"><div class="card-title">' + h(title) + '</div><div class="form-grid">' + body + '</div></div>';
    }).join('');
    const navItems = [['opencode', 'OpenCode / AI'], ['engine', 'Engine & approvals'], ['qwen', 'Qwen3-TTS'], ['hyperframes', 'Hyperframes & FFmpeg'], ['youtube', 'YouTube'], ['hermes', 'Hermes / WhatsApp'], ['storage', 'Storage & scheduler']];
    const settingsNav = '<div class="settings-nav" aria-label="Settings sections">' + navItems.map(([id, label]) => '<a href="#/settings/' + h(id) + '" data-settings-anchor="' + h(id) + '">' + h(label) + '</a>').join('') + '</div>';
    const yt = data.youtube_status || {};
    view.innerHTML = '<div class="row spread" style="margin-bottom:14px"><span class="muted tiny">Settings are stored in SQLite. Secrets (OAuth tokens, API token) live in 0600 files and are never returned by the API.</span><div class="row"><button class="btn" id="st-reload">Discard changes</button><button class="btn primary" id="st-save">Save settings</button></div></div>' +
      settingsNav +
      '<div class="banner ' + (yt.connected ? 'ok' : 'warn') + '" style="margin-bottom:16px">YouTube OAuth: ' + (yt.connected ? 'connected' : 'not connected') + ' · client secret ' + (yt.client_secret_present ? 'present' : 'missing') + ' · <a class="link" href="#/diagnostics">manage in Diagnostics →</a></div>' +
      opencodeCardHtml(s) +
      (modelsError ? '<div class="banner warn" style="margin-bottom:16px">Could not list OpenCode models (' + h(modelsError) + '). The model picker shows only the currently saved values.</div>' : '') +
      groups;
    mountOpenCodeCard(s, models);
    const activeAnchor = state.settingsAnchor || 'opencode';
    all('[data-settings-anchor]').forEach(a => a.classList.toggle('active', a.dataset.settingsAnchor === activeAnchor));
    el('st-save').addEventListener('click', async () => {
      const btn = el('st-save'); btn.disabled = true; btn.innerHTML = '<span class="spinner"></span> Saving…';
      const payload = {};
      all('[data-setting]').forEach(inp => {
        const key = inp.dataset.setting;
        const val = inp.value.trim();
        if (key === 'opencode.allowed_models') {
          const norm = parseModelList(val).join(',');
          if (norm !== parseModelList(s[key] || '').join(',')) payload[key] = norm;
        } else {
          const orig = s[key] != null ? String(s[key]).trim() : '';
          if (val !== orig) payload[key] = val;
        }
      });
      if (!Object.keys(payload).length) {
        toast('No changes to save');
        btn.disabled = false; btn.textContent = 'Save settings';
        return;
      }
      try { const res = await api('/api/settings', { method: 'PUT', body: JSON.stringify({ settings: payload }) }); toast('Saved ' + res.updated.length + ' setting' + (res.updated.length === 1 ? '' : 's'), 'ok'); render(); }
      catch (e) { toastErr(e); btn.disabled = false; btn.textContent = 'Save settings'; }
    });
    el('st-reload').addEventListener('click', () => render());
  }

  // ---------------- diagnostics ----------------
  async function renderDiagnostics(view) {
    const data = await api('/api/diagnostics');
    const deps = data.dependencies || [];
    const depCards = deps.map(d => '<div class="dep-card"><div><div class="dep-name">' + h(d.name) + '</div><div class="dep-version">' + h(d.version || (d.details && (d.details.error || d.details.stderr)) || 'not found') + '</div></div>' + chip(d.status === 'ok' ? 'completed' : 'failed', d.status) + '</div>').join('');
    const res = data.resources || {};
    const yt = data.youtube_status || {};
    const paths = data.paths || {};
    const gpu = res.gpu;
    const kv = Object.entries(paths).map(([k, v]) => '<dt>' + h(k) + '</dt><dd class="mono">' + h(v) + '</dd>').join('');
    view.innerHTML =
      '<div class="grid cols-2" style="align-items:start">' +
        '<div class="card"><div class="card-title"><span>System dependencies</span><button class="btn tiny-btn" id="dg-refresh">Re-check</button></div><div class="grid" style="gap:8px">' + depCards + '</div></div>' +
        '<div class="detail-panel">' +
          '<div class="card"><div class="card-title">Resources</div><dl class="kv">' +
            '<dt>CPU load (1m)</dt><dd>' + h(res.cpu_load_1m != null ? Number(res.cpu_load_1m).toFixed(2) : '—') + '</dd>' +
            '<dt>Memory</dt><dd>' + (res.memory_available_mb != null ? (res.memory_available_mb / 1024).toFixed(1) + ' GB free of ' + (res.memory_total_mb / 1024).toFixed(1) + ' GB' : '—') + '</dd>' +
            '<dt>Disk</dt><dd>' + (res.disk_free_gb != null ? Number(res.disk_free_gb).toFixed(1) + ' GB free of ' + Number(res.disk_total_gb).toFixed(1) + ' GB' : '—') + '</dd>' +
            '<dt>GPU</dt><dd>' + (gpu && gpu.name ? h(gpu.name) + ' · ' + (gpu.vram_used_mb != null ? Math.round(gpu.vram_used_mb) + ' / ' + Math.round(gpu.vram_total_mb || 0) + ' MB VRAM' : '') + (gpu.utilization_pct != null ? ' · ' + gpu.utilization_pct + '% util' : '') + (gpu.temperature_c != null ? ' · ' + gpu.temperature_c + '°C' : '') : 'not detected') + '</dd>' +
            '<dt>Daemon</dt><dd>pid ' + h(data.daemon.pid) + ' · port ' + h(data.daemon.port) + ' · up ' + h(fmtDur(data.daemon.uptime_seconds * 1000)) + '</dd>' +
          '</dl></div>' +
          '<div class="card"><div class="card-title"><span>YouTube OAuth</span>' + chip(yt.connected ? 'completed' : 'waiting_approval', yt.connected ? 'connected' : 'not connected') + '</div>' +
            '<dl class="kv"><dt>Client secret</dt><dd>' + (yt.client_secret_present ? 'present' : 'missing — set youtube.client_secret_path in Settings') + '</dd><dt>Refresh token</dt><dd>' + (yt.has_refresh_token ? 'stored' : 'none') + '</dd><dt>Token expires</dt><dd>' + (yt.expires_at ? new Date(yt.expires_at * 1000).toLocaleString() : '—') + '</dd><dt>Redirect URI</dt><dd class="mono">' + h(yt.redirect_uri) + '</dd></dl>' +
            '<div class="row" style="margin-top:12px">' + (yt.connected ? '<button class="btn small danger" id="yt-disconnect">Disconnect</button>' : '<button class="btn small primary" id="yt-connect" ' + (yt.client_secret_present ? '' : 'disabled') + '>Connect YouTube</button>') + '<span class="muted tiny">Tokens are stored in credentials/youtube_oauth.json with 0600 permissions.</span></div>' +
            '<div id="yt-flow" style="margin-top:10px"></div></div>' +
          '<div class="card"><div class="card-title">Hermes / WhatsApp <span class="chip ' + (data.hermes_capabilities && data.hermes_capabilities.transport_send_supported ? 'accent' : 'warn') + '">' + h(data.hermes_capabilities && data.hermes_capabilities.installed ? 'transport only' : 'not detected') + '</span></div>' +
            '<div class="muted" style="font-size:12.5px;margin-bottom:8px">Targets discovered via <span class="mono">hermes send --list whatsapp</span>: ' + ((data.hermes_targets || []).length ? (data.hermes_targets || []).map(t => '<span class="tag">' + h(t) + '</span>').join(' ') : '<span class="muted">none</span>') + '</div>' +
            (() => {
              const hc = data.hermes_capabilities || {};
              const lines = [
                'CLI installed: ' + (hc.installed ? 'yes' + (hc.version ? ' (' + hc.version + ')' : '') : 'no'),
                'Transport send flags verified: ' + (hc.transport_send_supported ? (hc.send_flags || []).join(', ') : 'not verified'),
                'Inbound bridge plugin installed: ' + (hc.inbound_bridge_installed ? 'yes' : 'no — user-approved install required'),
              ].concat((hc.notes || []).map(n => '• ' + n));
              return '<div class="muted tiny" style="margin-bottom:8px;line-height:1.5">' + lines.map(l => h(l)).join('<br>') + '</div>';
            })() +
            '<div class="row"><input class="input sm" id="hermes-test-target" style="max-width:280px" placeholder="whatsapp:…" value="' + h((data.hermes_targets || [])[0] || '') + '" /><button class="btn small" id="hermes-test">Send test notification</button></div>' +
            '<div class="muted tiny" style="margin-top:8px">Outbound works with the transport-only <span class="mono">hermes send</span>. Inbound commands require the user-approved Hermes plugin in <span class="mono">packaging/</span> (not installed automatically).</div></div>' +
          '<div class="card"><div class="card-title">Maintenance</div><div class="row"><button class="btn small" id="dg-backup">⛁ Backup database</button><button class="btn small" id="dg-cleanup">⌫ Clean stale temp files</button><span class="muted tiny">Backups go to <span class="mono">' + h(paths.backups_dir || '') + '</span></span></div></div>' +
          '<div class="card"><div class="card-title">Paths</div><dl class="kv">' + kv + '</dl></div>' +
        '</div>' +
      '</div>';

    el('dg-refresh').addEventListener('click', async () => { try { await api('/api/diagnostics/refresh', { method: 'POST', body: '{}' }); toast('Dependencies re-checked', 'ok'); render(); } catch (e) { toastErr(e); } });
    const ytc = el('yt-connect');
    if (ytc) ytc.addEventListener('click', async () => {
      try {
        const res = await api('/api/diagnostics/youtube/connect', { method: 'POST', body: '{}' });
        el('yt-flow').innerHTML = '<div class="banner warn"><strong>Complete consent in your browser</strong> (link expires in 5 minutes):<br><a class="link" target="_blank" rel="noopener" href="' + h(res.auth_url) + '">' + h(res.auth_url) + '</a><br><span class="muted tiny">The daemon is listening on 127.0.0.1:47822 for the callback. Refresh this page after consent.</span></div>';
        window.open(res.auth_url, '_blank', 'noopener');
      } catch (e) { toastErr(e); }
    });
    const ytd = el('yt-disconnect');
    if (ytd) ytd.addEventListener('click', async () => { if (!confirm('Remove the stored YouTube OAuth token?')) return; try { await api('/api/diagnostics/youtube/disconnect', { method: 'POST', body: '{}' }); toast('YouTube disconnected', 'ok'); render(); } catch (e) { toastErr(e); } });
    el('hermes-test').addEventListener('click', async () => {
      const btn = el('hermes-test'); btn.disabled = true;
      try { await api('/api/hermes/test', { method: 'POST', body: JSON.stringify({ target: el('hermes-test-target').value.trim() }) }); toast('Test notification sent', 'ok'); }
      catch (e) { toastErr(e); }
      btn.disabled = false;
    });
    el('dg-backup').addEventListener('click', async () => { try { const r = await api('/api/backup', { method: 'POST', body: '{}' }); toast('Backup created: ' + r.backup + ' (' + fmtBytes(r.size) + ')', 'ok'); } catch (e) { toastErr(e); } });
    el('dg-cleanup').addEventListener('click', async () => { try { const r = await api('/api/maintenance/cleanup', { method: 'POST', body: '{}' }); toast('Removed ' + r.removed_dirs + ' temp dirs, freed ' + fmtBytes(r.freed_bytes), 'ok'); } catch (e) { toastErr(e); } });
  }

  // ---------------- boot ----------------
  async function pollHealth() {
    try {
      const resp = await fetch('/api/health');
      if (!resp.ok) throw new Error('bad');
      const data = await resp.json();
      el('daemon-pill').className = 'daemon-pill ok';
      el('daemon-pill').innerHTML = '<span class="dot"></span><span>Daemon v' + h(data.version) + ' · :' + h(data.port) + '</span>';
    } catch (e) {
      el('daemon-pill').className = 'daemon-pill bad';
      el('daemon-pill').innerHTML = '<span class="dot"></span><span>Daemon unreachable</span>';
    }
  }

  el('new-job-btn').addEventListener('click', openNewJob);
  el('refresh-btn').addEventListener('click', () => { refresh(); toast('Refreshed'); });
  window.addEventListener('hashchange', route);
  window.addEventListener('beforeunload', stopPolling);

  pollHealth();
  setInterval(pollHealth, 15000);
  if (!location.hash) location.hash = '#/dashboard';
  route();
})();
