const MAX_REQUEST_BYTES = 1024 * 1024;
const MAX_RESPONSE_BYTES = 16 * 1024 * 1024;
const EXAMPLE = {
  schema: {
    modules: [{
      name: 'sample',
      is_package: false,
      functions: [{
        name: 'sample.answer',
        kind: 'Function',
        params: [],
        return_type: 'int',
        docstring: 'A small example represented as schema data.',
      }],
    }],
  },
  extensions: {},
};

const input = document.querySelector('#ir-input');
const generateButton = document.querySelector('#generate');
const cancelButton = document.querySelector('#cancel');
const byteCount = document.querySelector('#byte-count');
const inputError = document.querySelector('#input-error');
const status = document.querySelector('#status');
const message = document.querySelector('#message');
const empty = document.querySelector('#empty');
const artifacts = document.querySelector('#artifacts');
const outputNodes = {
  rust: document.querySelector('#rust-output'),
  analysis: document.querySelector('#analysis-output'),
  report: document.querySelector('#report-output'),
};

input.value = `${JSON.stringify(EXAMPLE, null, 2)}\n`;

let activeController = null;
let waitTimer = null;
let latestArtifacts = null;

function setStatus(state, label) {
  status.dataset.state = state;
  status.textContent = label;
}

function hideMessage() {
  message.hidden = true;
  message.textContent = '';
}

function showMessage(text) {
  message.textContent = text;
  message.hidden = false;
}

function clearArtifacts() {
  latestArtifacts = null;
  artifacts.hidden = true;
  empty.hidden = false;
  for (const node of Object.values(outputNodes)) node.textContent = '';
}

function countInput() {
  const size = new TextEncoder().encode(input.value).byteLength;
  byteCount.textContent = `${size.toLocaleString()} / 1,048,576 bytes`;
  const over = size > MAX_REQUEST_BYTES;
  input.classList.toggle('over-limit', over);
  input.disabled = Boolean(activeController);
  inputError.hidden = !over;
  inputError.textContent = over ? 'This document exceeds the 1 MiB request limit.' : '';
  if (over) setStatus('overlimit', 'Over limit');
  generateButton.disabled = Boolean(activeController) || over;
  return size;
}

function localValidation() {
  if (countInput() > MAX_REQUEST_BYTES) return { state: 'overlimit', message: 'Reduce the document to 1 MiB or less before generating.' };
  let value;
  try {
    value = JSON.parse(input.value);
  } catch (error) {
    return { state: 'invalid', message: `Invalid JSON: ${error.message}` };
  }
  if (!value || typeof value !== 'object' || Array.isArray(value)
      || !Object.hasOwn(value, 'schema')
      || !value.schema || typeof value.schema !== 'object' || !Array.isArray(value.schema.modules)) {
    return { state: 'incomplete', message: 'This document is incomplete. Include schema and schema.modules.' };
  }
  return null;
}

async function readBoundedText(response, signal) {
  const declared = Number(response.headers.get('content-length'));
  if (Number.isFinite(declared) && declared > MAX_RESPONSE_BYTES) {
    void response.body?.cancel().catch(() => {});
    throw new RangeError('The service response exceeds the 16 MiB display limit.');
  }
  if (!response.body) return '';
  const reader = response.body.getReader();
  const chunks = [];
  let size = 0;
  try {
    while (true) {
      if (signal.aborted) throw new DOMException('The operation was aborted.', 'AbortError');
      const { done, value } = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > MAX_RESPONSE_BYTES) {
        void reader.cancel().catch(() => {});
        throw new RangeError('The service response exceeds the 16 MiB display limit.');
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  const joined = new Uint8Array(size);
  let offset = 0;
  for (const chunk of chunks) {
    joined.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return new TextDecoder('utf-8', { fatal: true }).decode(joined);
}

function validSuccess(value) {
  return value && typeof value === 'object'
    && typeof value.rust === 'string'
    && value.analysis && typeof value.analysis === 'object' && !Array.isArray(value.analysis)
    && value.report && typeof value.report === 'object' && !Array.isArray(value.report);
}

function classifyError(code, fallback) {
  if (code === 'invalid_request' || code === 'generation_failed') return ['invalid', fallback];
  if (code === 'request_too_large' || code === 'response_too_large' || code === 'generation_limit_exceeded') return ['overlimit', fallback];
  if (code === 'backend_unavailable') return ['unavailable', fallback];
  if (code === 'queue_full' || code === 'queue_timeout' || code === 'generation_timeout') return ['unavailable', fallback];
  if (code === 'cancelled') return ['idle', 'Generation cancelled.'];
  return ['unavailable', fallback];
}

async function generate() {
  if (activeController) return;
  hideMessage();
  clearArtifacts();
  const invalid = localValidation();
  if (invalid) {
    setStatus(invalid.state, invalid.state === 'incomplete' ? 'Incomplete' : invalid.state === 'overlimit' ? 'Over limit' : 'Invalid');
    showMessage(invalid.message);
    return;
  }

  const controller = new AbortController();
  activeController = controller;
  countInput();
  generateButton.disabled = true;
  cancelButton.hidden = false;
  setStatus('pending', 'Pending');
  waitTimer = window.setTimeout(() => {
    if (activeController === controller) setStatus('queued', 'Waiting for generator');
  }, 500);

  try {
    const response = await fetch('/generate', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: input.value,
      signal: controller.signal,
    });
    const text = await readBoundedText(response, controller.signal);
    let payload;
    try { payload = JSON.parse(text); }
    catch { throw new TypeError('The service returned an unreadable response.'); }
    if (!response.ok) {
      const detail = payload?.error;
      const [state, publicMessage] = classifyError(detail?.code, typeof detail?.message === 'string' ? detail.message : `Generation failed (${response.status}).`);
      setStatus(state, state === 'invalid' ? 'Invalid' : state === 'overlimit' ? 'Over limit' : state === 'idle' ? 'Cancelled' : 'Unavailable');
      showMessage(publicMessage);
      return;
    }
    if (!validSuccess(payload)) throw new TypeError('The service response is missing a fixed artifact.');
    latestArtifacts = payload;
    outputNodes.rust.textContent = payload.rust;
    outputNodes.analysis.textContent = JSON.stringify(payload.analysis, null, 2);
    outputNodes.report.textContent = JSON.stringify(payload.report, null, 2);
    empty.hidden = true;
    artifacts.hidden = false;
    setStatus('success', 'Generated');
  } catch (error) {
    if (controller.signal.aborted || error?.name === 'AbortError') {
      setStatus('idle', 'Cancelled');
      showMessage('Generation cancelled from this page.');
    } else if (error instanceof RangeError) {
      setStatus('overlimit', 'Over limit');
      showMessage(error.message);
    } else if (error instanceof TypeError && /Failed to fetch|Load failed|NetworkError/i.test(error.message)) {
      setStatus('unavailable', 'Unavailable');
      showMessage('The local generator is unavailable. Check that its service is running and try again.');
    } else {
      setStatus('unavailable', 'Unavailable');
      showMessage(error?.message || 'The local generator could not complete this request.');
    }
  } finally {
    window.clearTimeout(waitTimer);
    waitTimer = null;
    if (activeController === controller) activeController = null;
    cancelButton.hidden = true;
    countInput();
  }
}

function cancel() {
  if (!activeController) return;
  setStatus('pending', 'Cancelling');
  activeController.abort();
}

function downloadArtifact(name) {
  if (!latestArtifacts || !Object.hasOwn(outputNodes, name)) return;
  const extension = name === 'rust' ? 'rs' : 'json';
  const content = name === 'rust' ? latestArtifacts.rust : JSON.stringify(latestArtifacts[name], null, 2);
  const blob = new Blob([content], { type: name === 'rust' ? 'text/plain;charset=utf-8' : 'application/json;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = url;
  link.download = `generated-${name}.${extension}`;
  document.body.append(link);
  link.click();
  link.remove();
  URL.revokeObjectURL(url);
}

input.addEventListener('input', () => {
  if (countInput() <= MAX_REQUEST_BYTES && !activeController && status.dataset.state === 'overlimit') {
    setStatus('idle', 'Ready');
  }
});
input.addEventListener('keydown', (event) => {
  if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') {
    event.preventDefault();
    void generate();
  }
});
generateButton.addEventListener('click', () => void generate());
cancelButton.addEventListener('click', cancel);
document.querySelectorAll('[data-download]').forEach((button) => {
  button.addEventListener('click', () => downloadArtifact(button.dataset.download));
});

countInput();
