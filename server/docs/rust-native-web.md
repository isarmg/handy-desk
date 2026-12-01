# Web 资源嵌入及发行校验

React 浏览器界面由 Vite 构建，默认输出 `web/dist`。服务端构建脚本归档 HTML、CSS 与 JavaScript 的实际字节与 SHA-256，将资源及清单嵌入 Axum 服务。运行时按原有 Cache-Control、ETag、HEAD 和 304 语义提供资源。

用 Node.js、npm 与 Rust 1.100.0 构建带界面的开发服务端：

```sh
cargo +1.100.0 run --locked --manifest-path tools/web-build/Cargo.toml -- server --product-root . --mode development
```

`--web-only` 只执行锁定的 `npm ci` 和 Vite 构建，`--rust-only` 复用已有前端产物。`--dist` 可为构建指定新的输出目录。开发浏览器界面使用 [Vite 开发服务器](xcss-web.md)。

发行构建保留源码提交、嵌入资源、二进制与收据的核对。Vite 在指定发行收据位置时记录实际打包的模块与最终产物，安装器据此核对 npm 锁定来源、许可证及编译进入服务端的文件，生成发行 SBOM。
