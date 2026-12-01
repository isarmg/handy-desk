import WorkspaceLayout from '../components/WorkspaceLayout.jsx';

export default function AccountWorkspace({ session, onLogout, onExpired }) {
  return <WorkspaceLayout session={session} onLogout={onLogout} onExpired={onExpired}>
    <div className="page-heading"><h1>我的账号</h1></div>
    <section className="card" aria-label="账号信息">
      <dl><dt>账号邮箱</dt><dd>{session.username}</dd></dl>
    </section>
  </WorkspaceLayout>;
}
