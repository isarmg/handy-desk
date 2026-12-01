# React 管理网页

打开网页后，普通用户可以注册、登录并查看自己的账号邮箱。管理员使用独立入口登录，在「用户管理」列出、新建或删除普通用户，在「账号设置」维护自己的邮箱和密码。[账号设置](account-settings.md)

管理员请求使用同源会话 Cookie，写操作同时提交 CSRF 令牌。普通用户的 Bearer 令牌存在当前页面的内存中，刷新页面后需要重新登录。[账号 API](access-control.md)

## 构建与开发

从服务端目录运行以下命令。Node.js 版本见 `.node-version`。

```sh
npm --prefix web ci
npm --prefix web run build
npm --prefix web run dev
```

Vite 将 `/api` 请求代理到 `http://127.0.0.1:18104`。`HANDY_DESK_SERVER_WEB_API_ORIGIN` 可指定其他开发服务地址。Axum 将 `web/dist` 嵌入发布二进制。[Web 发行校验](rust-native-web.md)

## 浏览器验收

```sh
npm --prefix web exec -- playwright install --with-deps chromium firefox
npm --prefix web run test:browser
```

Chromium 和 Firefox 在 API 夹具上验证账号注册、登录、登出、管理员账号设置及用户管理。Rust 测试验证真实服务的认证与持久化。[开发与验证](development.md)
