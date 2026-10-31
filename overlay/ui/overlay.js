// overlay/ui/overlay.js
const POST_WAKE_STATES = new Set(['WakeConfirmed', 'CapturingQuery', 'Finalizing']);
const RESET_PARTIAL_STATES = new Set(['Disabled', 'Standby', 'SpeechDetected', 'WakeScanning', 'DeviceError']);
const TERMINAL_REQUEST_STATES = new Set(['Completed', 'Cancelled', 'Failed', 'Expired']);

function getTauriInvoke() {
  return window.__TAURI__?.core?.invoke || null;
}

function getTauriCurrentWindow() {
  return window.__TAURI__?.window?.getCurrentWindow?.() || null;
}

export class OverlayHudController {
  constructor() {
    this.apiBaseUrl = 'http://127.0.0.1:8765';
    this.wsUrl = 'ws://127.0.0.1:8765/ws';
    this.token = '';
    this.opaqueFallback = false;
    this.ws = null;
    this.lastSeq = null;
    this.backoffMs = 500;
    this.reconnectTimer = 0;

    this.state = {
      voiceState: 'Standby',
      lastWakeSession: null,
      partialTranscript: null,
      activeRequest: false,
      activeRequestId: null,
      requestStateLabel: '',
      responseText: '',
      verificationState: 'Unverified',
      sources: [],
      approvals: [],
      connected: false,
      trainingMode: false,
      clickThrough: true,
      manualPinned: false,
      collapsed: false,
    };

    this.bindDom();
    this.bootstrap();
  }

  bindDom() {
    this.bodyEl = document.getElementById('overlay-body');
    this.dragHandleEl = document.getElementById('hud-drag-handle');
    this.collapsibleBodyEl = document.getElementById('hud-collapsible-body');
    this.voiceLabelEl = document.getElementById('voice-label');
    this.clickBadgeEl = document.getElementById('click-mode-badge');
    this.collapseBtn = document.getElementById('btn-collapse');
    this.stopBtn = document.getElementById('btn-stop');
    this.retryBtn = document.getElementById('btn-retry');
    this.quickAskForm = document.getElementById('quick-ask-form');
    this.quickAskInput = document.getElementById('quick-ask-input');
    this.connBannerEl = document.getElementById('connection-banner');
    this.connTextEl = document.getElementById('connection-text');
    this.partialBoxEl = document.getElementById('partial-box');
    this.partialTextEl = document.getElementById('partial-text');
    this.responseBoxEl = document.getElementById('response-box');
    this.responseTextEl = document.getElementById('response-text');
    this.verificationBadgeEl = document.getElementById('verification-badge');
    this.requestStateLabelEl = document.getElementById('request-state-label');
    this.sourcesListEl = document.getElementById('sources-list');
    this.approvalsContainerEl = document.getElementById('approvals-container');

    this.stopBtn?.addEventListener('click', () => this.cancelActive());
    this.retryBtn?.addEventListener('click', () => this.reconnectNow());
    this.clickBadgeEl?.addEventListener('click', () => this.toggleManualPinFromUi());
    this.collapseBtn?.addEventListener('click', () => {
      this.state.collapsed = !this.state.collapsed;
      this.renderAndSyncInteractivity();
    });

    // Перетаскивание окна за шапку (когда оверлей интерактивен)
    this.dragHandleEl?.addEventListener('mousedown', (e) => {
      if (e.target.closest('button') || e.target.closest('input')) return;
      getTauriCurrentWindow()?.startDragging?.();
    });

    this.quickAskForm?.addEventListener('submit', async (e) => {
      e.preventDefault();
      const text = (this.quickAskInput?.value || '').trim();
      if (!text) return;
      this.quickAskInput.value = '';
      await this.sendQuickText(text);
    });
  }

  onExternalManualPinChanged(pinned) {
    this.state.manualPinned = Boolean(pinned);
    this.state.clickThrough = !this.state.manualPinned;
    this.renderAndSyncInteractivity();
    if (this.state.manualPinned) {
      this.quickAskInput?.focus();
    }
  }

  async toggleManualPinFromUi() {
    const invoke = getTauriInvoke();
    const nextPin = !this.state.manualPinned;
    this.state.manualPinned = nextPin;
    if (invoke) {
      try {
        await invoke('set_overlay_interactive', { interactive: nextPin });
      } catch { /* ignore */ }
    }
    this.renderAndSyncInteractivity();
  }

  async sendQuickText(text) {
    this.state.activeRequest = true;
    this.state.responseText = '…';
    this.renderAndSyncInteractivity();
    try {
      const res = await fetch(`${this.apiBaseUrl}/api/message`, {
        method: 'POST',
        headers: this.authHeaders(),
        body: JSON.stringify({ text }),
      });
      if (res.ok) {
        const body = await res.json();
        this.state.activeRequestId = body.request_id;
      } else {
        this.state.activeRequest = false;
      }
    } catch {
      this.state.activeRequest = false;
    }
    this.renderAndSyncInteractivity();
  }

  async bootstrap() {
    await this.refreshBootstrapFromTauri();
    await this.syncStateFromServer();
    this.connectWebSocket();
  }

  async refreshBootstrapFromTauri() {
    const invoke = getTauriInvoke();
    if (!invoke) {
      const meta = document.querySelector('meta[name="jarvis-ui-token"]');
      this.token = meta?.getAttribute('content')?.trim() || '';
      return;
    }
    try {
      const boot = await invoke('get_overlay_bootstrap');
      if (boot.api_base_url) this.apiBaseUrl = boot.api_base_url;
      if (boot.ws_url) this.wsUrl = boot.ws_url;
      if (boot.ui_token) this.token = boot.ui_token;
      this.opaqueFallback = Boolean(boot.opaque_fallback);
      this.bodyEl?.classList.toggle('opaque-fallback', this.opaqueFallback);
    } catch { /* ignore */ }
  }

  authHeaders() {
    return {
      'Content-Type': 'application/json',
      'X-Ui-Token': this.token,
      Authorization: `Bearer ${this.token}`,
    };
  }

  async syncStateFromServer() {
    if (!this.token) {
      await this.refreshBootstrapFromTauri();
    }
    try {
      const res = await fetch(`${this.apiBaseUrl}/api/state`, {
        method: 'GET',
        headers: this.authHeaders(),
        cache: 'no-store',
      });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const snap = await res.json();
      this.lastSeq = typeof snap.seq === 'number' ? snap.seq : 0;

      const activeReq = snap.active_request || null;
      this.state = {
        ...this.state,
        connected: true,
        voiceState: snap.voice_state || 'Standby',
        trainingMode: Boolean(snap.training_mode_active || snap.voice_state === 'Training'),
        lastWakeSession: snap.last_wake?.voice_session || null,
        partialTranscript: snap.partial_transcript || null,
        activeRequest: Boolean(activeReq),
        activeRequestId: activeReq?.request_id || null,
        requestStateLabel: activeReq?.state || '',
        responseText: activeReq?.accumulated_response || this.state.responseText,
        verificationState: activeReq?.verification_state || this.state.verificationState,
        sources: activeReq?.sources || this.state.sources,
        approvals: snap.pending_approvals || [],
      };
      this.renderAndSyncInteractivity();
    } catch {
      this.state = { ...this.state, connected: false };
      this.renderAndSyncInteractivity();
    }
  }

  connectWebSocket() {
    window.clearTimeout(this.reconnectTimer);
    const fullWsUrl = `${this.wsUrl}?token=${encodeURIComponent(this.token)}`;
    try {
      const ws = new WebSocket(fullWsUrl);
      this.ws = ws;

      ws.addEventListener('open', () => {
        this.backoffMs = 500;
        this.state = { ...this.state, connected: true };
        this.renderAndSyncInteractivity();
      });

      ws.addEventListener('message', (event) => {
        try {
          const envelope = JSON.parse(event.data);
          this.handleWsEnvelope(envelope);
        } catch { /* ignore malformed JSON */ }
      });

      ws.addEventListener('close', () => {
        this.state = { ...this.state, connected: false };
        this.renderAndSyncInteractivity();
        this.scheduleReconnect();
      });

      ws.addEventListener('error', () => ws.close());
    } catch {
      this.scheduleReconnect();
    }
  }

  scheduleReconnect() {
    const delay = this.backoffMs;
    this.backoffMs = Math.min(8000, Math.round(this.backoffMs * 1.7));
    this.reconnectTimer = window.setTimeout(async () => {
      await this.refreshBootstrapFromTauri();
      await this.syncStateFromServer();
      this.connectWebSocket();
    }, delay);
  }

  async reconnectNow() {
    this.backoffMs = 500;
    window.clearTimeout(this.reconnectTimer);
    this.ws?.close();
    await this.refreshBootstrapFromTauri();
    await this.syncStateFromServer();
    this.connectWebSocket();
  }

  handleWsEnvelope(envelope) {
    if (!envelope || envelope.v !== 1 || typeof envelope.seq !== 'number') return;

    if (
      (this.lastSeq !== null && envelope.seq > this.lastSeq + 1) ||
      (envelope.type === 'system' && String(envelope.data?.message || '').startsWith('ws_lagged:'))
    ) {
      this.lastSeq = envelope.seq;
      this.syncStateFromServer();
      return;
    }
    this.lastSeq = envelope.seq;

    const { type, data } = envelope;
    if (type === 'voice_state') {
      const next = data.state || 'Standby';
      this.state.voiceState = next;
      this.state.trainingMode = next === 'Training';
      if (RESET_PARTIAL_STATES.has(next)) {
        this.state.partialTranscript = null;
      }
    } else if (type === 'wake_detected') {
      this.state.lastWakeSession = data.voice_session;
    } else if (type === 'partial_transcript') {
      const allowed =
        this.state.lastWakeSession === data.voice_session ||
        POST_WAKE_STATES.has(this.state.voiceState);
      if (allowed) {
        this.state.partialTranscript = data.text || '';
      }
    } else if (type === 'request_accepted') {
      this.state.activeRequest = true;
      this.state.activeRequestId = data.request;
      this.state.responseText = '';
      this.state.sources = [];
    } else if (type === 'request_state') {
      const terminal = TERMINAL_REQUEST_STATES.has(data.state);
      this.state.requestStateLabel = data.state || '';
      this.state.activeRequest = !terminal;
      if (terminal) this.state.activeRequestId = null;
    } else if (type === 'response_segment') {
      this.state.responseText = this.state.responseText && this.state.responseText !== '…'
        ? `${this.state.responseText} ${data.text || ''}`
        : data.text || '';
      this.state.verificationState = data.verification_state || 'Unverified';
      if (Array.isArray(data.sources) && data.sources.length > 0) {
        this.state.sources = data.sources;
      }
    } else if (type === 'approval_requested') {
      const card = data.card || {
        operation_id: data.operation,
        tool_id: 'skill',
        tool_version: '1.0',
        summary: data.summary || '',
        nonce: '',
        preview: { effect_summary: data.summary || '' },
      };
      this.state.approvals = this.state.approvals
        .filter((a) => a.operation_id !== card.operation_id)
        .concat(card);
    } else if (type === 'operation_result') {
      this.state.approvals = this.state.approvals.filter((a) => a.operation_id !== data.operation);
    }

    this.renderAndSyncInteractivity();
  }

  async cancelActive() {
    const payload = this.state.activeRequestId ? { request_id: this.state.activeRequestId } : {};
    this.state.activeRequest = false;
    this.state.activeRequestId = null;
    this.state.partialTranscript = null;
    this.renderAndSyncInteractivity();
    try {
      await fetch(`${this.apiBaseUrl}/api/cancel`, {
        method: 'POST',
        headers: this.authHeaders(),
        body: JSON.stringify(payload),
      });
    } catch { /* best effort */ }
  }

  async submitApproval(operationId, nonce, vote) {
    try {
      const res = await fetch(`${this.apiBaseUrl}/api/approval`, {
        method: 'POST',
        headers: this.authHeaders(),
        body: JSON.stringify({ operation_id: operationId, vote, nonce }),
      });
      if (res.ok) {
        this.state.approvals = this.state.approvals.filter((a) => a.operation_id !== operationId);
        this.renderAndSyncInteractivity();
      } else {
        await this.syncStateFromServer();
      }
    } catch {
      await this.syncStateFromServer();
    }
  }

  async renderAndSyncInteractivity() {
    const s = this.state;
    if (this.bodyEl) {
      const cls = [
        'overlay-root',
        `state-${s.voiceState}`,
        this.opaqueFallback ? 'opaque-fallback' : '',
        s.manualPinned ? 'manual-pinned' : '',
      ]
        .filter(Boolean)
        .join(' ');
      this.bodyEl.className = cls;
    }
    if (this.voiceLabelEl) {
      this.voiceLabelEl.textContent = s.voiceState;
    }
    this.collapsibleBodyEl?.classList.toggle('hidden', s.collapsed);
    if (this.collapseBtn) {
      this.collapseBtn.textContent = s.collapsed ? '+' : '–';
    }

    this.connBannerEl?.classList.toggle('hidden', s.connected);
    if (!s.connected && this.connTextEl) {
      this.connTextEl.textContent = 'Нет связи с jarvis.exe — переподключение…';
    }

    const invoke = getTauriInvoke();
    let ignoreCursor = !s.manualPinned;
    if (invoke) {
      try {
        ignoreCursor = await invoke('sync_interactivity_from_state', {
          summary: {
            voice_state: s.voiceState,
            has_active_request: s.activeRequest,
            pending_approvals_count: s.approvals.length,
            backend_connected: s.connected,
            training_mode_active: s.trainingMode,
          },
        });
      } catch { /* ignore */ }
    }
    this.state.clickThrough = Boolean(ignoreCursor);

    // Поле быстрого вопроса показывается, когда оверлей переведён в ручной интерактивный режим (Alt+J)
    this.quickAskForm?.classList.toggle('hidden', !s.manualPinned);

    if (this.clickBadgeEl) {
      if (s.manualPinned) {
        this.clickBadgeEl.textContent = '📌 Интерактивный (Alt+J)';
      } else if (ignoreCursor) {
        this.clickBadgeEl.textContent = 'Сквозной (Alt+J)';
      } else {
        this.clickBadgeEl.textContent = 'Активен (Alt+J)';
      }
    }

    const hasPartial = Boolean(s.partialTranscript);
    this.partialBoxEl?.classList.toggle('hidden', !hasPartial);
    if (hasPartial && this.partialTextEl) {
      this.partialTextEl.textContent = s.partialTranscript;
    }

    const hasResponse = Boolean(s.responseText || s.activeRequest);
    this.responseBoxEl?.classList.toggle('hidden', !hasResponse);
    if (hasResponse) {
      if (this.responseTextEl) this.responseTextEl.textContent = s.responseText || '…';
      if (this.verificationBadgeEl) {
        this.verificationBadgeEl.textContent = s.verificationState;
        this.verificationBadgeEl.className = `verification-badge verification-${s.verificationState}`;
      }
      if (this.requestStateLabelEl) this.requestStateLabelEl.textContent = s.requestStateLabel;
      if (this.sourcesListEl) {
        this.sourcesListEl.innerHTML = '';
        for (const src of s.sources || []) {
          const li = document.createElement('li');
          const modeNote = src.snippet_only ? ' (сниппет: страница не загружалась)' : ` (${src.fetched_at || 'загружено'})`;
          li.textContent = `${src.final_url}${modeNote}`;
          this.sourcesListEl.appendChild(li);
        }
      }
    }

    if (this.approvalsContainerEl) {
      this.approvalsContainerEl.innerHTML = '';
      for (const card of s.approvals) {
        const div = document.createElement('div');
        div.className = 'approval-card';
        const title = document.createElement('div');
        title.className = 'Approval-title';
        title.textContent = `Подтверждение: ${card.tool_id} (v${card.tool_version || '1.0'})`;
        const detail = document.createElement('div');
        detail.className = 'approval-detail';
        detail.textContent = card.preview?.effect_summary || card.summary || '';
        const btns = document.createElement('div');
        btns.className = 'approval-buttons';

        const okBtn = document.createElement('button');
        okBtn.className = 'btn-approve';
        okBtn.textContent = 'Разрешить';
        okBtn.addEventListener('click', () => this.submitApproval(card.operation_id, card.nonce || '', 'Approve'));

        const noBtn = document.createElement('button');
        noBtn.className = 'btn-reject';
        noBtn.textContent = 'Отклонить';
        noBtn.addEventListener('click', () => this.submitApproval(card.operation_id, card.nonce || '', 'Reject'));

        btns.append(okBtn, noBtn);
        div.append(title, detail, btns);
        this.approvalsContainerEl.appendChild(div);
      }
    }
  }
}

window.addEventListener('DOMContentLoaded', () => {
  window.__JARVIS_OVERLAY__ = new OverlayHudController();
});