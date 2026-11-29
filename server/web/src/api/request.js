export const ACCOUNT = '/api/v1/account';
export const ADMIN_AUTH = '/api/v1/auth';
export const ADMIN_DEVICES = '/api/v1/rustdesk/devices';

export class ApiError extends Error {
  constructor(status, code, requestId) {
    super(code || `HTTP ${status}`);
    this.status = status;
    this.code = code;
    this.requestId = requestId;
  }
}

export async function request(path, { session, method = 'GET', body, signal, idempotencyKey, valid } = {}) {
  const headers = new Headers({ Accept: 'application/json' });
  if (body !== undefined) headers.set('Content-Type', 'application/json');
  if (session?.mode === 'account') headers.set('Authorization', `Bearer ${session.token}`);
  if (session?.mode === 'admin' && method !== 'GET') headers.set('X-CSRF-Token', session.csrf_token);
  if (idempotencyKey) headers.set('Idempotency-Key', idempotencyKey);
  const response = await fetch(path, {
    method, headers, signal, cache: 'no-store',
    credentials: session?.mode === 'account' || path.startsWith(ACCOUNT) ? 'omit' : 'same-origin',
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (response.status === 204 && !valid) return;
  const payload = await response.json().catch(() => null);
  if (!response.ok) {
    throw new ApiError(response.status, payload?.code, payload?.request_id || response.headers.get('X-Request-Id'));
  }
  if ((!valid && payload === null) || (valid && !valid(payload))) {
    throw new ApiError(response.status, 'invalid_response', response.headers.get('X-Request-Id'));
  }
  return payload;
}
