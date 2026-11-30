# Remote access architecture

The server, shared device protocol and applications are maintained in this
repository. Management and native session messages use protocol revision 4.

## Ownership

| Boundary | Source owner | Runtime responsibility |
| --- | --- | --- |
| Device management contract | `server/crates/protocol` | Typed requests, immutable role/backend, policy and task messages |
| Authority and persistent state | `server/crates/server` | Accounts, per-device grants, credentials, leases and durable receipts |
| Device HTTP / WebSocket boundary | `server/crates/server/src/http/` | Account login, input parsing and management connection lifetime |
| Device executor | `crates/management` | Management stream, task execution and acknowledged journal |
| Native identity | Handy Desk `crates/native-management` | Protected binding files, enrollment, live permits and channel-bound proofs |
| Handy Desk desktop media | `vendor/sunshine` and `crates/moonlight-client` | Desktop capture, encrypted GameStream, audio and input |
| One-KVM native media | `crates/session-transport` | Encrypted TCP control and authenticated bounded UDP video/audio |
| Native frame decoding | `libs/scrap` | Decoder selection and platform pixel buffers |
| Local platform operations | Handy Desk `src/management/owner.rs` | Typed host display requests outside identity management |
| Frame lifetime contract | Handy Desk `crates/session-model` | Borrowed pixels, extent/stride and submission receipt |
| Shared presentation and input fields | Handy Desk `crates/native-ui` | GPUI resources, Maple fonts and controls; no capture/codec dependency |
| Desktop / mobile applications | Handy Desk `apps/desktop`, `apps/mobile` | Native application lifecycle and platform interaction |
| Bare-metal KVM | Handy Desk `one-kvm` | Existing capture/HID/WebRTC/ATX/virtual media with the same native identity and session transport |

The root core package keeps its existing library and service output names.
Native applications use the root Cargo lock. The server has its own lock file.
One-KVM builds from its own manifest and shares management and transport sources.

## Handy Desk desktop-host sessions

Handy Desk desktop and mobile controllers use Sunshine/Moonlight for Handy Desk desktop
hosts. Handy Desk Server remains responsible for identity and sharing, and GPUI owns the
native interface. See [native streaming](streaming.md) for this path and its
validation limits.

## One-KVM native TCP/UDP flow

1. A user signs in with an account and password. The application creates a local
   device credential for its role and stores the returned binding securely.
2. The host listener owns its UDP receiver and issues weak registration leases
   to accepted TCP connections. Closing one listener cannot affect another or
   allow an old connection to register on a replacement listener.
3. Controllers try the host's addresses in order. Encrypted TCP binds both
   device proofs to the host identity. Devices recheck current account ownership
   and grants for the lifetime of the session.
4. The connection owns the transport. Capture producers share its bounded media
   sender and epoch/frame sequence ledger. TCP control never shares a video
   socket-write queue. Low and high refresh rates use this same path.
5. Local epoch ownership is installed before its message can be observed by the
   peer. Queue drops signal a reference gap; only a valid keyframe resumes a
   dependent video sequence. Expired audio is discarded on intake.
6. Decoder buffers cross into presentation through a small frame interface;
   extracting the UI does not add a pixel copy or change the meaning of receive,
   decode or UI submission counters.
7. Connection closure revokes all producer leases and unregisters UDP before
   releasing the transport owner. Display removal still waits for existing GPU
   retirement/quarantine checks. Adding a virtual screen never promotes it to
   the primary screen automatically.

## Account data

Install with a fresh schema revision 5 database. A controller sees online hosts
owned by the same account and hosts whose owners granted access to that account.
The React management web application changes grants on the server. A refreshed
lease removes revoked connections from both ends.

## Validation and changed runtime paths

The architecture check in `.github/scripts/check-system-architecture.py` guards
dependency direction and source ownership. Existing native product workflows
compile desktop host/controller, Android, iOS, Linux, macOS and bare-metal KVM.
The extracted transport tests use real loopback TCP/UDP sockets, including
fragmented video, audio scheduling, control isolation, epoch cancellation,
listener replacement and revocation. Management tests exercise protected
storage, enrollment, policy expiry, execution receipts and KVM recovery.

The required runtime changes are enrollment and capability validation, the
native session revision check, explicit listener ownership, unified media
producer queues, typed local display IPC and shared UI resource paths.
Handy Desk Server device HTTP/WebSocket routing and the explicit offline observation upgrade
change with the shared protocol. Administrative authentication, CSRF/origin
checks, durable task semantics, GPU retirement guards and hardware fallbacks
remain owned by their existing components.

Build and unit-test results do not establish physical-device frame rates or
virtual-display stability. This refactor task does not install applications,
run a production database migration, deploy Handy Desk Server or create a virtual screen.
