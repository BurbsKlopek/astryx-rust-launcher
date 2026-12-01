const MAX_A2UI_RESPONSE_BYTES = 1024 * 1024;
const MAX_A2UI_MESSAGES = 64;
const FETCH_TIMEOUT_MS = 10_000;

function isAllowedAgentUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw);
    if (parsed.protocol === 'https:') return true;
    return (
      parsed.protocol === 'http:' &&
      (parsed.hostname === 'localhost' || parsed.hostname === '127.0.0.1')
    );
  } catch {
    return false;
  }
}

export async function fetchA2uiMessagesFromEndpoint(url: string): Promise<any[]> {
  if (!isAllowedAgentUrl(url)) {
    throw new Error('Only https:// or localhost http:// endpoints are allowed');
  }

  const controller = new AbortController();
  const timer = window.setTimeout(() => controller.abort(), FETCH_TIMEOUT_MS);

  let res: Response;
  try {
    res = await fetch(url, {
      method: 'GET',
      headers: { Accept: 'application/json, text/event-stream, application/x-ndjson' },
      signal: controller.signal,
    });
  } finally {
    window.clearTimeout(timer);
  }

  if (!res.ok) {
    throw new Error(`Agent endpoint returned HTTP ${res.status}`);
  }

  const contentLengthHeader = res.headers.get('content-length');
  if (contentLengthHeader) {
    const declaredLen = Number.parseInt(contentLengthHeader, 10);
    if (Number.isFinite(declaredLen) && declaredLen > MAX_A2UI_RESPONSE_BYTES) {
      throw new Error('Agent response exceeds 1 MiB limit');
    }
  }

  const contentType = res.headers.get('content-type') ?? '';
  const text = await res.text();
  if (new TextEncoder().encode(text).length > MAX_A2UI_RESPONSE_BYTES) {
    throw new Error('Agent response exceeds 1 MiB limit');
  }

  if (contentType.includes('application/json') || text.trim().startsWith('[') || text.trim().startsWith('{')) {
    const parsed = JSON.parse(text);
    const arr = Array.isArray(parsed) ? parsed : [parsed];
    return arr.slice(0, MAX_A2UI_MESSAGES);
  }

  // Support SSE (`data: {...}`) or NDJSON line-delimited A2UI messages
  const messages: any[] = [];
  for (const rawLine of text.split('\n')) {
    if (messages.length >= MAX_A2UI_MESSAGES) break;
    const line = rawLine.trim();
    if (!line || line.startsWith(':')) continue;
    const payload = line.startsWith('data:') ? line.slice(5).trim() : line;
    if (!payload || payload === '[DONE]') continue;
    try {
      messages.push(JSON.parse(payload));
    } catch {
      // skip non-JSON SSE lines
    }
  }
  return messages;
}
