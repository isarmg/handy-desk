# Moonlight 原生客户端接入

本 crate 将固定版本的 Moonlight Common C 构建为静态库。Rust 侧提供启动参数、单会话所有权与 H.264 Annex B 帧读取，应用可把帧交给平台解码器。

配对、服务端证书校验和当前设备授权由调用方完成。调用方在同一个工作线程上启动、读取和释放会话。Moonlight 使用进程级连接状态，每个进程同时运行一个会话。

当前独立验证覆盖 Linux 源码编译、链接到真实引擎和启动参数校验。Sunshine 账号授权联动、平台解码、音频播放及实际串流属于后续接入。现有应用尚未接入此 crate。

从主仓库根目录使用 Rust 1.99、CMake、C/C++ 工具链及 OpenSSL 开发库执行离线验证。

```sh
cargo test --locked --offline --manifest-path crates/moonlight-client/Cargo.toml
```

可用 `CMAKE` 指定 CMake 可执行文件，用 `OPENSSL_ROOT_DIR` 指定 OpenSSL。依赖源码、版本与许可证见 [源码记录](upstream/PROVENANCE.md)。
