$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($env:PACKAGE_VERSION -notmatch '^\d+\.\d+\.\d+(-beta\.\d+)?$') {
    throw 'Invalid candidate version'
}
$root = (Resolve-Path "$PSScriptRoot/../..").Path
$profile = if ($env:NATIVE_BUILD_PROFILE) { $env:NATIVE_BUILD_PROFILE } else { 'release' }
if ($profile -notin @('release', 'stream-debug')) { throw 'Invalid package build profile' }
$profileSuffix = if ($profile -eq 'stream-debug') { '-debug' } else { '' }
$name = 'handy-desk.exe'
$stem = "handy-desk-$env:PACKAGE_VERSION-windows11-x86_64-unsigned$profileSuffix"
$out = Join-Path $root 'dist/desktop'
$payload = Join-Path $env:RUNNER_TEMP $stem
New-Item -ItemType Directory -Force $out, $payload | Out-Null
$exe = Join-Path $env:CARGO_TARGET_DIR "x86_64-pc-windows-msvc/$profile/handy-desk.exe"
& python "$root/.github/scripts/check-stream-diagnostics.py" $exe --profile $profile --role desktop
if ($LASTEXITCODE -ne 0) { throw 'Stream diagnostics package gate failed' }
& python "$root/.github/scripts/check-gpui-package-mode.py" $exe --output (Join-Path $payload 'build-capabilities.json')
if ($LASTEXITCODE -ne 0) { throw 'Package capability gate failed' }
$bytes = [System.IO.File]::ReadAllBytes($exe)
$pe = [BitConverter]::ToInt32($bytes, 0x3c)
if ([BitConverter]::ToUInt32($bytes, $pe) -ne 0x4550 -or
    [BitConverter]::ToUInt16($bytes, $pe + 4) -ne 0x8664) {
    throw 'Expected an AMD64 PE executable'
}
if ((Get-AuthenticodeSignature $exe).Status -ne 'NotSigned') {
    throw 'Unsigned build path received a signed or invalid-signature executable'
}
$vswhere = "${env:ProgramFiles(x86)}/Microsoft Visual Studio/Installer/vswhere.exe"
$vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if ($LASTEXITCODE -ne 0 -or -not $vs) { throw 'Visual Studio native tools not found' }
$dumpbin = Get-ChildItem "$vs/VC/Tools/MSVC/*/bin/Hostx64/x64/dumpbin.exe" |
    Sort-Object FullName -Descending | Select-Object -First 1
if (-not $dumpbin) { throw 'dumpbin.exe not found' }
$dependencies = & $dumpbin.FullName /DEPENDENTS $exe 2>&1
if ($LASTEXITCODE -ne 0) { throw 'Executable dependency inspection failed' }
$dependencies | Set-Content (Join-Path $payload 'dependencies.txt') -Encoding utf8
if (($dependencies | Out-String) -match '(?im)^\s*(VCRUNTIME|MSVCP|CONCRT|VCOMP)[0-9_]*[A-Z_]*\.dll\s*$') {
    throw 'Executable imports a VC++ redistributable DLL despite requested static CRT; resolve before packaging'
}
Copy-Item $exe (Join-Path $payload $name)
$sunshine = $env:SUNSHINE_STAGE
if (-not $sunshine -or -not (Test-Path (Join-Path $sunshine 'sunshine.exe') -PathType Leaf) -or
    -not (Test-Path (Join-Path $sunshine 'assets/shaders/directx/cursor_vs.hlsl') -PathType Leaf)) {
    throw 'Set SUNSHINE_STAGE to the complete staged Sunshine engine'
}
Copy-Item -LiteralPath $sunshine -Destination (Join-Path $payload 'sunshine') -Recurse
Copy-Item "$root/LICENCE" $payload
Copy-Item "$root/packaging/gpui-windows/THIRD_PARTY_NOTICES.txt" $payload
Copy-Item "$root/packaging/gpui-windows/GPUI-LICENSE-APACHE.txt" $payload
Copy-Item "$root/crates/native-ui/assets/fonts/OFL.txt" (Join-Path $payload 'MAPLE-FONT-OFL.txt')
Copy-Item "$root/packaging/gpui-windows/README.txt" (Join-Path $payload 'README.txt')
& "$PSScriptRoot/prepare-gpui-virtual-display.ps1" -PayloadDirectory $payload
& "$PSScriptRoot/prepare-gpui-vdd.ps1" -PayloadDirectory $payload
$msiVersion = ($env:PACKAGE_VERSION -split '-', 2)[0]
$metadata = [ordered]@{
    package_mode = 'managed'
    streaming_backend = 'sunshine'
    package_version = $env:PACKAGE_VERSION
    installer_format = 'msi'
    installer_version = $msiVersion
    rust_profile = $profile
    source_sha = $env:SOURCE_SHA
    source_url = "$env:SERVER_URL/$env:REPOSITORY/tree/$env:SOURCE_SHA"
    build_run = "$env:SERVER_URL/$env:REPOSITORY/actions/runs/$env:RUN_ID"
    target = 'x86_64-pc-windows-msvc'
    runtime_target = 'Windows 11 x86_64'
    signature = 'unsigned'
    crt = 'static requested via target rustflags; direct imports recorded in dependencies.txt'
    role = 'desktop'
    scope = 'Experimental native GPUI remote desktop beta candidate; runtime validation pending'
    cargo_lock_sha256 = (Get-FileHash "$root/Cargo.lock" -Algorithm SHA256).Hash.ToLowerInvariant()
}
$metadata | ConvertTo-Json | Set-Content (Join-Path $payload 'build-info.json') -Encoding utf8
$installer = Join-Path $out "$stem-setup.msi"
$wix = if ($env:WIX_BIN) {
    $env:WIX_BIN
} elseif ($env:WIX) {
    Join-Path $env:WIX 'bin'
} else {
    "${env:ProgramFiles(x86)}/WiX Toolset v3.14/bin"
}
$candle = Join-Path $wix 'candle.exe'
$light = Join-Path $wix 'light.exe'
if (-not (Test-Path $candle -PathType Leaf) -or -not (Test-Path $light -PathType Leaf)) {
    throw 'WiX Toolset 3.14.1 is required'
}
$wixStage = Join-Path $env:RUNNER_TEMP ('handy-desk-msi-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $wixStage | Out-Null
try {
    $authoring = Join-Path $wixStage 'payload.wxs'
    $license = Join-Path $wixStage 'license.rtf'
    $productObject = Join-Path $wixStage 'installer.wixobj'
    $payloadObject = Join-Path $wixStage 'payload.wixobj'
    & python "$PSScriptRoot/write-msi-payload.py" $payload $authoring $license
    if ($LASTEXITCODE -ne 0) { throw 'MSI payload authoring failed' }

    $productArguments = @(
        '-nologo', '-arch', 'x64', "-dProductVersion=$msiVersion", "-dLicenseRtf=$license",
        '-out', $productObject, "$PSScriptRoot/installer.wxs"
    )
    & $candle @productArguments
    if ($LASTEXITCODE -ne 0) { throw 'MSI definition compilation failed' }
    & $candle -nologo -arch x64 -ext WixFirewallExtension -out $payloadObject $authoring
    if ($LASTEXITCODE -ne 0) { throw 'MSI payload compilation failed' }

    $linkArguments = @(
        '-nologo', '-ext', 'WixUIExtension', '-ext', 'WixFirewallExtension', '-cultures:en-us',
        '-out', $installer, '-pdbout', (Join-Path $wixStage 'installer.wixpdb'),
        $productObject, $payloadObject
    )
    & $light @linkArguments
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $installer -PathType Leaf)) {
        throw 'MSI installer build failed'
    }
} finally {
    Remove-Item -LiteralPath $wixStage -Recurse -Force
}
if ((Get-AuthenticodeSignature $installer).Status -ne 'NotSigned') {
    throw 'Unsigned build path received an unexpected installer signature'
}
Compress-Archive -Path $payload -DestinationPath (Join-Path $out "$stem-files.zip") -Force
foreach ($file in @('build-info.json', 'build-capabilities.json', 'README.txt', 'dependencies.txt')) {
    Copy-Item (Join-Path $payload $file) (Join-Path $out "$stem-$file")
}
$checksums = "$stem-SHA256SUMS.txt"
Get-ChildItem $out -File | Where-Object Name -ne $checksums | Sort-Object Name | ForEach-Object {
    $hash = (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $($_.Name)"
} | Set-Content (Join-Path $out $checksums) -Encoding ascii
@"
### GPUI desktop beta candidate built

- Package: $stem
- Commit: $env:SOURCE_SHA
- Windows 11 x86_64; unsigned; controller and host
- This workflow does not create tags, Releases or update-feed metadata.
- Command-line and installer tests are not Windows 11 GUI or live-session acceptance.
- Review docs/platforms/windows.md before promoting these artifacts.
"@ | Add-Content $env:GITHUB_STEP_SUMMARY
