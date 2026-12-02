param(
    [Parameter(Mandatory, ParameterSetName = 'Prepare')][switch] $Prepare,
    [Parameter(Mandatory, ParameterSetName = 'Run')][string] $Filter,
    [Parameter(ParameterSetName = 'Run')][int] $ExpectedPassed
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$testPath = Join-Path $env:RUNNER_TEMP 'gpui-root-tests.path'
if ($Prepare) {
    $build = & cargo test --locked --manifest-path Cargo.toml --lib --no-default-features `
        --features use_dasp,gpui-host,hwcodec,vram --target x86_64-pc-windows-msvc --no-run --message-format=json
    if ($LASTEXITCODE -ne 0) { throw 'Native root test build failed' }
    $artifacts = @($build | ForEach-Object { ConvertFrom-Json -AsHashtable $_ } | Where-Object {
        $_.reason -eq 'compiler-artifact' -and $_.profile.test -and
        $_.target.name -eq 'librustdesk' -and $_.executable
    })
    if ($artifacts.Count -ne 1) { throw 'Expected exactly one native root test executable' }
    Set-Content -LiteralPath $testPath -Value $artifacts[0].executable
    return
}

$test = Get-Content -LiteralPath $testPath -Raw
$results = & ($test.Trim()) $Filter 2>&1
$exitCode = $LASTEXITCODE
$results | Write-Output
$summary = [regex]::Match(($results | Out-String), '(?m)^test result: ok\. ([1-9][0-9]*) passed; 0 failed;')
if ($exitCode -ne 0 -or -not $summary.Success) {
    throw "Root tests failed or matched zero passing tests: $Filter"
}
if ($PSBoundParameters.ContainsKey('ExpectedPassed') -and [int]$summary.Groups[1].Value -ne $ExpectedPassed) {
    throw "Unexpected passing test count for $Filter (expected $ExpectedPassed)"
}
