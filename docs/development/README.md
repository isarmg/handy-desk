# 开发与验证

使用 Rust 1.100.0 和[原生构建依赖](build-toolchain.md)。桌面应用默认启用被控功能，从仓库根目录运行。

```sh
cargo run --locked -p desktop-app
cargo fmt --manifest-path apps/desktop/Cargo.toml -- --check
cargo clippy --locked -p desktop-app --all-targets --no-deps -- -D warnings
cargo test --locked -p desktop-app -p device-management -p native-management
```

[移动端](../platforms/mobile.md)启用 `mobile-management,mobile-session`。Windows 安装与驱动测试、Linux Wayland 捕获和 macOS 屏幕录制分别使用对应的[平台流程](../README.md)。账号服务和 One-KVM 各自使用独立的 Cargo 锁文件。[服务端验证](../../server/docs/development.md) · [One-KVM 构建](../../one-kvm/docs/managed-kvm-operations.md)

测试从公开操作验证连接、权限、持久化和恢复。提交前执行[实机验收](../testing/readiness.md)中受改动影响的项目。实机记录需注明系统、设备及构建提交。

共享设备协议位于 `server/crates/protocol`。修改字段、设备绑定或授权时，同时核对独立 Server、内嵌 Server 和原生应用。[编码规则](defensive-programming.md)
