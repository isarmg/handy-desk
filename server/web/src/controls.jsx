import { useEffect, useRef, useState } from 'react';
import { ApiError, request } from './api.js';

const messages = {
  'auth.invalid_credentials': '账号或密码错误。',
  'auth.session_required': '登录已过期，请重新登录。',
  'auth.csrf_rejected': '此操作的校验已过期，请刷新页面后重试。',
  'admin.current_password_invalid': '当前密码不正确。',
  access_revision_conflict: '授权已发生变化，请重新读取后保存。',
  invalid_response: '服务器返回了无法识别的数据。',
};

export function Failure({ error }) {
  if (!error) return null;
  const text = messages[error.code] || ({
    400: '服务器拒绝了提交的内容，请检查填写的信息。',
    401: '账号或密码错误，或登录已过期。',
    403: '你没有执行此操作的权限。',
    404: '找不到指定的账号、设备或记录。',
    409: '此信息已存在或已被更新，请刷新后再试。',
    429: '请求过于频繁，请稍后重试。',
  })[error.status] || '操作失败，请检查服务器连接后重试。';
  return <p className="failure" role="alert">
    {text}{error.requestId && <small>请求 ID {error.requestId}</small>}
  </p>;
}

export function useAction(onExpired) {
  const inFlight = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(null);
  async function run(action) {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (failure) {
      if (failure instanceof ApiError && failure.status === 401 && onExpired) onExpired();
      else setError(failure);
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }
  return { run, busy, error, clearError: () => setError(null) };
}

export function useResource(path, session, valid, revision, onExpired, interval = 0) {
  const [resource, setResource] = useState({ data: null, error: null, loading: true });
  useEffect(() => {
    if (!path) return;
    setResource(previous => ({ ...previous, loading: true }));
    const controller = new AbortController();
    let timer;
    async function load() {
      try {
        const data = await request(path, { session, valid, signal: controller.signal });
        if (!controller.signal.aborted) setResource({ data, error: null, loading: false });
      } catch (error) {
        if (!controller.signal.aborted) {
          if (error.status === 401) onExpired();
          else setResource(previous => ({ ...previous, error, loading: false }));
        }
      } finally {
        if (interval && !controller.signal.aborted) timer = setTimeout(load, interval);
      }
    }
    void load();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [path, session, valid, revision, onExpired, interval]);
  return resource;
}

export const deviceRole = device => device.role === 'controller' ? '控制端' : '被控端';
export const deviceBackend = device => device.backend === 'one_kvm' ? 'One-KVM' : 'RustDesk';
export const statusLabel = device => device.revoked ? '已撤销' : device.client_online ? '在线' : device.registered ? '离线' : '待绑定';
export const hostPort = ({ host, port }) => `${host.includes(':') ? `[${host}]` : host}:${port}`;
export const dateFromMicros = value => value === null ? '—' : dateLabel(value / 1000);
export const dateLabel = value => Number.isFinite(new Date(value).valueOf()) ? new Date(value).toLocaleString('zh-CN') : '—';

export function DeviceStatus({ device }) {
  return <span className="device-status" data-status={device.client_online && !device.revoked ? 'online' : 'idle'}>{statusLabel(device)}</span>;
}

export function AddressList({ device }) {
  return device.addresses.length ? <ul className="addresses">
    {device.addresses.map(address => <li key={hostPort(address)}><code>{hostPort(address)}</code></li>)}
  </ul> : <span className="muted">—</span>;
}
