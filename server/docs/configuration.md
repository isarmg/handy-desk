# 配置与生效

`handy-desk-server --root ROOT` 读取 `ROOT/config/config.json`。ROOT 只能显式传入绝对路径，安装工具的默认位置为 `/opt/isarmg/handy-desk-server`。JSON 拒绝重复键、未知字段及不符合当前契约的类型与业务值。

[配置样例](../config/config.json.example)及 `crates/server/src/config_definition.rs` 是产品字段、默认值和校验的来源。`data_dir` 默认 ROOT/state；明确设置物理绝对路径后，私有数据库和配套密钥可以整体外置。ROOT/logs、ROOT/run 仍在安装根内；状态不得与程序、配置、日志、运行或维护目录重叠。

配置由管理员控制：直属目录 root 所有、0700 或 0750，文件 root 所有、0600 或 0640、单硬链接且与父目录同组；不得有额外访问或默认 ACL。服务账号按实际组权限只读。运行程序不会为了加载文件而改属主、权限或创建文件；管理员修改后需重启服务。

`bind` 选择监听地址，`log_level` 选择结构化日志等级。`development` 用于显式回环 HTTP 开发模式；生产管理会话要求浏览器 HTTPS 来源。只有未绑定发行源码的 debug 构建允许使用开发目录 Web 资源和开发用户所有的私有配置。

产品前缀环境变量的明确映射见 `crates/server/src/config.rs`，优先于 JSON；命令行只选择 ROOT。包内工具的只读维护核对当前材料和实际有效配置，诊断不输出凭据。业务程序没有代理或访客 IP 配置。

## 可选紧凑授权刷新

独立 Handy Desk Server 与随 Handy Desk 源码维护的 Handy Desk Server 服务端均默认关闭此模式。安装或升级到支持此选项的服务端后，可在现有 `ROOT/config/config.json` 中写入 `"compact_policy": true`。省略该字段或设为 `false` 均维持原有模式。沿用已安装的 systemd 服务和原有文件权限，不需要改服务单元或 `state.conf`。

重启服务后，在新版 Handy Desk 的控制端和被控端重启管理后台或恢复管理连接，无需重新登记。它们仅在已认证并核对绑定的身份响应中收到明确声明后使用新模式。同一协议合同下，未启用此模式的服务端和 One-KVM 的管理连接仍使用 v4。代理应原样转发身份响应中的 `x-device-management-subprotocol`，不要注入或合并该响应头。收到异常声明或认证错误时不改用 v4 重试。

连接稳定、授权关系不变时，完整策略约每 60 秒刷新；小型权威确认仍由管理心跳触发。30 秒有效期不变；明确撤销或管理 WSS 实际断开仍立即清除相应授权。此模式不改变局域网直连的心跳，也不保证实际断线后串流继续。

停用后重启服务和相关 Handy Desk 管理后台或恢复管理连接。在当前安装中切换此选项不需要迁移数据库或设备凭据；旧安装和旧客户端不属于当前管理合同。
