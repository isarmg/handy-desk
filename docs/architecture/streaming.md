# 原生串流

XSCC 将 Sunshine 主机和 Moonlight Common C 客户端核心纳入源码仓库。Sunshine 使用裁剪后的本地管理接口，Moonlight 以静态库方式构建。桌面产品负责主机和控制端界面，Android、iOS 和 iPadOS 的产品范围为控制端。

- Sunshine 提供桌面采集、编码、音频和输入。XSCC 的主机适配器通过回环 HTTPS 登记控制端的公开证书，并管理最长五秒的会话租约。启动和恢复校验实际 TLS 客户证书，租约撤销和过期会清理对应的串流。[主机源码与构建](../../vendor/sunshine/SOURCE.md) · [主机适配器](../../crates/sunshine-host/src/lib.rs)
- Moonlight 核心提供客户端媒体和输入协议。Rust 控制模块通过双向 TLS 获取启动参数，只接受已验证地址上的加密 RTSP。Moonlight 桥接在单个工作线程上交付有界 H.264 帧和 Opus 音频包。Linux 的 H.264 适配器将解码结果转换为现有 GPUI 的 NV12 帧。[启动接口](../../crates/sunshine-host/src/stream_control.rs) · [客户端核心](../../crates/moonlight-client/README.md) · [Linux 解码适配](../../src/gpui_session/moonlight_video.rs)
- XSCS 负责设备归属和共享授权。XSCC 逐个尝试地址，仅在校验主机身份与会话许可后交付选中的地址。GameStream 连接仍需独立校验服务端证书并绑定同一设备授权。[认证连接](../../src/management/transport.rs)

当前桌面和移动应用仍通过既有会话后端启动远控。切换原生会话需要在受管通道中绑定设备授权与两端的公开证书，并将证书登记、租约续期、音视频播放和输入接入应用包验证。One-KVM 浏览器通过其 WebRTC 和硬件采集接口工作，One-KVM 原生连接依赖当前共用的传输层。[原生会话入口](../../src/gpui_session/connection.rs) · [One-KVM](../../one-kvm/)
