# 开发与验证

从 `server/` 运行以下命令。Rust 工具链使用 1.100.0，Node 版本见 `.node-version`。

```sh
npm --prefix web ci
npm --prefix web run build
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets -- --test-threads=2
```

`web/dist` 在编译时嵌入服务端。浏览器验收从 `web/` 安装 Playwright 浏览器后运行 `npm run test:browser`。开发时可用 `npm --prefix web run dev` 启动 Vite。

修改账号 API 时，同时核对内嵌服务端和独立服务端。服务端测试覆盖登录、管理员权限、用户创建与删除、会话撤销和重启持久化。直连和媒体在客户端中验证。[直连测试](../../docs/testing/lan-direct.md)

DDL 源文件是 `schema/product.sql`。修改后重新生成完整 schema。

```sh
python3 crates/foundation/tools/schema_compose.py --profile server-control-plane --capability admin-persistent --capability durable-operations --product schema/product.sql --output schema/generated/current_schema.sql
```

DDL 的 `sqlite_schema` 指纹、schema revision、`release.json` 和安装测试数据须同步更新。正式打包要求干净源码和指向当前提交的对应 annotated tag。输入验证、实时授权和错误传播见 [服务端编码规则](defensive-programming.md)。

`crates/state-contracts` 提供服务进程和安装工具共用的 SQLite 指纹与密文格式。修改时同时验证运行、安装和离线恢复。
