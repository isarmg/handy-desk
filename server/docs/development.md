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

设备协议的唯一源码位于 `crates/protocol`。原生管理模块通过同仓库相对路径使用协议，也通过其独立锁文件验证桌面和移动端依赖图。

DDL 源文件是 `schema/product.sql`。修改后重新生成完整 schema。

```sh
python3 crates/foundation/tools/schema_compose.py --profile server-control-plane --capability admin-persistent --capability durable-operations --product schema/product.sql --output schema/generated/current_schema.sql
```

DDL 的 `sqlite_schema` 指纹、schema revision、`release.json` 和安装测试数据须同步更新。正式打包要求干净源码和指向当前提交的对应 annotated tag。输入验证、实时授权和错误传播见 [服务端编码规则](defensive-programming.md)。
