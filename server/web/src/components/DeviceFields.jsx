export const deviceRole = device => device.role === 'controller' ? '控制端' : '被控端';
export const deviceBackend = device => device.backend === 'one_kvm' ? 'One-KVM' : 'RustDesk';
const statusLabel = device => device.revoked ? '已撤销' : device.client_online ? '在线' : device.registered ? '离线' : '待绑定';
const hostPort = ({ host, port }) => `${host.includes(':') ? `[${host}]` : host}:${port}`;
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
