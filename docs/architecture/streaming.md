# 原生串流

XSCC 桌面和移动应用连接 XSCC 设备时默认使用 Sunshine 和 Moonlight。Windows、Linux 和 macOS 安装包包含裁剪后的 Sunshine。Android、iOS 和 iPadOS 包含控制端的 Moonlight 静态库。

- Sunshine 提供桌面采集、编码、音频和输入。XSCC 管理宿主进程和本地身份，通过回环 HTTPS 登记控制端的公开证书，并管理最长五秒的会话租约。串流启动校验实际 TLS 客户证书，租约撤销和过期会清理对应的串流。[主机源码与构建](../../vendor/sunshine/SOURCE.md) · [主机适配器](../../crates/sunshine-host/src/lib.rs)
- Moonlight 核心提供客户端媒体和输入协议。Rust 控制模块通过 XSCC 的双向 TLS 接口获取启动参数，只接受已验证地址上的加密 RTSP。应用将 H.264 解码、Opus 播放和键鼠事件接到现有 GPUI 会话。桌面解码使用 FFmpeg，Android 使用 MediaCodec，iOS 使用 VideoToolbox。[启动接口](../../crates/sunshine-host/src/stream_control.rs) · [客户端会话](../../src/gpui_session/moonlight_session.rs) · [解码适配](../../src/gpui_session/moonlight_video.rs)
- XSCS 负责设备归属和共享授权。XSCC 逐个尝试地址，仅在校验主机身份与会话许可后交付选中的地址。GameStream 连接仍需独立校验服务端证书并绑定同一设备授权。[认证连接](../../src/management/transport.rs)

控制端在加密授权通道上提交本机的设备证书。该通道在会话期间持续发送心跳。连接断开、访问授权撤销或心跳过期时，主机停止续租并结束串流。配对使用应用管理的设备证书和 XSCS 的账号授权。[主机会话](../../src/management/sunshine_session.rs)

One-KVM 原生连接在授权握手中标识自己的传输类型，浏览器通过 One-KVM 的 WebRTC 和硬件采集接口工作。[原生会话入口](../../src/gpui_session/connection.rs) · [One-KVM](../../one-kvm/)

XSCC 默认使用 TCP 21118 建立设备授权通道，使用 TCP 47984、48010 和 UDP 47998–48000 建立 Sunshine 媒体会话。跨路由直连时需让控制端能够访问这些端口。Sunshine 管理接口固定在主机的 IPv4 回环地址上。[主机进程](../../src/management/sunshine_host.rs)
