# Authorized only for the disposable CI host service smoke test.
# This starts a LocalSystem service and its local listener on a disposable runner.
param([switch] $ApprovedDisposableRunner)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Write-SmokeFailure([string] $Phase, [System.Management.Automation.ErrorRecord] $Failure) {
    # Public annotations contain only a fixed phase and a numeric source line.
    $location = ''
    if ($Failure.InvocationInfo -and $Failure.InvocationInfo.ScriptName -eq $PSCommandPath -and $Failure.InvocationInfo.ScriptLineNumber -gt 0) {
        $location = ',line=' + $Failure.InvocationInfo.ScriptLineNumber
    }
    Write-Host "::error file=.github/scripts/test-gpui-host-installer.ps1${location},title=Windows host smoke::${Phase} failed; see the assertion in this script."
}

$stage = 'preflight'
trap {
    if ($stage -in @('preflight', 'verify-uninstall')) { Write-SmokeFailure $stage $_ }
    break
}
if (-not $ApprovedDisposableRunner) { throw 'Host service smoke test requires explicit approval' }
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows') {
    throw 'This test may run only on a disposable GitHub-hosted Windows runner'
}
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'An existing elevated token is required; do not bypass UAC'
}
if ($env:PACKAGE_VERSION -notmatch '^\d+\.\d+\.\d+(-beta\.\d+)?$') { throw 'Invalid package version' }
$root = (Resolve-Path "$PSScriptRoot/../..").Path
$profileSuffix = if ($env:NATIVE_BUILD_PROFILE -eq 'stream-debug') { '-debug' } else { '' }
$installer = Join-Path $root "dist/desktop/handy-desk-$env:PACKAGE_VERSION-windows11-x86_64-unsigned$profileSuffix-setup.msi"
$installed = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Handy Desk'
$exe = Join-Path $installed 'handy-desk.exe'
$uninstallRegistry = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall'
$productName = 'Handy Desk Desktop (unsigned)'
$productVersion = ($env:PACKAGE_VERSION -split '-', 2)[0]
$installerLogDirectory = Join-Path $env:RUNNER_TEMP 'host-msi'
$systemProfile = [Environment]::ExpandEnvironmentVariables((Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\S-1-5-18').ProfileImagePath)
$state = Join-Path $systemProfile 'AppData/Local/handy-desk-host'
$identity = Join-Path $state 'installation.uuid'
$sentinel = Join-Path $installed 'preserve-smoke-test.txt'
$servicesBefore = @(Get-CimInstance Win32_Service | Select-Object -ExpandProperty Name)
$driversBefore = @(Get-CimInstance Win32_SystemDriver | Select-Object -ExpandProperty Name)
$sunshine = Join-Path $installed 'sunshine\sunshine.exe'
$firewallNames = @('Handy Desk Host TCP', 'Handy Desk Host UDP', 'Handy Desk Sunshine TCP', 'Handy Desk Sunshine UDP')
if (@(Get-NetFirewallRule -ErrorAction Stop | Where-Object DisplayName -in $firewallNames).Count -gt 0) {
    throw 'Refusing to test over existing Handy Desk firewall rules'
}
function Get-InstallerRegistration {
    Get-ItemProperty -Path "$uninstallRegistry\*" | Where-Object {
        $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq $productName
    }
}
if ('Handy Desk Host' -in $servicesBefore -or (Test-Path $installed) -or
    (Get-InstallerRegistration) -or (Test-Path $state)) {
    throw 'Refusing to test over an existing host installation or management identity'
}
if (-not (Test-Path $installer -PathType Leaf)) { throw 'Host candidate MSI is missing' }
New-Item -ItemType Directory -Path $installerLogDirectory -Force | Out-Null

function Invoke-Msi([string] $Operation, [string] $Phase) {
    $log = Join-Path $installerLogDirectory "$Phase.log"
    $arguments = "$Operation `"$installer`" /qn /norestart /L*v `"$log`""
    $msiexec = Join-Path $env:WINDIR 'System32/msiexec.exe'
    $process = Start-Process -FilePath $msiexec -ArgumentList $arguments -PassThru
    try {
        if (-not $process.WaitForExit(90000)) {
            $process.Kill($true)
            throw "MSI $Phase exceeded the external 90-second limit. See $log."
        }
        if ($process.ExitCode -ne 0) {
            throw "MSI $Phase exited $($process.ExitCode). Expected success without a restart. See $log."
        }
    } finally { $process.Dispose() }
}
function Get-HostService {
    Get-CimInstance Win32_Service -Filter "Name='Handy Desk Host'"
}
function Write-RemainingPackageProcesses {
    try {
        $running = @(Get-CimInstance Win32_Process -Filter "Name='handy-desk.exe' OR Name='sunshine.exe'" -ErrorAction Stop |
            Where-Object { ([string]$_.ExecutablePath).Replace('\\?\', '') -in @($exe, $sunshine) })
    } catch {
        Write-Warning 'Could not query installed Handy Desk processes'
        return
    }
    if ($running.Count -eq 0) {
        Write-Warning 'No running process matching the installed Handy Desk executable paths was found'
    }
    foreach ($item in $running) {
        $role = [regex]::Match([string]$item.CommandLine, '\s(--(?:service|server|xscc-managed|managed-host|version))\s*$').Groups[1].Value
        Write-Warning "Installed process $($item.Name) $role PID=$($item.ProcessId) parent=$($item.ParentProcessId) session=$($item.SessionId)"
    }
}
function Assert-Unbound {
    if ((Test-Path (Join-Path $state 'active.json')) -or
        @(Get-ChildItem (Join-Path $state 'management') -Filter '*.json' -File -ErrorAction Stop).Count -gt 0) {
        throw 'Host unexpectedly has management binding state; no endpoint or credentials are permitted in this test'
    }
}
function Test-DesktopLaunch {
    $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
    if (-not [Environment]::UserInteractive -or $session -eq 0) {
        Write-Host 'HOST_CI_DESKTOP_LAUNCH=skipped-no-interactive-desktop'
        Write-Warning 'Desktop launch skipped because the runner has no interactive Windows desktop'
        return
    }
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
    $automationId = [System.Windows.Automation.AutomationElement]::AutomationIdProperty
    $toolbar = [System.Windows.Automation.PropertyCondition]::new($automationId, 'desktop-toolbar')
    $devices = [System.Windows.Automation.PropertyCondition]::new($automationId, 'dashboard-devices')
    $localDevice = [System.Windows.Automation.PropertyCondition]::new($automationId, 'dashboard-host')
    $settings = [System.Windows.Automation.PropertyCondition]::new($automationId, 'local-device-settings')
    $addDisplay = [System.Windows.Automation.PropertyCondition]::new($automationId, 'host-virtual-display-add')
    $manageHost = [System.Windows.Automation.PropertyCondition]::new($automationId, 'host-manage')
    $descendants = [System.Windows.Automation.TreeScope]::Descendants
    $app = Start-Process -FilePath $exe -WorkingDirectory $installed -PassThru
    try {
        $deadline = [DateTime]::UtcNow.AddSeconds(30)
        $disclosureInvoked = $false
        $dashboardReady = $false
        do {
            $app.Refresh()
            if ($app.HasExited) {
                throw "Installed Desktop app exited early with code $($app.ExitCode)"
            }
            $bridge = Get-CimInstance Win32_Process -Filter "Name='handy-desk.exe' AND SessionId=$session" |
                Where-Object { ([string]$_.ExecutablePath).Replace('\\?\', '') -ieq $exe -and
                    $_.CommandLine -match '\s--host-settings-bridge\s' -and
                    ($_.ParentProcessId -eq $app.Id -or $_.CommandLine -match "\s$($app.Id)\s*$") }
            if ($bridge) { throw 'Opening Desktop or expanding local settings unexpectedly launched the administrator helper' }
            if (-not $dashboardReady -and $app.MainWindowHandle -ne [IntPtr]::Zero -and
                $app.MainWindowTitle -like '*Handy Desk*') {
                try {
                    $window = [System.Windows.Automation.AutomationElement]::FromHandle($app.MainWindowHandle)
                    if ($null -ne $window) {
                        $toolbarCount = $window.FindAll($descendants, $toolbar).Count
                        if ($toolbarCount -gt 1) { throw 'Desktop exposed more than one main toolbar' }
                        $deviceList = $window.FindFirst($descendants, $devices)
                        $localCard = if ($deviceList) { $deviceList.FindFirst($descendants, $localDevice) }
                        $settingsButton = if ($localCard) { $localCard.FindFirst($descendants, $settings) }
                        if ($toolbarCount -eq 1 -and $settingsButton) {
                            if ($settingsButton.Current.ControlType -ne [System.Windows.Automation.ControlType]::Button) {
                                throw 'Local device settings is not exposed as an accessible button'
                            }
                            $addButton = $localCard.FindFirst($descendants, $addDisplay)
                            $manageButton = $localCard.FindFirst($descendants, $manageHost)
                            if (-not $disclosureInvoked) {
                                if ($addButton -or $manageButton) {
                                    throw 'Local device settings must start collapsed'
                                }
                                $pattern = $null
                                if (-not $settingsButton.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$pattern)) {
                                    throw 'Local device settings does not expose the UI Automation Invoke pattern'
                                }
                                $pattern.Invoke()
                                $disclosureInvoked = $true
                            } else {
                                $dashboardReady = $null -ne $addButton -and $null -ne $manageButton
                            }
                        }
                    }
                } catch [System.Windows.Automation.ElementNotAvailableException] {
                    # The native window may appear before its first accessibility tree.
                }
                if ($dashboardReady) {
                    # Watch briefly for a helper launched asynchronously after expansion.
                    $deadline = [DateTime]::UtcNow.AddSeconds(3)
                }
            }
            Start-Sleep -Milliseconds 200
        } while ([DateTime]::UtcNow -lt $deadline)
        if (-not $disclosureInvoked) { throw 'Desktop did not expose one toolbar and a local settings button inside its device list' }
        if (-not $dashboardReady) { throw 'Expanded local settings did not expose virtual display Add and host management inside the local device' }
        Write-Host 'HOST_CI_DESKTOP_LAUNCH=unified-no-helper-observed'
        'The installed app exposed one toolbar and expanded the local settings inside its device list through UI Automation. The virtual display Add and host management buttons appeared there without starting an administrator helper.' |
            Add-Content $env:GITHUB_STEP_SUMMARY
    } finally {
        if (-not $app.HasExited) {
            $app.CloseMainWindow() | Out-Null
            if (-not $app.WaitForExit(3000)) {
                $app.Kill()
                if (-not $app.WaitForExit(3000)) { throw 'Installed Desktop test process did not exit' }
            }
        }
        $app.Dispose()
    }
}

$publisherCertificate = $null
$publisherAdded = $false
$identityHash = $null
try {
    $stage = 'install'
    Write-Host 'HOST_CI_STAGE=install'
    Invoke-Msi '/i' 'install'
    if (-not (Test-Path $sunshine -PathType Leaf) -or
        -not (Test-Path (Join-Path $installed 'sunshine/assets/shaders/directx/cursor_vs.hlsl') -PathType Leaf)) {
        throw 'Embedded Sunshine or its Windows capture shaders are missing'
    }
    $versionOutput = Join-Path $env:RUNNER_TEMP 'sunshine-version.txt'
    $versionProbe = Start-Process -FilePath $sunshine -ArgumentList '--version' -NoNewWindow -PassThru `
        -RedirectStandardOutput $versionOutput -Environment @{
            SUNSHINE_PROFILE = (Join-Path $env:RUNNER_TEMP 'sunshine-embedded-smoke')
        }
    try {
        if (-not $versionProbe.WaitForExit(10000)) {
            $versionProbe.Kill($true)
            throw 'Installed Sunshine version probe timed out'
        }
        if ($versionProbe.ExitCode -ne 0 -or (Get-Content -LiteralPath $versionOutput -Raw) -notmatch 'Sunshine version:\s+\d+\.\d+\.\d+') {
            throw 'Installed Sunshine failed to start with its packaged dependencies'
        }
    } finally { $versionProbe.Dispose() }
    $stage = 'verify-service'
    Write-Host 'HOST_CI_STAGE=verify-service'
    foreach ($program in @(@{ Name = 'Handy Desk Host'; Path = $exe }, @{ Name = 'Handy Desk Sunshine'; Path = $sunshine })) {
        foreach ($protocol in @('TCP', 'UDP')) {
            $name = "$($program.Name) $protocol"
            $rules = @(Get-NetFirewallRule -ErrorAction Stop | Where-Object DisplayName -eq $name)
            if ($rules.Count -ne 1 -or $rules[0].Direction -ne 'Inbound' -or
                $rules[0].Action -ne 'Allow' -or $rules[0].Enabled -ne 'True') {
                throw "Missing or incorrect $name firewall rule"
            }
            $application = $rules[0] | Get-NetFirewallApplicationFilter -ErrorAction Stop
            $portFilter = $rules[0] | Get-NetFirewallPortFilter -ErrorAction Stop
            if ($application.Program -ine $program.Path -or $portFilter.Protocol -ne $protocol) {
                throw "Firewall rule does not match $name"
            }
        }
    }
    $fontLicense = Join-Path $installed 'MAPLE-FONT-OFL.txt'
    if (-not (Test-Path $fontLicense) -or
        (Get-FileHash $fontLicense -Algorithm SHA256).Hash -ne
        (Get-FileHash (Join-Path $root 'crates/native-ui/assets/fonts/OFL.txt') -Algorithm SHA256).Hash) {
        throw 'Installed Maple font license is missing or differs from its source'
    }
    $service = Get-HostService
    if (-not $service -or $service.State -ne 'Running' -or $service.StartMode -ne 'Auto' -or $service.StartName -ne 'LocalSystem') {
        throw 'Expected the dedicated running AutoStart LocalSystem service'
    }
    $command = $service.PathName.Replace('\\?\', '')
    if ($command -ine ('"' + $exe + '" --service')) { throw 'Service executable path/arguments differ from the installed host' }
    $owner = Invoke-CimMethod -InputObject (Get-CimInstance Win32_Process -Filter "ProcessId=$($service.ProcessId)") -MethodName GetOwnerSid
    if ($owner.ReturnValue -ne 0 -or $owner.Sid -ne 'S-1-5-18') { throw 'SCM process is not owned by SYSTEM' }
    Add-Type -Namespace HandyDesk -Name HostInstallerSession -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll")]
public static extern uint WTSGetActiveConsoleSessionId();
'@
    $console = [HandyDesk.HostInstallerSession]::WTSGetActiveConsoleSessionId()
    if ($console -ne [uint32]::MaxValue -and $console -ne 0) {
        $deadline = (Get-Date).AddSeconds(20)
        do {
            $desktopServer = Get-CimInstance Win32_Process -Filter "Name='handy-desk.exe' AND SessionId=$console" |
                Where-Object { $_.ParentProcessId -eq $service.ProcessId -and
                    ([string]$_.ExecutablePath).Replace('\\?\', '') -ieq $exe -and
                    $_.CommandLine -match '\s--server$' }
            if ($desktopServer) { break }
            Start-Sleep -Milliseconds 400
        } while ((Get-Date) -lt $deadline)
        if (-not $desktopServer) { throw "Host did not start its --server process in desktop session $console" }
    } else {
        Write-Warning 'Desktop process check skipped because the disposable runner has no active console session'
    }
    $added = @(Get-CimInstance Win32_Service | Where-Object Name -notin $servicesBefore | Select-Object -ExpandProperty Name)
    if ($added.Count -ne 1 -or $added[0] -ne 'Handy Desk Host') { throw 'Unexpected service registrations were observed' }
    if (@(Get-CimInstance Win32_SystemDriver | Where-Object Name -notin $driversBefore).Count -gt 0) { throw 'Unexpected driver registration was observed' }
    $deadline = (Get-Date).AddSeconds(60)
    while ((-not (Test-Path $identity) -or -not (Test-Path (Join-Path $state 'management'))) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 250 }
    if (-not (Test-Path $identity)) { throw 'Service-owned installation identity was not created' }
    Assert-Unbound
    try { $identityHash = (Get-FileHash $identity -Algorithm SHA256).Hash }
    catch [System.UnauthorizedAccessException] { Write-Warning 'Identity contents are inaccessible; no ACL changes will be made' }
    $stage = 'desktop-launch'
    Test-DesktopLaunch
    $stage = 'verify-service'
    if ($env:VALIDATE_VIRTUAL_DISPLAY_DRIVER -eq 'true') {
        $driver = Get-Content -Raw (Join-Path $root 'packaging/gpui-windows/virtual-display-vdd-driver.json') | ConvertFrom-Json
        $catalog = Join-Path $installed 'mtt_vdd/mttvdd.cat'
        if ((Get-FileHash $catalog -Algorithm SHA256).Hash.ToLowerInvariant() -cne $driver.files.'mttvdd.cat') {
            throw 'Disposable VDD catalog differs from the pinned driver'
        }
        $signature = Get-AuthenticodeSignature $catalog
        if ($signature.Status -ne 'Valid' -or -not $signature.SignerCertificate -or
            $signature.SignerCertificate.Subject -cne $driver.signer) {
            throw 'Disposable VDD publisher signature is not the pinned valid signer'
        }
        $publisherCertificate = $signature.SignerCertificate
        $store = [Security.Cryptography.X509Certificates.X509Store]::new('TrustedPublisher', 'LocalMachine')
        $store.Open('ReadWrite')
        try {
            if ($store.Certificates.Find('FindByThumbprint', $publisherCertificate.Thumbprint, $false).Count -eq 0) {
                $store.Add($publisherCertificate)
                $publisherAdded = $true
            }
        } finally { $store.Close() }
        Write-Host 'VDD_CI_STAGE=read-test-artifact'
        $testExecutable = Join-Path $env:RUNNER_TEMP 'vdd-tests/gpui-root-tests.exe'
        if (-not (Test-Path -LiteralPath $testExecutable -PathType Leaf)) {
            throw 'Prepared native root test executable is missing'
        }
        Write-Host 'VDD_CI_STAGE=stop-service'
        Stop-Service -Name 'Handy Desk Host' -ErrorAction Stop
        (Get-Service -Name 'Handy Desk Host').WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30))
        $stopDeadline = (Get-Date).AddSeconds(30)
        while (@(Get-Process -Name 'handy-desk' -ErrorAction SilentlyContinue).Count -gt 0 -and (Get-Date) -lt $stopDeadline) {
            Start-Sleep -Milliseconds 250
        }
        if (@(Get-Process -Name 'handy-desk' -ErrorAction SilentlyContinue).Count -gt 0) {
            throw 'Installed host did not exit normally before the disposable VDD test'
        }
        $releaseBackup = Join-Path $env:RUNNER_TEMP "host-before-vdd-$env:GITHUB_RUN_ID.exe"
        if (Test-Path $releaseBackup) { throw 'Refusing to overwrite an existing host backup' }
        $releaseHash = (Get-FileHash $exe -Algorithm SHA256).Hash
        Copy-Item -LiteralPath $exe -Destination $releaseBackup -ErrorAction Stop
        $driverLogDirectory = Join-Path $env:RUNNER_TEMP 'vdd-diagnostics'
        New-Item -ItemType Directory -Path $driverLogDirectory -Force | Out-Null
        $driverLog = Join-Path $driverLogDirectory 'driver-check.log'
        Set-Content -LiteralPath $driverLog -Value '' -NoNewline -Encoding utf8
        Write-Host "VDD_CI_DRIVER_LOG=$driverLog"
        try {
            # Keep the production Program Files check intact while exercising this build's backend.
            Copy-Item -LiteralPath $testExecutable -Destination $exe -Force -ErrorAction Stop
            Write-Host 'VDD_CI_STAGE=run-layout-regressions'
            & $exe 'virtual_display_manager::mtt_vdd::topology::tests::' --nocapture 2>&1 | Tee-Object -FilePath $driverLog -Append
            if ($LASTEXITCODE -ne 0) { throw 'Native display topology regressions failed' }
            Write-Host 'VDD_CI_STAGE=run-driver-check'
            & $exe 'virtual_display_manager::mtt_vdd::topology::tests::disposable_runner_applies_high_refresh_and_removes_the_display' --exact --ignored --nocapture 2>&1 | Tee-Object -FilePath $driverLog -Append
            $driverExit = $LASTEXITCODE
        } finally {
            Write-Host 'VDD_CI_STAGE=restore-host'
            Copy-Item -LiteralPath $releaseBackup -Destination $exe -Force -ErrorAction Stop
            if ((Get-FileHash $exe -Algorithm SHA256).Hash -ne $releaseHash) { throw 'Release host restoration checksum differs' }
            Start-Service -Name 'Handy Desk Host' -ErrorAction Stop
            (Get-Service -Name 'Handy Desk Host').WaitForStatus('Running', [TimeSpan]::FromSeconds(30))
        }
        $driverOutput = Get-Content -LiteralPath $driverLog -Raw
        if ($driverExit -ne 0 -or $driverOutput -notmatch '(?m)^test result: ok\. 1 passed; 0 failed;' -or
            $driverOutput -notmatch 'VDD_CI_STALE_OWNER_RECOVERED=1' -or
            $driverOutput -notmatch 'VDD_CI_DESKTOP_HZ=120' -or $driverOutput -notmatch 'VDD_CI_DESKTOP_HZ=240' -or
            $driverOutput -notmatch 'VDD_CI_REMOVED=0') {
            throw 'Disposable virtual display high-refresh/removal check failed or did not run'
        }
    }
    Set-Content $sentinel 'Uninstall must preserve unknown files.'
    $registration = @(Get-InstallerRegistration)
    if ($registration.Count -ne 1 -or $registration[0].WindowsInstaller -ne 1 -or
        $registration[0].DisplayVersion -ne $productVersion) {
        throw 'Windows Installer product registration or version is incorrect'
    }
    # Read-only sampling catches observed external TCP activity; it is not a packet capture.
    $deadline = (Get-Date).AddSeconds(5)
    do {
        Assert-Unbound
        $hostPids = @(Get-CimInstance Win32_Process | Where-Object ExecutablePath -EQ $exe | Select-Object -ExpandProperty ProcessId)
        $external = @(Get-NetTCPConnection -ErrorAction Stop | Where-Object {
            $_.OwningProcess -in $hostPids -and $_.State -notin @('Listen', 'Bound', 'Closed') -and
            $_.RemoteAddress -notin @('0.0.0.0', '::', '127.0.0.1', '::1')
        })
        if ($external.Count -gt 0) { throw 'Unexpected external TCP activity was observed; stop and investigate before rerunning' }
        Start-Sleep -Milliseconds 250
    } while ((Get-Date) -lt $deadline)
} catch {
    Write-SmokeFailure $stage $_
    throw
} finally {
    # Remove only the host installed by this test, including when a later assertion fails.
    try {
        if (Get-InstallerRegistration) {
            Write-Host 'HOST_CI_STAGE=uninstall'
            try { Invoke-Msi '/x' 'uninstall' }
            catch {
                Write-SmokeFailure 'uninstall' $_
                Write-RemainingPackageProcesses
                throw
            }
        }
    } finally {
        if ($publisherAdded) {
            $store = [Security.Cryptography.X509Certificates.X509Store]::new('TrustedPublisher', 'LocalMachine')
            $store.Open('ReadWrite')
            try { $store.Remove($publisherCertificate) } finally { $store.Close() }
        }
    }
}
$stage = 'verify-uninstall'
$deadline = (Get-Date).AddSeconds(45)
while (((Get-HostService) -or (Test-Path $exe) -or (Get-InstallerRegistration)) -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 250
}
$remainingService = Get-HostService
$remainingKey = $null -ne (Get-InstallerRegistration)
if ($remainingService -or $remainingKey) {
    Write-RemainingPackageProcesses
    $serviceState = if ($remainingService) { $remainingService.State } else { 'absent' }
    throw "Host registrations remain after uninstall (service state: $serviceState, uninstall registry key present: $remainingKey)"
}
if (@(Get-NetFirewallRule -ErrorAction Stop | Where-Object DisplayName -in $firewallNames).Count -gt 0) {
    throw 'Installer-owned TCP/UDP firewall rules remain after uninstall'
}
foreach ($name in @('handy-desk.exe', 'LICENCE', 'README.txt', 'build-info.json', 'dependencies.txt', 'THIRD_PARTY_NOTICES.txt', 'GPUI-LICENSE-APACHE.txt', 'MAPLE-FONT-OFL.txt', 'sunshine')) {
    if (Test-Path (Join-Path $installed $name)) {
        Write-RemainingPackageProcesses
        throw "Known package file was not removed: $name"
    }
}
if (-not (Test-Path $sentinel)) { throw 'Uninstaller deleted the unknown sentinel file' }
if (-not (Test-Path $state) -or -not (Test-Path $identity)) { throw 'Identity directory/file was not retained' }
if ($identityHash -and (Get-FileHash $identity -Algorithm SHA256).Hash -ne $identityHash) {
    throw 'Service-owned identity contents changed during uninstall'
}
$identityEvidence = if ($identityHash) { 'identity hash unchanged' } else { 'identity path retained; content preservation unverified due to read permissions' }
Assert-Unbound
"Host service install/uninstall smoke passed on a disposable CI server; $identityEvidence; unknown file preserved. No binding was supplied. TCP sampling is not proof of zero external traffic, and this is not Windows 11 graphics/streaming acceptance." |
    Add-Content $env:GITHUB_STEP_SUMMARY
