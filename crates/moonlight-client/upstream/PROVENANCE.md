# Moonlight 依赖源码

| 组件 | 固定提交 | 许可证 |
| --- | --- | --- |
| Moonlight Common C | [b618ef257573b49d779ed8bf47ff1f46deca7154](https://github.com/moonlight-stream/moonlight-common-c/tree/b618ef257573b49d779ed8bf47ff1f46deca7154) | [GPL v3](moonlight-common-c/LICENSE.txt) |
| Moonlight ENet | [98dbb897ac4a7208038e0782cddedf89dcf0723a](https://github.com/cgutman/enet/tree/98dbb897ac4a7208038e0782cddedf89dcf0723a) | [MIT](moonlight-common-c/enet/LICENSE) |
| nanors | [a9b1636f9c98dbfdd0daeaf6982ccd24d1c30f29](https://github.com/sleepybishop/nanors/tree/a9b1636f9c98dbfdd0daeaf6982ccd24d1c30f29) | [MIT](moonlight-common-c/nanors/LICENSE) |

ENet 和 nanors 提交来自 Moonlight Common C 固定提交的子模块记录。导入保留原始字节，范围包括 Moonlight 的 `src`、CMake 源文件和许可证，ENet 的 CMake、编译输入与许可证，以及 Moonlight CMake 直接编译或包含的 nanors 文件与许可证。

XSCC 增加 `LiWasConnectionTerminated`，由拥有会话的工作线程轮询。未设置终止回调时，核心无需启动额外线程。XSCC 的授权接口提供串流启动参数，已移除原版 `/launch` 和 `/resume` 使用的查询参数接口。

| 来源归档 | SHA-256 |
| --- | --- |
| [Moonlight Common C](https://codeload.github.com/moonlight-stream/moonlight-common-c/tar.gz/b618ef257573b49d779ed8bf47ff1f46deca7154) | `fc32098cbffec8a5c8b01c13a434692ef563d177c647e8ca2dd02de39b833ca4` |
| [Moonlight ENet](https://codeload.github.com/cgutman/enet/tar.gz/98dbb897ac4a7208038e0782cddedf89dcf0723a) | `3ae998c53eeaf5a4ff50076174764afa493f3517eb6aab7b1f2f0e29d8c58477` |
| [nanors](https://codeload.github.com/sleepybishop/nanors/tar.gz/a9b1636f9c98dbfdd0daeaf6982ccd24d1c30f29) | `cb12a4598d5a99f6bcc4633b684fdac7a87c7d627a81d986080840c63fd2db0f` |
