$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
$previousHome = $env:OFDOWN_HOME
$previousSmoke = $env:OFDOWN_SMOKE_DIR
try {
    cargo build --locked --release --features smoke --bin ofdown
    if ($LASTEXITCODE -ne 0) { throw "Build failed" }
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    $out = (New-Item -ItemType Directory -Path "target/smoke-$([Guid]::NewGuid().ToString('N'))").FullName
    $env:OFDOWN_HOME = Join-Path $out 'db'
    $env:OFDOWN_SMOKE_DIR = $out
    $proc = Start-Process -FilePath (Resolve-Path (Join-Path $target 'release/ofdown.exe')) -PassThru -WindowStyle Hidden -RedirectStandardError "$out/error.log"
    if (!$proc.WaitForExit(65000)) { throw "UI test timed out. Check $out" }
    if ($proc.ExitCode -ne 0 -or !(Test-Path "$out/mixed-dark.png") -or !(Test-Path "$out/about.png") -or (Test-Path "$out/error.png")) {
        throw "UI test failed. Check $out"
    }
    $hash = (Get-FileHash "$out/OFDown-Sample.bin" -Algorithm SHA256).Hash
    if ($hash -ne '341aacac661ccb210720bedaa9ead5d668fe5ea41a73532fc147c71e34040df1') {
        throw 'Sample hash mismatch'
    }
    Write-Output "Passed. Snapshots and test file in $out"
} finally {
    $env:OFDOWN_HOME = $previousHome
    $env:OFDOWN_SMOKE_DIR = $previousSmoke
    Pop-Location
}
