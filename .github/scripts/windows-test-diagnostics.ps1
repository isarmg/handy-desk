param(
    [Parameter(Mandatory)] [string] $DebugDir,
    [Parameter(Mandatory)] [ValidateSet('session-transport', 'desktop-app', 'one-kvm')] [string] $Package
)

$stem = @{ 'session-transport' = 'session_transport'; 'desktop-app' = 'handy_desk'; 'one-kvm' = 'one_kvm' }[$Package]
$paths = @("build\$Package\*\out\$stem-*.exe", "deps\$stem-*.exe") | ForEach-Object { Join-Path $DebugDir $_ }
$executables = @(Get-ChildItem -Path $paths -File -ErrorAction SilentlyContinue |
    Where-Object Name -Match "^$($stem)-[0-9a-f]{16}\.exe$" |
    Sort-Object LastWriteTime -Descending | Select-Object -First 3)
if ($executables.Count -eq 0) {
    Write-Output "No built $Package test executable found."
    return
}

$dumpbin = Get-Command dumpbin.exe -CommandType Application -ErrorAction SilentlyContinue |
    Select-Object -First 1 -ExpandProperty Source
$programFilesX86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
if (-not $dumpbin -and $programFilesX86) {
    $vswhere = Join-Path $programFilesX86 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
        $findDumpbin = @('-latest', '-products', '*', '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
            '-find', 'VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe')
        $dumpbin = & $vswhere @findDumpbin 2>$null | Select-Object -First 1
    }
}
if (-not $dumpbin -or -not (Test-Path -LiteralPath $dumpbin -PathType Leaf)) {
    $dumpbin = $null
    Write-Output 'dumpbin unavailable; skipping PE imports.'
}

$cutoff = (Get-Date).AddMinutes(-15)
foreach ($exe in $executables) {
    $start = if ($exe.LastWriteTime -gt $cutoff) { $exe.LastWriteTime } else { $cutoff }
    $records = Get-WinEvent -FilterHashtable @{
        LogName = 'Application'; ProviderName = 'Application Error'; Id = 1000
        StartTime = $start; AppName = $exe.Name
    } -MaxEvents 5 -ErrorAction SilentlyContinue
    $found = $false
    foreach ($record in $records) {
        $data = @{}
        foreach ($field in ([xml]$record.ToXml()).Event.EventData.Data) {
            $key = $field.GetAttribute('Name')
            if ($key -in 'AppPath', 'ModuleName', 'ExceptionCode') { $data[$key] = $field.InnerText }
        }
        if (-not $data.AppPath -or $data.AppPath.Replace('/', '\') -ne $exe.FullName) { continue }
        $module = if ($data.ModuleName -match '^[a-z0-9_.-]{1,128}$') { $data.ModuleName } else { 'unreported' }
        $code = if ($data.ExceptionCode -match '^(?:0x)?[0-9a-f]{8}$') { $data.ExceptionCode } else { 'unreported' }
        Write-Output "Event 1000 for $($exe.Name): module=$module exception=$code"
        $found = $true
        break
    }
    if (-not $found) { Write-Output "No matching recent Event 1000 available for $($exe.Name)." }

    if ($dumpbin) {
        $imports = @(& $dumpbin /NOLOGO /DEPENDENTS $exe.FullName 2>$null |
            ForEach-Object { $_.Trim() } |
            Where-Object { $_ -match '^[a-z0-9_.-]{1,128}\.dll$' } | Sort-Object -Unique)
        if ($LASTEXITCODE -eq 0 -and $imports.Count -gt 0) {
            Write-Output "PE imports for $($exe.Name): $($imports -join ', ')"
            if ($imports -contains 'vertdll.dll') {
                $enclaveImports = @(& $dumpbin /NOLOGO /IMPORTS:vertdll.dll $exe.FullName 2>$null |
                    ForEach-Object { if ($_ -match '^\s+[0-9a-f]+\s+([a-z_][a-z0-9_]+)\s*$') { $Matches[1] } })
                Write-Output "vertdll.dll symbols for $($exe.Name): $($enclaveImports -join ', ')"
            }
        } else {
            Write-Output "No PE imports reported for $($exe.Name)."
        }
    }
}
