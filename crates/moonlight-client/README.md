# Moonlight 原生客户端接入

本 crate 将固定版本的 Moonlight Common C 构建为静态库。Rust 侧提供启动参数、单会话所有权、H.264 Annex B 帧和 Opus 音频包读取，以及鼠标、键盘和滚轮事件接口。

配对、服务端证书校验和当前设备授权由调用方完成。调用方在同一个工作线程上启动、读取和释放会话。Moonlight 使用进程级连接状态，每个进程同时运行一个会话。

Linux 回环测试使用实际 Sunshine 接收并解码了 H.264 视频，也验证了 Opus 格式协商及输入队列。原生应用切换仍需接入设备授权、平台解码、音频播放和输入交付。

从主仓库根目录使用 Rust 1.99、CMake、C/C++ 工具链及 OpenSSL 开发库执行离线验证。

```sh
cargo test --locked --offline --manifest-path crates/moonlight-client/Cargo.toml
```

可用 `CMAKE` 指定 CMake 可执行文件，用 `OPENSSL_ROOT_DIR` 指定 OpenSSL。依赖源码、版本与许可证见 [源码记录](upstream/PROVENANCE.md)。
