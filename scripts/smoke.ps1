$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
$previousHome = $env:OFDOWN_HOME
$previousSmoke = $env:OFDOWN_SMOKE_DIR
try {
    cargo build --locked --release --features smoke --bin ofdown --bin ofdown-host
    if ($LASTEXITCODE -ne 0) { throw "Build failed" }
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    $out = (New-Item -ItemType Directory -Path "target/smoke-$([Guid]::NewGuid().ToString('N'))").FullName
    $env:OFDOWN_HOME = Join-Path $out 'db'
    $env:OFDOWN_SMOKE_DIR = $out
    $proc = Start-Process -FilePath (Resolve-Path (Join-Path $target 'release/ofdown.exe')) -PassThru -WindowStyle Hidden -RedirectStandardError "$out/error.log"
    $null = $proc.Handle
    if (!$proc.WaitForExit(90000)) { throw "UI test timed out. Check $out" }
    if ($null -eq $proc.ExitCode -or $proc.ExitCode -ne 0 -or !(Test-Path "$out/mixed-dark.png") -or !(Test-Path "$out/about.png") -or !(Test-Path "$out/bt-proxy.png") -or !(Test-Path "$out/bt-connections-filter.png") -or !(Test-Path "$out/diagnostics-log.png") -or !(Test-Path "$out/rss-feeds.png") -or !(Test-Path "$out/rss-rules.png") -or !(Test-Path "$out/watch-folders.png") -or !(Test-Path "$out/web-general.png") -or !(Test-Path "$out/web-security.png") -or !(Test-Path "$out/seeding-settings.png") -or (Test-Path "$out/error.png")) {
        throw "UI test failed. Check $out"
    }
    $stream = [IO.File]::OpenRead("$out/OFDown-Sample.bin")
    try {
        $sha = [Security.Cryptography.SHA256]::Create()
        $hash = [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '')
    } finally {
        $stream.Dispose()
    }
    if ($hash -ne '341aacac661ccb210720bedaa9ead5d668fe5ea41a73532fc147c71e34040df1') {
        throw 'Sample hash mismatch'
    }
    Write-Output "Passed. Snapshots and test file in $out"
} finally {
    $env:OFDOWN_HOME = $previousHome
    $env:OFDOWN_SMOKE_DIR = $previousSmoke
    Pop-Location
}
