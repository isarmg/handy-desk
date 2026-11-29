# 远控账号服务

服务端、设备协议和管理网页随原生应用维护。Linux x86_64 GNU 服务进程使用 `xscs --root ROOT` 启动。`ROOT` 是由 [安装工具](tools/installer/README.md) 创建的物理绝对路径。账号系统使用 schema revision 5，部署时请使用全新安装根。

## 构建与验证

在 `server/` 内准备 Rust 1.99.0 和 `.node-version` 指定的 Node，然后运行：

```sh
npm --prefix web ci
npm --prefix web run build
cargo build --locked
cargo test --locked --workspace --all-targets -- --test-threads=2
```

Axum 将编译好的网页嵌入服务端。开发网页时运行 `npm --prefix web run dev`，Vite 将 API 请求转发到本地 `127.0.0.1:18104`。正式安装包的验证流程见 [发行包说明](docs/server-release-readme.md)。

## 账号与设备

打开服务地址注册远控账号，密码至少 12 字节。桌面或移动应用登录后，即可查看同账号下授权访问的设备。跨账号共享在网页「账号设置」中按接收账号和设备授权。管理员通过独立入口维护服务与设备状态。

本机或私网测试可使用 `config/config.http-test.json.example`。公网部署使用 HTTPS / WSS。服务端启动、实例设置与日志位置见 [配置](docs/configuration.md) 和 [运行与维护](docs/operations.md)。

- [账号授权](docs/access-control.md)
- [设备协议](docs/client-management-v4.md)
- [开发验证](docs/development.md)
- [软件来源](SOURCE.json)
