# 设备管理协议 v4

账号登录和被控服务激活使用下述 v4 HTTP 接口。设备身份、连接、授权和解绑分别使用 `/device-management/v4/identity`、`/device-management/v4/connect`、`/device-management/v4/access` 和 `/device-management/v4/unbind`。管理员设备 API 位于 `/api/v1/rustdesk/`。 [账号 API](access-control.md)

Hello 绑定 manager_id、device_id、installation_id；能力声明允许 backend=rustdesk 或 one_kvm、execution_mode=embedded；backend 和 role 均为必填字段，必须与实例创建时的固定类型和角色一致，携带客户端版本、平台与诊断能力。管理通道认证不等于 RustDesk 对等会话授权。

当前唯一业务命令 ReadDiagnostics 返回集成状态和所属引擎的实际版本：RustDesk 使用 rustdesk_version，One-KVM 使用 one_kvm_version，不能混填。awaiting_integration 不得携带伪造的运行身份；ready 必须有实际运行版本。配置下发、应用管理、原生对等会话配对和服务控制不属于当前管理任务合同。

WSS 消息最多 64 KiB，报告预留信封空间。Server 先保存任务再投递；嵌入库先通过宿主 Journal 保存结果再发送。ResultAccepted 校验操作指纹与报告摘要，提交后才能压缩已收存结果。日志不包含凭据。

Handy Desk 通过 `POST /device-management/v4/account/enroll` 提交 `username`、`password`、`installation_id`、`credential`、`name` 和 `role: "controller"`。返回的 `Binding` 是主控和被控服务共同使用的公开身份。

被控服务生成独立的安装 UUID 和凭据。主控使用自己的 Bearer 凭据调用 `POST /device-management/v4/host-activation`，提交被控服务的 `installation_id` 和 `credential_sha256`，得到 `ticket` 和 `binding`。被控服务使用 `POST /device-management/v4/host-activation/redeem` 提交 `ticket`、本地 `installation_id` 及 `credential`。凭据和票据均为 64 位小写十六进制字符串，摘要是对凭据字符串字节计算的 SHA-256。票据有效期为 120 秒，兑换重试须携带同一票据和原始参数。

两个角色使用各自的 Bearer 凭据和 WebSocket，公开设备 ID 相同。仅解绑被控服务时主控继续登录，共享授权保留供重新激活。主控解绑同时失效两边的凭据。

One-KVM 使用管理员创建的配对实例，通过 `/device-management/v4/pairing` 和 `/device-management/v4/enroll` 完成授权码解析和登记。Heartbeat 必须携带 `addresses`。控制端发送空数组，被控端报送可连接的 IP 或域名。硬件与编码设置留在对应客户端和设备。 [角色、授权及租约](access-control.md)

授权列表包含保密的实例对会话证明密钥，仅供实例后台完成通道绑定的双向挑战证明；不得出现在 GUI、日志或持久执行记录中。接口两端必须使用同一当前合同，按输入内容和身份约束校验，不按发行版本猜测兼容性。

One-KVM 的 Linux ARM64 / ARMv7 能力、双端实例与旧库升级边界见 [One-KVM 接入](one-kvm.md)。原生 RustDesk 控制端可授权连接 One-KVM 被控端，AccessPolicy/AccessPeer 不增加类型字段，以保持现有客户端解析兼容。
