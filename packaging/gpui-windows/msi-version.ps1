param([Parameter(Mandatory)][string] $PackageVersion)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($PackageVersion -notmatch '^(?<major>[0-9]{1,3})\.(?<minor>[0-9]{1,3})\.(?<patch>[0-9]{1,3})(?:-beta\.(?<beta>[0-9]{1,2}))?$') {
    throw 'Invalid candidate version'
}
$major = [int]$Matches['major']
$minor = [int]$Matches['minor']
$patch = [int]$Matches['patch']
if ($major -gt 255 -or $minor -gt 255 -or $patch -gt 654) {
    throw 'Windows Installer version exceeds the supported range'
}
# MSI compares three numbers. Give each patch 100 slots and sort stable after all betas.
$rank = 99
if ($Matches.ContainsKey('beta')) {
    $rank = [int]$Matches['beta']
    if ($rank -lt 1 -or $rank -gt 98) { throw 'Windows MSI beta number must be 1–98' }
}
"$major.$minor.$($patch * 100 + $rank)"
