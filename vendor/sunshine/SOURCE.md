# 内置 Sunshine 主机

本目录直接维护 Sunshine `v2026.914.233613` 源码，基线为 `63d35f702ee9e362e43263742981836ec0710384`。其中的 Simple-Web-Server 基于 Sunshine 对应的 `546895a93a29062bb178367b46c7afb72da9881e`，为绑定实际 TLS 客户证书保留了请求 socket 接口。原始许可和声明随源码提供。[Sunshine 源码](https://github.com/SunshineStream/Sunshine/tree/63d35f702ee9e362e43263742981836ec0710384) · [Simple-Web-Server 源码](https://github.com/LizardByte-infrastructure/Simple-Web-Server/tree/546895a93a29062bb178367b46c7afb72da9881e)

该版本只提供一个桌面串流入口。采集、视频编码、音频、输入和 GameStream 继续使用 Sunshine。构建无需 Node、Vite 或 Qt。源树裁掉了上游 Web、托盘、应用目录及脚本启动、UPnP、交互式 PIN 和上游发布专用打包模式。桌面平台的原生服务、驱动和采集权限资源随源码保留。

本地管理固定监听 IPv4 回环。XSCC 通过固定服务端证书的 HTTPS 批准配对、禁用设备和续期。启动与恢复绑定实际 TLS 客户证书并要求有效租约，租约最多持续五秒。待激活和活跃串流均检查租约。主机固定启用加密。

## 构建

在 XSCC 根目录准备目标平台的第三方源码和 FFmpeg。脚本会验证源码提交和 FFmpeg 的 SHA-256，并将构建依赖放入 Git 忽略的路径。

```sh
python3 scripts/prepare-sunshine-dependencies.py --ffmpeg-dir /path/to/sunshine-ffmpeg
cmake -S vendor/sunshine -B build/sunshine -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DFFMPEG_PREPARED_BINARIES=/path/to/sunshine-ffmpeg
cmake --build build/sunshine --target sunshine
```

Linux 无 CUDA 工具链时可以加 `-DCUDA_FAIL_ON_MISSING=OFF`。Linux 上的系统构建依赖见 [CI 安装步骤](../../.github/workflows/native-streaming.yml)。运行本地 HTTPS 和配对测试时，准备依赖加 `--tests`，配置加 `-DBUILD_TESTS=ON`，再构建 `test_sunshine`。Windows 和 macOS 的依赖素材可分别用 `--platform windows-amd64` 和 `--platform macos-arm64` 准备，编译仍需目标平台工具链。

[XSCC 串流接入状态](../../docs/architecture/streaming.md)
