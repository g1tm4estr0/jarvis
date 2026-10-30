// ui/src/client/HttpJarvisClient.js
import { JarvisClient } from './JarvisClient.js';

const nowIso = () => new Date().toISOString();
const POST_WAKE_STATES = new Set(['WakeConfirmed', 'CapturingQuery', 'Finalizing']);
const RESET_PARTIAL_STATES = new Set(['Disabled', 'Standby', 'SpeechDetected', 'WakeScanning', 'DeviceError']);
const TERMINAL_REQUEST_STATES = new Set(['Completed', 'Cancelled', 'Failed', 'Expired']);

function readBootstrapToken() {
  if (typeof window.__JARVIS_UI_TOKEN__ === 'string' && window.__JARVIS_UI_TOKEN__.trim()) {
    return window.__JARVIS_UI_TOKEN__.trim();
  }
  const meta = document.querySelector('meta[name="jarvis-ui-token"]');
  return meta?.getAttribute('content')?.trim() || '';
}

export class HttpJarvisClient extends JarvisClient {
  constructor() {
    super();
    this.listeners = new Set();
    this.token = readBootstrapToken();
    this.ws = null;
    this.reconnectTimer = 0;
    this.backoffMs = 500;
    this.destroyed = false;
    this.lastSeq = null;
    this.startedAtMs = Date.now();
    this.uptimeTimer = window.setInterval(() => this.tickUptime(), 1000);

    this.state = {
      speechState: 'Standby',
      signalLevel: null,
      simulated: false,
      trainingMode: false,
      lastWake: null,
      partialTranscript: null,
      connection: { status: 'connecting', label: 'Подключение к ядру…' },
      transcript: [],
      approvals: [],
      tasks: [],
      services: [
        { name: 'llama-server', online: false, detail: '' },
        { name: 'SearXNG', online: false, detail: '' },
        { name: 'Telegram', online: false, detail: '' },
      ],
      session: { requests: 0, averageSeconds: 0.0, uptime: '00:00:00' },
      activeRequest: false,
      activeRequestId: null,
      lastSystemNotice: null,
    };

    this.initialize();
  }

  getSnapshot() { return this.state; }

  subscribe(listener) {
    this.listeners.add(listener);
    listener(this.state);
    return () => this.listeners.delete(listener);
  }

  emit() {
    this.listeners.forEach((listener) => listener(this.state));
  }

  setState(patch) {
    this.state = { ...this.state, ...patch };
    this.emit();
  }

  authHeaders(extra = {}) {
    const token = this.token || readBootstrapToken();
    this.token = token;
    return {
      'Content-Type': 'application/json',
      'X-Ui-Token': token,
      Authorization: `Bearer ${token}`,
      ...extra,
    };
  }

  async initialize() {
    await this.syncStateFromServer();
    this.connectWebSocket();
  }

  /**
   * Запрашивает снимок GET /api/state при старте, после переподключения или Lagged (п. 2 `6.5.md`).
   */
  async syncStateFromServer() {
    try {
      const res = await fetch('/api/state', {
        method: 'GET',
        headers: this.authHeaders(),
        cache: 'no-store',
      });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const snap = await res.json();
      this.lastSeq = typeof snap.seq === 'number' ? snap.seq : 0;

      const approvals = (snap.pending_approvals || []).map((card) => this.mapApprovalCard(card));
      const tasks = (snap.jobs || []).map((job) => ({
        id: job.job_id,
        title: job.title,
        detail: `${job.status} · ${job.detail}`,
        progress: Number(job.progress_percent ?? 0),
      }));
      const services = (snap.services || []).map((svc) => ({
        name: svc.name,
        online: Boolean(svc.online),
        detail: svc.detail || '',
      }));

      let transcript = [...this.state.transcript];
      if (snap.active_request) {
        const req = snap.active_request;
        if (req.user_text && !transcript.some((m) => m.requestId === req.request_id && m.role === 'user')) {
          transcript.push({
            id: `u-${req.request_id}`,
            requestId: req.request_id,
            role: 'user',
            text: req.user_text,
            time: nowIso(),
          });
        }
        if (req.accumulated_response) {
          transcript = this.upsertAssistantTranscript(transcript, {
            request: req.request_id,
            text: req.accumulated_response,
            verification_state: req.verification_state || 'Unverified',
            speech_policy: req.speech_policy || 'TextOnly',
            sources: req.sources || [],
            streaming: true,
            replaceText: true,
          });
        }
      }

      this.setState({
        speechState: snap.voice_state || 'Standby',
        trainingMode: Boolean(snap.training_mode_active || snap.voice_state === 'Training'),
        lastWake: snap.last_wake || null,
        partialTranscript: snap.partial_transcript || null,
        activeRequest: Boolean(snap.active_request),
        activeRequestId: snap.active_request?.request_id || null,
        approvals,
        tasks,
        services,
        transcript,
        connection: { status: 'connected', label: 'Ядро Jarvis (127.0.0.1:8765)' },
      });
    } catch {
      this.setState({
        connection: { status: 'disconnected', label: 'Нет связи с jarvis.exe' },
      });
    }
  }

  connectWebSocket() {
    if (this.destroyed) return;
    window.clearTimeout(this.reconnectTimer);
    const token = this.token || readBootstrapToken();
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const wsUrl = `${proto}//${window.location.host}/ws?token=${encodeURIComponent(token)}`;

    try {
      const ws = new WebSocket(wsUrl);
      this.ws = ws;

      ws.addEventListener('open', () => {
        this.backoffMs = 500;
        this.setState({
          connection: { status: 'connected', label: 'Ядро Jarvis (WebSocket)' },
        });
      });

      ws.addEventListener('message', (event) => {
        try {
          const packet = JSON.parse(event.data);
          this.handleWsEnvelope(packet);
        } catch { /* ignore malformed frame */ }
      });

      ws.addEventListener('close', () => {
        if (this.destroyed) return;
        this.setState({
          connection: { status: 'disconnected', label: 'Переподключение к ядру…' },
        });
        this.scheduleReconnect();
      });

      ws.addEventListener('error', () => {
        ws.close();
      });
    } catch {
      this.scheduleReconnect();
    }
  }

  scheduleReconnect() {
    if (this.destroyed) return;
    const delay = this.backoffMs;
    this.backoffMs = Math.min(8000, Math.round(this.backoffMs * 1.7));
    this.reconnectTimer = window.setTimeout(async () => {
      await this.syncStateFromServer();
      this.connectWebSocket();
    }, delay);
  }

  handleWsEnvelope(envelope) {
    if (!envelope || envelope.v !== 1 || typeof envelope.seq !== 'number') return;

    // Если обнаружен пропуск seq или сигнал ws_lagged — запрашиваем /api/state и продолжаем с нового seq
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
      const nextState = data.state || 'Standby';
      const clearPartial = RESET_PARTIAL_STATES.has(nextState);
      this.setState({
        speechState: nextState,
        trainingMode: nextState === 'Training',
        partialTranscript: clearPartial ? null : this.state.partialTranscript,
      });
    } else if (type === 'wake_detected') {
      this.setState({
        lastWake: {
          voice_session: data.voice_session,
          source: data.source,
          detected_at: nowIso(),
        },
      });
    } else if (type === 'partial_transcript') {
      const wakeMatches = this.state.lastWake?.voice_session === data.voice_session;
      if (!wakeMatches && !POST_WAKE_STATES.has(this.state.speechState)) return;
      this.setState({ partialTranscript: data.text || '' });
    } else if (type === 'request_accepted') {
      this.setState({
        activeRequest: true,
        activeRequestId: data.request,
      });
    } else if (type === 'request_state') {
      const isTerminal = TERMINAL_REQUEST_STATES.has(data.state);
      const transcript = isTerminal
        ? this.state.transcript.map((m) =>
            m.requestId === data.request ? { ...m, streaming: false, finalState: data.state } : m
          )
        : this.state.transcript;
      this.setState({
        transcript,
        activeRequest: isTerminal ? false : true,
        activeRequestId: isTerminal ? null : data.request,
        speechState: isTerminal && this.state.speechState === 'Thinking' ? 'Standby' : this.state.speechState,
      });
    } else if (type === 'response_segment') {
      const transcript = this.upsertAssistantTranscript(this.state.transcript, {
        request: data.request,
        text: data.text || '',
        verification_state: data.verification_state || 'Unverified',
        speech_policy: data.speech_policy || 'TextOnly',
        sources: data.sources || [],
        streaming: true,
        replaceText: false,
      });
      this.setState({ transcript });
    } else if (type === 'approval_requested') {
      const card = data.card
        ? this.mapApprovalCard(data.card)
        : {
            id: data.operation,
            title: 'Подтверждение операции',
            detail: data.summary || '',
            source: 'Безопасность',
            nonce: '',
            preview: { effect_summary: data.summary || '' },
            expiresAt: '',
          };
      const approvals = this.state.approvals.filter((a) => a.id !== card.id).concat(card);
      this.setState({ approvals });
    } else if (type === 'operation_result') {
      const approvals = this.state.approvals.filter((a) => a.id !== data.operation);
      this.setState({ approvals });
    } else if (type === 'system') {
      this.setState({ lastSystemNotice: data });
    }
  }

  mapApprovalCard(card) {
    const preview = card.preview || {};
    return {
      id: card.operation_id,
      title: `${card.tool_id} (v${card.tool_version || '1.0'})`,
      detail: preview.effect_summary || card.summary || '',
      source: card.tool_id || 'Навык',
      nonce: card.nonce || '',
      expiresAt: card.expires_at || '',
      preview: {
        recipient: preview.recipient || null,
        targetPath: preview.target_path || null,
        diffPreview: preview.diff_preview || null,
        scheduledTime: preview.scheduled_time || null,
        timezone: preview.timezone || null,
        effectSummary: preview.effect_summary || card.summary || '',
      },
    };
  }

  upsertAssistantTranscript(list, seg) {
    const idx = list.findIndex((m) => m.role === 'assistant' && m.requestId === seg.request);
    if (idx === -1) {
      return [
        ...list,
        {
          id: `a-${seg.request}`,
          requestId: seg.request,
          role: 'assistant',
          text: seg.text,
          time: nowIso(),
          streaming: seg.streaming,
          verificationState: seg.verification_state,
          speechPolicy: seg.speech_policy,
          sources: seg.sources || [],
        },
      ];
    }
    const copy = [...list];
    const prev = copy[idx];
    const combinedText = seg.replaceText
      ? seg.text
      : prev.text
      ? `${prev.text} ${seg.text}`
      : seg.text;
    copy[idx] = {
      ...prev,
      text: combinedText,
      streaming: seg.streaming,
      verificationState: seg.verification_state || prev.verificationState,
      speechPolicy: seg.speech_policy || prev.speechPolicy,
      sources: seg.sources?.length ? seg.sources : prev.sources || [],
    };
    return copy;
  }

  async sendText(rawText) {
    const text = String(rawText || '').trim();
    if (!text) return;
    const tempUserId = crypto.randomUUID();
    this.setState({
      transcript: [...this.state.transcript, { id: tempUserId, role: 'user', text, time: nowIso() }],
      activeRequest: true,
      session: { ...this.state.session, requests: this.state.session.requests + 1 },
    });

    try {
      const res = await fetch('/api/message', {
        method: 'POST',
        headers: this.authHeaders(),
        body: JSON.stringify({ text }),
      });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const body = await res.json();
      const transcript = this.state.transcript.map((m) =>
        m.id === tempUserId ? { ...m, requestId: body.request_id } : m
      );
      this.setState({
        transcript,
        activeRequest: true,
        activeRequestId: body.request_id,
      });
    } catch (err) {
      this.setState({
        activeRequest: false,
        lastSystemNotice: { level: 'Error', message: `Ошибка отправки: ${err.message}` },
      });
    }
  }

  /**
   * Кнопка «Стоп» работает всегда и не ждёт ответа LLM (п. 2 и п. 4 `6.5.md`).
   */
  async cancel() {
    const payload = this.state.activeRequestId ? { request_id: this.state.activeRequestId } : {};
    this.setState({
      activeRequest: false,
      activeRequestId: null,
      partialTranscript: null,
    });
    try {
      await fetch('/api/cancel', {
        method: 'POST',
        headers: this.authHeaders(),
        body: JSON.stringify(payload),
      });
    } catch { /* cancel is best-effort if server is unreachable */ }
  }

  async respondApproval(operationId, approved) {
    const card = this.state.approvals.find((a) => a.id === operationId);
    if (!card) return;
    const vote = approved ? 'Approve' : 'Reject';
    try {
      const res = await fetch('/api/approval', {
        method: 'POST',
        headers: this.authHeaders(),
        body: JSON.stringify({
          operation_id: operationId,
          vote,
          nonce: card.nonce || '',
        }),
      });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      this.setState({
        approvals: this.state.approvals.filter((a) => a.id !== operationId),
      });
    } catch (err) {
      this.setState({
        lastSystemNotice: { level: 'Warn', message: `Подтверждение отклонено: ${err.message}` },
      });
      await this.syncStateFromServer();
    }
  }

  async toggleTraining() {
    const nextActive = !this.state.trainingMode;
    try {
      const res = await fetch('/api/training', {
        method: 'POST',
        headers: this.authHeaders(),
        body: JSON.stringify({ active: nextActive }),
      });
      if (res.ok) {
        const snap = await res.json();
        this.setState({
          speechState: snap.voice_state || (nextActive ? 'Training' : 'Standby'),
          trainingMode: Boolean(snap.training_mode_active),
        });
      }
    } catch { /* ignore if offline */ }
  }

  pushToTalk(_pressed) {
    // По Ядру §1 и п. 4 `6.5.md` активация голоса идёт без кнопок по слову «Джарвис»;
    // единственное место, где запись голоса запускается кнопкой, — режим Training.
  }

  setManualState(speechState, signalLevel) {
    this.setState({ speechState, signalLevel, simulated: true });
  }

  clearManualState() {
    this.setState({ speechState: 'Standby', signalLevel: null, simulated: false });
  }

  tickUptime() {
    const totalSec = Math.max(0, Math.floor((Date.now() - this.startedAtMs) / 1000));
    const hh = String(Math.floor(totalSec / 3600)).padStart(2, '0');
    const mm = String(Math.floor((totalSec % 3600) / 60)).padStart(2, '0');
    const ss = String(totalSec % 60).padStart(2, '0');
    this.state = {
      ...this.state,
      session: { ...this.state.session, uptime: `${hh}:${mm}:${ss}` },
    };
    this.emit();
  }

  destroy() {
    this.destroyed = true;
    window.clearTimeout(this.reconnectTimer);
    window.clearInterval(this.uptimeTimer);
    this.ws?.close();
    this.listeners.clear();
  }
}