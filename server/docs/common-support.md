# 本仓库的基础代码

原生服务使用本地 `crates/foundation` 的配置、日志、SQLite、认证和生命周期代码。浏览器用 `web/package-lock.json` 锁定 React 与 Vite 依赖。Axum 把 Vite 的产物编译进服务端可执行文件。

| 输入 | 用途与来源 |
|---|---|
| `crates/foundation` | Linux x86_64 GNU 原生服务端模块。`ORIGIN.md` 和 `LICENSE` 保留历史来源与 Apache-2.0 许可。 |
| `web/` | React 管理界面、Vite 配置和锁定 npm 依赖。 |
| `tools/web-build` | 组合前端构建与 Cargo 构建，核对实际嵌入资源并生成发行收据。`SOURCE.json` 和 `LICENSE` 保留来源。 |
| `crates/protocol` | 原生客户端与服务端共享的管理协议类型和校验。 |

## 验证

```sh
cargo metadata --locked --offline --format-version 1
cargo tree --locked -e normal
npm ci --prefix web
npm run build --prefix web
cargo +1.100.0 test --locked --manifest-path tools/web-build/Cargo.toml
```

离线 Cargo 检查需先缓存锁定的 crates.io 包。Web 开发和验收见 [React 管理界面](xcss-web.md)，数据库维护见 [开发文档](development.md)。
