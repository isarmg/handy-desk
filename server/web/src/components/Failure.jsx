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
