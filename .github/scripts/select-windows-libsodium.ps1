$metadata = & cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { throw 'Failed to resolve locked Windows dependencies' }
$sodium = @((ConvertFrom-Json ($metadata -join "`n")).packages | Where-Object name -eq 'libsodium-sys')
if ($sodium.Count -ne 1) { throw 'Expected exactly one locked libsodium-sys package' }
# The bundled Debug archive requests LIBCMTD. Rust uses the static release CRT.
$sodiumLib = Join-Path (Split-Path $sodium[0].manifest_path -Parent) 'msvc/x64/Release/v142'
if (-not (Test-Path (Join-Path $sodiumLib 'libsodium.lib') -PathType Leaf)) { throw 'Pinned static libsodium archive is missing' }
"SODIUM_LIB_DIR=$sodiumLib" | Out-File $env:GITHUB_ENV -Encoding utf8 -Append
