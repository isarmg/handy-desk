# RustDesk 宿主接入合同

`crates/management` 是原生应用中的设备管理代码。`device_management::protocol` 重导出 `server/crates/protocol` 中的共享设备合同。

## 宿主负责

1. 使用现有 Tokio runtime，按应用角色运行管理任务。统一桌面程序的控制和被控角色各持有设备凭据，移动端只登记控制角色。
2. 在用户登录时调用 `/device-management/v4/account/enroll`，由服务端登记该账号下的安装身份和角色。账号密码只用于登录请求，后续管理通道使用随机设备凭据。
3. 在账号登录前持久保存安装身份。重复登录使用同一安装 UUID，已有绑定时也复用设备凭据。
4. 将凭据保存在正确用户/服务上下文的受保护存储中，不放入 URL、日志、命令参数或执行事实。
5. 实现 `RustDeskHost::diagnostics`，直接读取进程内真实状态。未实际接入时报告 `DiagnosticSnapshot::awaiting_integration()`，不能用测试夹具宣称 ready。
6. 实现异步 `Journal`。create 必须原子排他，replace 必须持久提交；保留 operation ID 与不可变指纹、绑定和已确认摘要。已确认记录可以压缩为去重事实，不能直接删除。存储需要独占宿主安装命名空间，并限制未收存结果数量（最多 4096）。
7. 持有 `ManagerConnection::run` 的任务，传入 watch shutdown；退出或撤销时先停止投递，再等待返回。watch sender 被释放也必须视为关闭。

## 组装接口

通过 `Capabilities` 声明 `backend = rustdesk`、`execution_mode = embedded` 和实际平台。构建 `Executor::new_with_capabilities(binding, capabilities, native_host, native_journal)` 并持有 `Arc`。

`ManagerConnection::new` 只接受受保护绑定配置中的 WSS 地址和独立 credential。调用其异步 `run(binding, capabilities, executor, health_receiver, shutdown_receiver)`；宿主用 HealthObservation 上报带采集时间的诊断观察与 addresses（IP/域名及端口）。只给被控端上报真实可连接地址，最多四个；控制端始终发送空地址数组。观察超过 30 秒后撤回地址，正常心跳每 15 秒上报一次，服务端在 45 秒或离线后停止向控制端提供旧地址。无须新的 runtime 或独立服务。桌面 GUI 通过已有原生 IPC 与管理后台交互。

当前合同只允许 `ReadDiagnostics`；结果在宿主 journal 中先持久化，Server 提交后返回指纹与报告摘要，校验后才能压缩。WSS 中断不会取消已开始的执行，重连补交同一结果。RustDesk 的配置、对等连接认证和媒体链路继续由 RustDesk 自己持有。

桌面原生宿主的具体实现位于 `crates/native-management` 和 `src/management`，包含 enrollment UI、平台存储和启动/正常关闭 hook，见 [原生管理接入](native-management.md)。`crates/management` 继续独立于媒体实现。

## 控制权限观察

在调用 run() 前订阅 `let policy = connection.access_policy();`。服务端在 Hello 后及每 5 秒更新角色和获授权设备。控制端收到被控设备按顺序设置的连接地址，被控端收到获准接入的控制端。HTTP `/device-management/v4/access` 接受已登记的设备凭据并返回同样的快照。

宿主通过 `policy.borrow().as_ref().and_then(|observation| observation.policy())` 获取当前仍在租约内的列表，或用 `AccessObservation::permits(&peer_binding)` 检查已认证的完整安装绑定。每次使用都必须检查；不能缓存一次 true 作为永久许可。30 秒租约使用单调时钟，断线、撤销和退出清空观察，过期副本也返回无效。策略含后台专用的配对证明密钥，不能直接传给 GUI；默认无授权，未绑定和已撤销实例不下发。授权在实例两侧是同一份关系，实例更换凭据后安装绑定更新。

原生管理适配层在已有加密握手之后验证双方的配对证明，绑定 manager_id/device_id/installation_id、随机数和实际主机公钥；拒绝无有效授权的新会话，并关闭被撤销的既有会话。`crates/management` 仅提供租约观察；具体证明和连接 hook 位于原生管理库及应用适配层。

硬件设备、编码器、编码格式、画质、帧率由 RustDesk 主控端选择并与被控端协商，native client 不接受服务端远程修改这些设置的任务。
