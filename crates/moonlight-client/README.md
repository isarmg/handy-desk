# Moonlight 原生客户端接入

本 crate 将固定版本的 Moonlight Common C 构建为静态库。Rust 侧提供启动参数、单会话所有权、H.264 Annex B 帧和 Opus 音频包读取，以及鼠标、键盘和滚轮事件接口。

配对、服务端证书校验和当前设备授权由调用方完成。调用方在同一个工作线程上启动、读取和释放会话。Moonlight 使用进程级连接状态，每个进程同时运行一个会话。

Linux 回环测试使用实际 Sunshine 接收并解码了 H.264 视频，也验证了 Opus 格式协商及输入队列。

从主仓库根目录使用 Rust 1.99、CMake、C 工具链和 Perl 执行离线验证。OpenSSL 由 Cargo 按锁定的源码版本构建，Moonlight 复用该目标平台的 OpenSSL。

```sh
cargo --config .cargo/native-offline.toml test --locked --offline -p xscc-moonlight-client
```

Android 构建使用 `ANDROID_NDK_HOME` 指定的 NDK，目标为 ARM64 和 API 35。iOS 构建使用 Xcode 的设备或模拟器 SDK，最低版本为 26.0。可用 `CMAKE` 指定 CMake 可执行文件。[依赖源码、版本与许可证](upstream/PROVENANCE.md)
