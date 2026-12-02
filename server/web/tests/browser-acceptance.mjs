import assert from 'node:assert/strict';
import { stat } from 'node:fs/promises';
import { chromium, expect, firefox } from '@playwright/test';
import { preview } from 'vite';

const password = 'Testing-only-password!';
const admin = { authenticated: true, user_id: 'A'.repeat(43), username: 'admin@example.test', role: 'admin', csrf_token: 'C'.repeat(43) };
const existing = { account_id: '7de87d4a-415e-413d-96e6-c4faf916b540', username: 'alice@example.test', created_at: '2026-11-29T12:00:00Z' };
const created = { account_id: 'db9c581c-5992-4ef1-902c-345ca0010061', username: 'bob@example.test', created_at: '2026-11-30T12:00:00Z' };
const renamed = { ...admin, username: 'renamed@example.test' };
const newPassword = 'Changed-admin-password!';
const userPassword = 'Changed-user-password!';
const jsonError = (status, code) => ({ status, json: { code } });
const maxEmail = 'a'.repeat(60) + '@b.c';
const maxPassword = 'A1!@'.repeat(256);

async function checkCredentialBoundary(page, input, submit, limit, suffix) {
  async function insert(text) {
    await input.fill('');
    await input.focus();
    await page.keyboard.insertText(text);
    await expect(input).toHaveValue(text);
  }
  await insert(limit);
  await expect(submit).toBeEnabled();
  await insert(limit + suffix);
  await expect(submit).toBeDisabled();
}

async function mockAdminApi(page, authenticated = false) {
  const state = {
    session: authenticated ? admin : null,
    identity: admin,
    adminPassword: password,
    users: [existing],
    unavailable: false,
    deleteRequests: 0,
    resetRequests: 0,
  };
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    const method = request.method();
    assert.equal(request.headers().authorization, undefined);
    if (path === '/api/v1/auth/session') {
      return route.fulfill(state.session ? { json: state.session } : jsonError(401, 'auth.session_required'));
    }
    if (path === '/api/v1/auth/login') {
      assert.equal(method, 'POST');
      assert.equal(request.headers()['x-csrf-token'], undefined);
      const credentials = request.postDataJSON();
      if (credentials.username !== state.identity.username || credentials.password !== state.adminPassword) {
        return route.fulfill(jsonError(401, 'auth.invalid_credentials'));
      }
      state.session = state.identity;
      return route.fulfill({ json: state.session });
    }
    assert.ok(state.session);
    if (method !== 'GET') assert.equal(request.headers()['x-csrf-token'], state.session.csrf_token);
    if (path === '/api/v1/users' && method === 'GET') {
      return route.fulfill(state.unavailable ? jsonError(503, 'unavailable') : { json: state.users });
    }
    if (path === '/api/v1/users' && method === 'POST') {
      const body = request.postDataJSON();
      assert.equal(body.password, password);
      if (body.username === existing.username) return route.fulfill(jsonError(409, 'conflict'));
      assert.deepEqual(body, { username: created.username, password });
      state.users.push(created);
      state.unavailable = true;
      return route.fulfill({ status: 201, json: created });
    }
    if (path === `/api/v1/users/${created.account_id}` && method === 'DELETE') {
      state.deleteRequests++;
      state.users = state.users.filter(user => user.account_id !== created.account_id);
      state.unavailable = true;
      return route.fulfill({ status: 204 });
    }
    if (path === `/api/v1/users/${created.account_id}/password` && method === 'PUT') {
      assert.deepEqual(request.postDataJSON(), { password: userPassword });
      if (++state.resetRequests === 1) return route.fulfill(jsonError(400, 'invalid_request'));
      return route.fulfill({ status: 204 });
    }
    if (path === '/api/v1/platform/administrators/self' && method === 'POST') {
      assert.deepEqual(request.postDataJSON(), {
        username: renamed.username, current_password: password, new_password: newPassword,
      });
      state.identity = renamed;
      state.adminPassword = newPassword;
      state.session = null;
      return route.fulfill({ status: 204 });
    }
    if (path === '/api/v1/auth/logout' && method === 'POST') {
      state.session = null;
      return route.fulfill({ status: 204 });
    }
    throw new Error(`Unexpected admin request ${method} ${path}`);
  });
  return state;
}

function loginControls(page) {
  const card = page.getByRole('region', { name: 'Handy Desk Server' });
  const form = card.locator('form');
  return {
    card, form,
    email: form.getByLabel('管理员邮箱'),
    password: form.getByLabel('密码'),
    submit: form.getByRole('button', { name: '登录', exact: true }),
  };
}

async function signIn(page, username, password) {
  const fields = loginControls(page);
  await fields.email.fill(username);
  await fields.password.fill(password);
  await fields.submit.click();
}

async function checkLogin(page, url) {
  const api = await mockAdminApi(page);
  await page.emulateMedia({ colorScheme: 'light' });
  await page.goto(url);
  await expect(page).toHaveTitle('Handy Desk Server');
  const { card: loginCard, form: loginForm, email: loginEmail, password: loginPassword, submit: login } = loginControls(page);
  await expect(loginCard.getByRole('button')).toHaveCount(1);
  await expect(loginEmail).toHaveAttribute('placeholder', '邮箱');
  await expect(loginPassword).toHaveAttribute('placeholder', '密码');
  await expect(loginCard.getByRole('heading', { name: 'Handy Desk Server' })).toHaveCSS('clip-path', 'inset(50%)');
  await expect(loginForm.locator('#credential-rules')).toHaveCSS('clip-path', 'inset(50%)');
  await expect(loginEmail).toHaveAccessibleDescription(/邮箱仅允许小写字母/);
  await expect(loginCard).toHaveCSS('width', '380px');
  await expect(loginEmail).toHaveCSS('height', '36px');
  assert.equal(await page.evaluate(async () => {
    await document.fonts.ready;
    return [...document.fonts].some(font => font.family.includes('Sarmg Maple') && font.status === 'loaded');
  }), true);
  await expect(loginCard).toHaveCSS('background-color', 'rgb(242, 242, 242)');
  await page.getByRole('button', { name: '切换到深色模式' }).click();
  await expect(loginCard).toHaveCSS('background-color', 'rgb(37, 44, 49)');
  await page.getByRole('button', { name: '切换到浅色模式' }).click();
  await expect(loginCard).toHaveCSS('background-color', 'rgb(242, 242, 242)');

  await loginEmail.fill('Alice@example.test');
  await loginPassword.fill(password);
  await expect(login).toBeDisabled();
  await checkCredentialBoundary(page, loginEmail, login, maxEmail, 'd');
  await loginEmail.fill(existing.username);
  await loginPassword.fill('Testing only password!');
  await expect(login).toBeDisabled();
  await checkCredentialBoundary(page, loginPassword, login, maxPassword, 'Z');
  await loginPassword.fill(password);
  await login.click();
  await expect(loginCard.getByRole('alert')).toContainText('账号或密码错误');
  assert.equal(api.session, null);
  await loginEmail.fill(admin.username);
  await login.click();

  const heading = page.getByRole('heading', { name: '用户管理' });
  await expect(heading).toBeVisible();
  assert.deepEqual(await page.evaluate(() => [localStorage.length, sessionStorage.length]), [0, 0]);
  await page.reload();
  await expect(heading).toBeVisible();
}

async function checkUserManagement(page, url) {
  const api = await mockAdminApi(page, true);
  api.unavailable = true;
  await page.goto(url);
  await expect(page.getByRole('heading', { name: '用户管理' })).toBeVisible();
  await expect(page.getByRole('alert')).toBeVisible();
  await expect(page.getByText('正在读取用户…')).toHaveCount(0);
  api.unavailable = false;
  await page.getByRole('button', { name: '刷新' }).click();
  const list = page.getByRole('table', { name: '用户' });
  await expect(list.getByRole('row', { name: /alice@example\.test/ })).toHaveCSS('height', '36px');

  await page.getByRole('button', { name: '新建用户' }).click();
  const creator = page.getByRole('region', { name: '新建用户' });
  const email = creator.getByLabel('账号邮箱');
  const secret = creator.getByLabel('密码');
  const create = creator.getByRole('button', { name: '创建用户' });
  await email.fill('Bob@example.test');
  await secret.fill(password);
  await expect(create).toBeDisabled();
  await email.fill(existing.username);
  await create.click();
  await expect(creator.getByRole('alert')).toBeVisible();
  await email.fill(created.username);
  await create.click();
  await expect(creator).toHaveCount(0);
  const createdRow = list.getByRole('row', { name: /bob@example\.test/ });
  await expect(createdRow).toBeVisible();
  await expect(page.getByRole('alert')).toBeVisible();

  const reset = createdRow.getByRole('button', { name: '重置密码 bob@example.test' });
  const passwordEditor = page.getByRole('region', { name: '重置密码' });
  const resetPassword = passwordEditor.getByLabel('新密码', { exact: true });
  const confirmPassword = passwordEditor.getByLabel('确认新密码');
  const applyReset = passwordEditor.getByRole('button', { name: '重置密码' });
  await reset.click();
  await expect(passwordEditor).toContainText(created.username);
  await expect(resetPassword).toHaveAccessibleDescription(/已有设备绑定和权限可用/);
  await resetPassword.fill('short');
  await confirmPassword.fill('short');
  await expect(applyReset).toBeDisabled();
  await resetPassword.fill(userPassword);
  await expect(applyReset).toBeDisabled();
  await passwordEditor.getByRole('button', { name: '取消' }).click();
  await expect(passwordEditor).toHaveCount(0);
  assert.equal(api.resetRequests, 0);

  await reset.click();
  await expect(resetPassword).toHaveValue('');
  await resetPassword.fill(userPassword);
  await confirmPassword.fill(userPassword);
  await applyReset.click();
  await expect(passwordEditor.getByRole('alert')).toBeVisible();
  await applyReset.click();
  await expect(passwordEditor).toHaveCount(0);
  await expect(page.getByRole('status').filter({ hasText: '密码已重置。' })).toBeVisible();
  assert.equal(api.resetRequests, 2);
  await expect(createdRow).toBeVisible();

  const remove = createdRow.getByRole('button', { name: '删除 bob@example.test' });
  const confirm = createdRow.getByRole('button', { name: '确认删除 bob@example.test' });
  await remove.click();
  await expect(confirm).toBeVisible();
  await expect(confirm).toHaveAccessibleDescription('删除会撤销此用户的会话与设备绑定。');
  await createdRow.getByRole('button', { name: '取消' }).click();
  assert.equal(api.deleteRequests, 0);
  await remove.click();
  await confirm.click();
  await expect(createdRow).toHaveCount(0);
  assert.equal(api.deleteRequests, 1);
  await expect(list).toContainText(existing.username);
}

async function checkAdminAccount(page, url) {
  const api = await mockAdminApi(page, true);
  await page.goto(url);
  await page.getByRole('link', { name: '账号设置' }).click();
  const settings = page.getByRole('region', { name: '修改管理员账号' });
  const adminEmail = settings.getByLabel('管理员邮箱');
  const currentSecret = settings.getByLabel('当前密码');
  const nextSecret = settings.getByLabel('新密码（可选）');
  const confirmation = settings.getByLabel('确认新密码');
  const save = settings.getByRole('button', { name: '保存账号设置' });
  await currentSecret.fill(password);
  await checkCredentialBoundary(page, adminEmail, save, maxEmail, 'd');
  await adminEmail.fill(renamed.username);
  await nextSecret.fill(newPassword);
  await confirmation.fill('Other-password!');
  await expect(save).toBeDisabled();
  await confirmation.fill(newPassword);
  await save.click();

  const { card: loginCard } = loginControls(page);
  await expect(loginCard.getByRole('status')).toContainText('登录已过期');
  await signIn(page, renamed.username, newPassword);
  await expect(page.getByRole('heading', { name: '用户管理' })).toBeVisible();
  await page.getByRole('link', { name: '账号设置' }).click();
  await expect(adminEmail).toHaveValue(renamed.username);
  await page.getByRole('button', { name: '退出登录' }).click();
  await expect(loginCard).toBeVisible();
  assert.equal(api.session, null);
}

async function checkSessionReplacement(page, url) {
  const api = await mockAdminApi(page, true);
  const savePath = '**/api/v1/platform/administrators/self';
  let release;
  const heldResponse = new Promise(resolve => { release = resolve; });
  await page.route(savePath, async route => {
    await heldResponse;
    await route.fulfill(jsonError(401, 'auth.session_required'));
  });
  await page.goto(url);
  await page.getByRole('link', { name: '账号设置' }).click();
  await page.getByLabel('当前密码').fill(password);
  const pending = page.waitForRequest(savePath);
  await page.getByRole('button', { name: '保存账号设置' }).click();
  const oldRequest = await pending;
  const aborted = page.waitForEvent('requestfailed', {
    predicate: request => request === oldRequest,
    timeout: 5000,
  });
  try {
    await page.getByRole('button', { name: '退出登录' }).click();
    await expect(loginControls(page).card).toBeVisible();
    api.identity = { ...admin, csrf_token: 'N'.repeat(43) };
    await signIn(page, admin.username, password);
    await expect(page.getByRole('heading', { name: '用户管理' })).toBeVisible();
    release();
    await aborted;
    await expect(page.getByRole('heading', { name: '用户管理' })).toBeVisible();
    await expect(page.getByText('登录已过期，请重新登录。')).toHaveCount(0);
  } finally {
    release();
  }
}

const scenarios = [
  ['login layout, theme, and credentials', checkLogin],
  ['user list, retries, and mutations', checkUserManagement],
  ['administrator account rotation', checkAdminAccount],
  ['session replacement during a request', checkSessionReplacement],
];

const font = await stat(new URL('../dist/fonts/MapleMonoWeb-Regular.woff2', import.meta.url));
assert.ok(font.size <= 64 * 1024, 'Maple Web font must be at most 64 KiB');

const server = await preview({ preview: { host: '127.0.0.1', port: 0 } });
try {
  const url = server.resolvedUrls.local[0];
  const externalBrowser = process.env.HANDY_DESK_SERVER_TEST_CHROMIUM;
  for (const engine of externalBrowser ? [chromium] : [chromium, firefox]) {
    const browser = await engine.launch(externalBrowser ? { executablePath: externalBrowser } : {});
    try {
      for (const [name, run] of scenarios) {
        const page = await browser.newPage({ locale: 'zh-CN' });
        const pageErrors = [];
        page.on('pageerror', error => pageErrors.push(error.message));
        try {
          await run(page, url);
          assert.deepEqual(pageErrors, []);
          console.log(`${engine.name()}: ${name} passed`);
        } catch (error) {
          throw new Error(`${engine.name()}: ${name} failed`, { cause: error });
        } finally {
          await page.close();
        }
      }
    } finally {
      await browser.close();
    }
  }
} finally {
  await new Promise((resolve, reject) => server.httpServer.close(error => error ? reject(error) : resolve()));
}
