# Locally maintained platform and protocol source

The revisions record the source of each import. Builds use only these local paths.

| Directory | Source | Revision |
| --- | --- | --- |
| [apple-framework-bindings](apple-framework-bindings/) | https://github.com/yury/cidre | `f05c4288f9870c9fab53272ddafd6ec01c7b2dbf` |
| [async-websocket](async-websocket/) | https://github.com/rustdesk-org/tokio-tungstenite | `c241b11b03de4881faf1ecd2fe6e867c92f3013b` |
| [audio-device-io](audio-device-io/) | https://github.com/rustdesk-org/cpal | `96d4da121b7d949677ac5b6887413a9185fd7f39` |
| [clipboard-access](clipboard-access/) | https://github.com/rustdesk-org/arboard | `c7d5781f563176df9efd8df6287e823fb1b9bed5` |
| [clipboard-change-monitor](clipboard-change-monitor/) | https://github.com/rustdesk-org/clipboard-master | `522fafb65edfe7939cf63fa797f916569ecab595` |
| [desktop-event-loop](desktop-event-loop/) | https://github.com/rustdesk-org/tao | `288c219cb0527e509590c2b2d8e7072aa9feb2d3` |
| [desktop-wallpaper](desktop-wallpaper/) | https://github.com/rustdesk-org/wallpaper.rs | `ce4a0cd3f58327c7cc44d15a63706fb0c022bacf` |
| [global-input-events](global-input-events/) | https://github.com/rustdesk-org/rdev | `0904f23ce496e255461a98848b85c11fa5a62eab` |
| [gpu-rendering](gpu-rendering/) | https://github.com/gfx-rs/wgpu | `3b3506ea31154edc04de64debda0e780cba2639c` |
| [linux-input-device](linux-input-device/) | https://github.com/rustdesk-org/evdev | `cec616e37790293d2cd2aa54a96601ed6b1b35a9` |
| [local-ipc](local-ipc/) | https://github.com/rustdesk-org/parity-tokio-ipc | `d0ae39bffe5d5a3e8d82a1b6bcb1ca5a9b2f1c01` |
| [machine-identity](machine-identity/) | https://github.com/rustdesk-org/machine-uid | `381ff579c1dc3a6c54db9dfec47c44bcb0246542` |
| [opus-audio](opus-audio/) | https://github.com/rustdesk-org/magnum-opus | `588c6e1f9ed50c3a01fa64f3bd3e7cdb0378a114` |
| [property-testing](property-testing/) | https://github.com/proptest-rs/proptest | `3dca198a8fef1b32e3a66f1e1897c955b4dc5b5b` |
| [settings-storage](settings-storage/) | https://github.com/rustdesk-org/confy | `83db9ec19a2f97e9718aef69e4fc5611bb382479` |
| [sleep-inhibition](sleep-inhibition/) | https://github.com/rustdesk-org/keepawake-rs | `64d568586dd16551d02120e19668d2b0fec8e3c9` |
| [system-font-discovery](system-font-discovery/) | https://github.com/zed-industries/font-kit | `94b0f28166665e8fd2f53ff6d268a14955c82269` |
| [system-information](system-information/) | https://github.com/rustdesk-org/sysinfo | `90b1705d909a4902dbbbdea37ee64db17841077d` |
| [websocket-protocol](websocket-protocol/) | https://github.com/rustdesk-org/tungstenite-rs | `efce47e5364f00a63302cf07ab1fb13ded478914` |
| [x11-input-method](x11-input-method/) | https://github.com/zed-industries/xim-rs | `16f35a2c881b815a2b6cdfd6687988e84f8447d8` |

`zed-scap` 0.0.8-zed uses the published crate from the same source revision
`4afea48c3b002197176fb19cd0f9b180dd36eaac`. `tray-icon` 0.21.3 uses published
revision `a0081a3b833ab3382d2c8d2142df76ccaabaadf6`, which has the same Rust
source as the former snapshot at `0a5835b0e6828e37a1f781de9c2d671ae7a939e6`.
Both archives carry the original license texts and their Cargo checksums.
