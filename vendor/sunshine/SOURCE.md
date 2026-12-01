# 内置 Sunshine 主机

本目录直接维护 Sunshine `v2026.914.233613` 源码，基线为 `63d35f702ee9e362e43263742981836ec0710384`。其中的 Simple-Web-Server 基于 Sunshine 对应的 `546895a93a29062bb178367b46c7afb72da9881e`，为绑定实际 TLS 客户证书保留了请求 socket 接口。原始许可和声明随源码提供。[Sunshine 源码](https://github.com/SunshineStream/Sunshine/tree/63d35f702ee9e362e43263742981836ec0710384) · [Simple-Web-Server 源码](https://github.com/LizardByte-infrastructure/Simple-Web-Server/tree/546895a93a29062bb178367b46c7afb72da9881e)

该版本只提供一个桌面串流入口。采集、视频编码、音频、输入和 GameStream 继续使用 Sunshine。构建无需 Node、Vite 或 Qt。源树裁掉了上游 Web、托盘、应用目录及脚本启动、UPnP、设备广播、原版 PIN 配对协议和上游发布专用打包模式。桌面平台的原生服务、驱动和采集权限资源随源码保留。

Handy Desk 使用内部启动入口管理宿主并预置设备身份。本地管理固定监听 IPv4 回环。主机适配器在 `POST /api/managed/clients` 登记控制端公开证书和已验证的 SHA-256 指纹。重复登记同一有效证书返回已有设备，禁用后需要新的授权处理。控制端通过 `POST /managed/stream` 请求启动，主机校验实际 TLS 客户证书和最长五秒的租约。待激活和活跃串流均检查租约。RTSP 协商限定为内置 Moonlight 使用的 H.264 SDR、立体声和会话标识，加密覆盖媒体和控制消息。

每个并行采集进程使用自己的私有配置目录。可选的 `capture.json` 记录 `base_port` 与 `output_name`。主配置的端口是 47989，其他配置以 32 为步长分配端口，最多八个配置。主配置可以将 `output_name` 留空，让采集后端选择默认输出。主进程启动时将可采集输出名称写入 `outputs.json`，当前输出排在首位。指定输出的配置在输出不可用时停止采集。主配置管理系统音频和手柄。并行会话共享宿主的键盘焦点与鼠标指针。由于 macOS 的 libvirtualhid 只支持在主显示器内注入鼠标事件，副显示器会话保留视频和键盘，并禁用鼠标输入。

## 构建

在 Handy Desk 根目录准备目标平台的第三方源码和 FFmpeg。脚本会验证源码提交和 FFmpeg 的 SHA-256，并将构建依赖放入 Git 忽略的路径。

```sh
python3 scripts/prepare-sunshine-dependencies.py --ffmpeg-dir /path/to/sunshine-ffmpeg
cmake -S vendor/sunshine -B build/sunshine -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DFFMPEG_PREPARED_BINARIES=/path/to/sunshine-ffmpeg
cmake --build build/sunshine --target sunshine
```

Linux 无 CUDA 工具链时可以加 `-DCUDA_FAIL_ON_MISSING=OFF`。运行本地 HTTPS 登记和租约测试时，准备依赖加 `--tests`，配置加 `-DBUILD_TESTS=ON`，再构建 `test_sunshine`。Windows 和 macOS 的依赖素材可分别用 `--platform windows-amd64` 和 `--platform macos-arm64` 准备，编译仍需目标平台工具链。[Linux 构建依赖](../../.github/workflows/native-streaming.yml)

[Handy Desk 串流接入状态](../../docs/architecture/streaming.md)
