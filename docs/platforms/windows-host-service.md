# Windows GPUI host lifecycle

The Windows MSI installs `native-host` support in `Program Files\Handy Desk\handy-desk.exe`.
The device page has a fixed toolbar above one device list. Select 「设置」 on its first row,
「本机」, to expand the host settings in place. Select 「管理被控」 to request administrator
approval for a headless helper that accesses the installed Host service.

## Service and configuration

Run a newer MSI over the installed MSI to upgrade. Windows Installer replaces the
LocalSystem service and program files in one transaction and retains the service
data directory and virtual display configuration. Use Windows Settings or
`msiexec /x <package.msi>` to uninstall. An installation from the old EXE requires
one uninstall before switching to MSI.

- `handy-desk.exe --install-service-only`: administrator-only, creates and starts the
  automatic LocalSystem service `Handy Desk Host`. An existing service must refer to the
  same installed executable and `--service` command. A conflict is an error, never
  silently replaced. The command returns nonzero on failure.
- `handy-desk.exe --service`: Windows service dispatcher. Its existing native
  session supervisor launches the same executable with `--server` as SYSTEM in
  the active Windows session. That process runs actual desktop capture, encoded
  transport, input, and the single management owner.
- `handy-desk.exe` opens the main window. After administrator approval, its helper forwards
  local host settings operations to the service. The local settings report a missing or stopped service.
- `handy-desk.exe --uninstall-service-only`: stops and deletes only a matching
  service, returning nonzero on failure. It preserves management identity and
  configuration. This is an administrative recovery command.

Management uses the existing protected main IPC. Only this host build permits a
SYSTEM owner and an elevated administrator client, with the same executable
verified on both ends. Other IPC message authorization and controller same-user
verification are unchanged. The service commands and elevated helper require the
Program Files installation.

The service owner stores its installation UUID, binding and credentials in the
system account's Known Folder LocalAppData `handy-desk-management` directory, with existing
private DACL enforcement. Uninstall keeps this directory; reinstall therefore
keeps identity. There is no second user-profile host identity.

Sign in from the main window, then select 「启用被控」 in the expanded 「本机」 row. The controller
and service use the same server device ID with separately scoped local credentials.
Set the TCP listener port in that row. Its default is 21118. Enter up to four
reachable IP addresses or domains, separated by commas. An explicit port can identify a
forwarded port. A list left empty reports the default interface and the active local port.

The host refuses connections until bound. A controller can select a device shared with
its account. The session requires a current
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
