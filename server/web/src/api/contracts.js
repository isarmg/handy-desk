const record = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const string = value => typeof value === 'string';
const uuid = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/;

export const credentialRules = '邮箱仅允许小写字母、数字、@ 和点号。密码需 12–1024 个可打印 ASCII 字符，不能含空白。';
export const isUsername = value => string(value) && value.length >= 3 && value.length <= 64
  && /^[a-z0-9]+(?:\.[a-z0-9]+)*@[a-z0-9]+(?:\.[a-z0-9]+)+$/.test(value);
export const isPassword = value => string(value) && value.length >= 12 && value.length <= 1024 && !/[^!-~]/.test(value);
export const isAccount = value => record(value) && isUsername(value.username);
export const isAccountLogin = value => isAccount(value) && string(value.token) && /^[a-f0-9]{64}$/.test(value.token);
export const isAdminLogin = value => record(value) && value.authenticated === true && value.role === 'admin'
  && isUsername(value.username) && string(value.user_id) && string(value.csrf_token) && /^[A-Za-z0-9_-]{43}$/.test(value.csrf_token);
export const isUser = value => isAccount(value) && string(value.account_id) && uuid.test(value.account_id) && string(value.created_at);
export const isUserList = value => Array.isArray(value) && value.every(isUser);
