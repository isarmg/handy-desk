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

const record = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const string = value => typeof value === 'string';
const timestamp = value => value === null || Number.isSafeInteger(value);
export const isUsername = value => string(value) && /^[a-z0-9][a-z0-9._-]{1,62}[a-z0-9]$/.test(value);
export const isAccount = value => record(value) && isUsername(value.username);
export const isAccountLogin = value => isAccount(value) && string(value.token) && /^[a-f0-9]{64}$/.test(value.token);
export const isAdminLogin = value => record(value) && value.authenticated === true && value.role === 'admin'
  && string(value.username) && string(value.user_id) && /^[A-Za-z0-9_-]{43}$/.test(value.csrf_token);

function isDiagnostics(value) {
  if (!record(value) || value.execution_mode !== 'embedded') return false;
  const version = value.backend === 'rustdesk' && value.one_kvm_version == null ? value.rustdesk_version
    : value.backend === 'one_kvm' && value.rustdesk_version == null ? value.one_kvm_version : undefined;
  return (version === null || string(version)) && ['awaiting_integration', 'ready', 'unavailable'].includes(value.integration_state)
    && (value.integration_state !== 'ready' || !!version) && (value.integration_state !== 'awaiting_integration' || version === null);
}

export function isDevice(value) {
  if (!record(value) || !string(value.id) || !string(value.name)
    || !['controller', 'controlled'].includes(value.role) || !['rustdesk', 'one_kvm'].includes(value.backend)
    || value.account_managed !== undefined && typeof value.account_managed !== 'boolean') return false;
  const capabilities = value.capabilities;
  return Array.isArray(value.addresses) && value.addresses.every(address => record(address) && string(address.host)
    && Number.isInteger(address.port) && address.port > 0 && address.port <= 65535)
    && [value.registered, value.pairing_pending, value.revoked, value.client_online].every(field => typeof field === 'boolean')
    && timestamp(value.addresses_at_micros) && timestamp(value.last_seen_at_micros)
    && (value.diagnostics === null || isDiagnostics(value.diagnostics) && value.diagnostics.backend === value.backend)
    && (capabilities === null || record(capabilities) && string(capabilities.client_version) && string(capabilities.os)
      && capabilities.protocol === 'xscs-management/4' && capabilities.backend === value.backend && capabilities.role === value.role
      && capabilities.execution_mode === 'embedded' && capabilities.diagnostics === true);
}

const isList = (value, item) => Array.isArray(value) && value.every(item);
const isCode = value => string(value) && /^[a-z0-9]{36}$/.test(value);
export const isDeviceList = value => isList(value, isDevice);
export const isEnrollment = value => record(value) && isDevice(value.device) && string(value.manager_id) && isCode(value.token);
export const isAuthorization = value => record(value) && string(value.manager_id) && string(value.device_id) && isCode(value.authorization_code);
export const isAccess = value => record(value) && isList(value.peer_ids, string) && value.peer_ids.length <= 32 && /^[a-f0-9]{64}$/.test(value.revision);
export const isGrants = value => isList(value, grant => isAccount(grant) && isList(grant.device_ids, string));

function isReport(value) {
  return value === null || record(value) && (value.kind === 'diagnostics_read' && isDiagnostics(value.snapshot)
    || ['rejected', 'unknown'].includes(value.kind) && string(value.reason));
}

export const isOperation = value => record(value) && [value.operation_id, value.device_id, value.action, value.created_at_server].every(string)
  && ['pending', 'running', 'succeeded', 'failed', 'unknown', 'dead_letter', 'resolved'].includes(value.state)
  && isReport(value.result) && isReport(value.reconciliation);
export const isOperations = value => isList(value, isOperation);
