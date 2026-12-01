# 原生串流

Handy Desk 桌面和移动应用连接 Handy Desk 设备时使用 Sunshine 和 Moonlight。Windows、Linux 和 macOS 安装包包含裁剪后的 Sunshine。Android、iOS 和 iPadOS 包含控制端的 Moonlight 静态库。

- Sunshine 提供桌面采集、编码、音频和输入。Handy Desk 管理宿主进程和本地身份，通过回环 HTTPS 登记控制端的公开证书，并管理最长五秒的会话租约。串流启动校验实际 TLS 客户证书，租约撤销和过期会清理对应的串流。[主机源码与构建](../../vendor/sunshine/SOURCE.md) · [主机适配器](../../crates/sunshine-host/src/lib.rs)
- Moonlight 核心提供客户端媒体和输入协议。Rust 控制模块通过 Handy Desk 的双向 TLS 接口获取启动参数，只接受已验证地址上的加密 RTSP。应用将 H.264 解码、Opus 播放和键鼠事件接到现有 GPUI 会话。桌面解码使用 FFmpeg，Android 使用 MediaCodec，iOS 使用 VideoToolbox。[启动接口](../../crates/sunshine-host/src/stream_control.rs) · [客户端会话](../../src/gpui_session/moonlight_session.rs) · [解码适配](../../src/gpui_session/moonlight_video.rs)
- Handy Desk 根据服务端提供的 IP 或域名直连，也可以为已授权的设备使用手动地址。控制端和被控端在加密通道中相互验证授权证明，再启动媒体。握手或启动失败时，控制端释放会话资源。[认证连接](../../src/management/transport.rs) · [会话建立](../../src/gpui_session/connection.rs)

Handy Desk 自动生成设备证书，并在完成身份验证的加密通道上交换证书，以校验串流启动请求。该通道在会话期间持续发送心跳。连接断开、访问授权撤销或心跳过期时，主机结束串流。[主机会话](../../src/management/sunshine_session.rs)

One-KVM 原生连接在授权握手中标识自己的传输类型，浏览器通过 One-KVM 的 WebRTC 和硬件采集接口工作。[原生会话入口](../../src/gpui_session/connection.rs) · [One-KVM](../../one-kvm/)

Handy Desk 默认使用 TCP 21118 建立设备授权通道，使用 TCP 47984、48010 和 UDP 47998–48000 建立 Sunshine 媒体会话。跨路由直连时需让控制端能够访问这些端口。Sunshine 管理接口固定在主机的 IPv4 回环地址上。[主机进程](../../src/management/sunshine_host.rs)

桌面控制端给每个远程画面创建独立的 GPUI 窗口进程，以隔离 Moonlight 的进程级媒体状态。同一被控端的多个输出各使用独立的 Sunshine 配置、证书、端口组和租约。额外输出以主端口组为基准，每项增加 32。音频由默认输出提供。被控端启动时读取可用屏幕，调整连接的显示器后重启被控端可更新列表。[多窗口和多屏验收](../testing/lan-direct.md)

## 当前默认值与待验收项

界面、连接账号和地址由 Handy Desk 管理。桌面宿主作为 Handy Desk 管理的独立进程运行，
移动端只包含控制端。源代码中当前默认请求为 **H.264 SDR、720p60、
6,000 kbps、立体声 Opus**。实际收到的画面尺寸、帧率和码率需要单独记录，
不能从请求值或屏幕刷新率推定。

下一步先用固定画面、网络条件和发布构建测出各平台基线，分开看接收、解码、
提交和实际呈现，确认瓶颈后再一次改一项。原生构建与打包验证不替代实机
串流性能验收。见[串流诊断与测量计划](stream-diagnostics.md)。
