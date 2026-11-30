# Windows GPUI host lifecycle

The Windows installer includes `native-host` support in its single executable,
`Program Files\Handy Desk\handy-desk.exe`. It opens the controller by default. Select
「被控设置」 or pass `--host` to configure the host with administrator approval.

## Service and configuration

- `handy-desk.exe --install-service-only`: administrator-only, creates and starts the
  automatic LocalSystem service `Handy Desk Host`. An existing service must refer to the
  same installed executable and `--service` command. A conflict is an error, never
  silently replaced. The command returns nonzero on failure.
- `handy-desk.exe --service`: Windows service dispatcher. Its existing native
  session supervisor launches the same executable with `--server` as SYSTEM in
  the active Windows session. That process runs actual desktop capture, encoded
  transport, input, and the single management owner.
- `handy-desk.exe --host`: GPUI host configuration, opened with administrator approval.
  It does not start a user-owned fallback manager or copy credentials into the
  interactive user's profile. If the service is absent/stopped, the UI reports it.
- `handy-desk.exe --uninstall-service-only`: stops and deletes only a matching
  service, returning nonzero on failure. It preserves management identity and
  configuration. The installer must not delete application files when this fails.

Management uses the existing protected main IPC. Only this host build permits a
SYSTEM owner and an elevated administrator client, with the same executable
verified on both ends. Other IPC message authorization and controller same-user
verification are unchanged. The host must run from its Program Files installation.
Both service commands and the configuration window reject an untrusted location.

The service owner stores its installation UUID, binding and credentials in the
system account's Known Folder LocalAppData `handy-desk-management` directory, with existing
private DACL enforcement. Uninstall keeps this directory; reinstall therefore
keeps identity. There is no second user-profile host identity.

In host settings, enter the management HTTPS address, account, password, and device
name. Enter up to four reachable IP addresses or domains, separated by commas. Each
entry can include a port. An empty list reports addresses from the default network
interface. The direct listener defaults to TCP 21118. Verify routing and firewall
reachability from the controller to the host.

The host refuses connections until bound. The controlled device and controller each
have their own credentials and can sign in with the same account. A controller can
also select a device shared with its account. The session requires a current
server-issued permit, including when the controller supplies an IP address or
domain manually. Permit checks also enforce revocation during the session. The host
service owns the incoming listener.

## Verification boundary

The Linux development environment cannot verify Windows SCM, UAC, capture/input,
reboot recovery, or secure-desktop behavior. A successful Windows compile is not
physical-device streaming acceptance. Windows tests cover rejected unknown peer
PIDs; existing IPC tests cover executable mismatches. Installed service/UI tests
must verify a non-administrator client is rejected, a different executable is
rejected, service restarts preserve UUID, and an unbound/revoked host rejects both
legacy and managed session attempts.

The desktop UI remains Windows 11 x64 only. Native stdout codec diagnostics and
explicit background service commands additionally accept an x64 Windows Server
kernel with NT 10.0 build 22000 or newer (not domain controllers), so disposable
Server 2025 CI runners can verify these headless paths. This is not desktop,
GPU-performance, or remote-streaming certification for Windows Server. Both paths
retain safe DLL search initialization; no CI environment-variable bypass is used.
