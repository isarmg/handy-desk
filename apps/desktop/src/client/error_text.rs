use std::fmt::Display;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Operation {
    SignIn,
    SignOut,
    Reconnect,
    Refresh,
    OpenHost,
    ActivateHost,
    DisableHost,
    SaveAddress,
    ReadPort,
    SavePort,
    Sharing,
    VirtualDisplay,
    Connect,
    ReadOutputs,
    OpenViewer,
    Session,
    Input,
    Media,
    SwitchOutput,
    Frame,
    Cursor,
}

impl Operation {
    fn fallback(self) -> &'static str {
        match self {
            Self::SignIn => "登录失败，请检查服务端地址、账号和密码后重试。",
            Self::SignOut => "退出登录失败，请重试。",
            Self::Reconnect => "重新连接服务器失败，请检查网络后重试。",
            Self::Refresh => "无法刷新设备状态，请重试。",
            Self::OpenHost => "无法打开被控设置，请检查本机被控服务后重试。",
            Self::ActivateHost => "启用被控失败，请确认设备已连接服务器后重试。",
            Self::DisableHost => "停用被控失败，请重试。",
            Self::SaveAddress => "无法保存被控地址，请检查地址后重试。",
            Self::ReadPort => "无法读取监听端口，请重试。",
            Self::SavePort => "无法保存监听端口，请确认端口未被占用后重试。",
            Self::Sharing => "无法更新共享用户，请确认该账号已注册后重试。",
            Self::VirtualDisplay => "虚拟屏幕操作失败，请检查被控设备设置后重试。",
            Self::Connect => "无法连接设备，请检查设备状态、访问权限和网络后重试。",
            Self::ReadOutputs => "无法读取远程屏幕，请检查设备连接后重试。",
            Self::OpenViewer => "无法打开远程屏幕窗口，请重试。",
            Self::Session => "远控会话发生错误，请重新连接。",
            Self::Input => "无法发送键鼠操作，请检查连接后重试。",
            Self::Media => "无法调节画面设置，请检查设备连接后重试。",
            Self::SwitchOutput => "无法切换远程屏幕，请确认该屏幕仍可用后重试。",
            Self::Frame => "无法显示远程画面，请重新连接。",
            Self::Cursor => "无法显示远程光标。",
        }
    }
}

pub(crate) fn text(operation: Operation, error: impl Display) -> String {
    let detail = format!("{error:#}");
    librustdesk::gpui_management::log_client_error(&operation, &detail);
    localized(operation, &detail).to_owned()
}

pub(crate) fn virtual_display_message(status: &str, driver: &str, detail: &str) -> String {
    match status {
        "error" => text(Operation::VirtualDisplay, detail),
        "unsupported"
            if detail.starts_with("请使用 Windows 安装包安装 Handy Desk 主机和虚拟显示驱动") =>
        {
            librustdesk::gpui_management::log_client_error(&Operation::VirtualDisplay, &detail);
            "请使用 Windows 安装包安装 Handy Desk 主机和虚拟显示驱动。".into()
        }
        "unsupported" if driver == "cg_virtual_display" => {
            "虚拟屏幕需要 macOS 27 或更新版本，并且系统必须支持虚拟显示接口。".into()
        }
        "unsupported" => "此设备不支持虚拟屏幕设置。".into(),
        "external_owned" => "虚拟显示驱动由其他程序管理，请检查原驱动的配置。".into(),
        "reboot_required" => "请重启被控设备后再使用虚拟屏幕。".into(),
        _ => detail.to_owned(),
    }
}

fn localized(operation: Operation, detail: &str) -> &'static str {
    match detail.trim() {
        "a binding already exists for this server; recover it first" => {
            "此设备已绑定到该服务器，请先恢复原有绑定后重试。"
        }
        "no pending binding exists for this server"
        | "management response does not match the saved binding" => {
            "无法恢复设备绑定，请确认使用了原来的服务器地址和账号后重试。"
        }
        "management credential rejected" if matches!(operation, Operation::SignIn) => {
            "登录失败，请检查账号和密码。"
        }
        "management credential rejected" => "当前凭据无效，请重新登录。",
        "invalid management server or enrollment input"
            if matches!(operation, Operation::SignIn) =>
        {
            "服务端地址或登录信息无效，请检查后重试。"
        }
        "management server unavailable" | "management authorization unavailable" => {
            "无法连接服务器，请检查服务端地址和网络后重试。"
        }
        "management authorization denied" => "当前账号无权执行此操作，请检查访问权限。",
        "Management authorization expired" => "访问授权已过期，请刷新设备状态后重试。",
        "protected management storage unavailable" => {
            "无法读取或保存本机设备凭据，请重启应用后重试。"
        }
        "Handy Desk Host service is not running. Start it in Windows Services or reinstall Handy Desk Host" => {
            "被控服务未运行，请在 Windows 服务中启动 Handy Desk Host 后重试。"
        }
        "请先在控制端登录账号" => "请先在控制端登录账号。",
        "控制端账号已更改，请重新启用被控" => "控制端账号已更改，请重新启用被控。",
        "尚未确认操作结果，请刷新虚拟显示器状态。" => {
            "尚未确认操作结果，请刷新虚拟显示器状态。"
        }
        "macOS has not confirmed removal of the virtual displays" => {
            "macOS 尚未确认虚拟显示器已移除，请刷新后重试。"
        }
        "虚拟显示器移除尚未完成，请先断开远控会话，再在被控端重试移除。" => {
            "虚拟显示器移除尚未完成，请先断开远控会话，再在被控端重试移除。"
        }
        _ if matches!(operation, Operation::OpenHost)
            && (detail.ends_with("(0x800704C7)") || detail.ends_with("(os error 1223)")) =>
        {
            "已取消管理员授权。"
        }
        _ => operation.fallback(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Operation, localized};

    #[test]
    fn existing_binding_explains_recovery_in_chinese() {
        assert_eq!(
            localized(
                Operation::SignIn,
                "a binding already exists for this server; recover it first"
            ),
            "此设备已绑定到该服务器，请先恢复原有绑定后重试。"
        );
    }

    #[test]
    fn unrecognized_details_use_the_operation_fallback() {
        assert_eq!(
            localized(Operation::SavePort, "unexpected IPC response"),
            "无法保存监听端口，请确认端口未被占用后重试。"
        );
    }
}
