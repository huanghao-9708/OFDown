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
    $expectedShots = @(
        'mixed-dark.png',
        'settings-general.png',
        'settings-download.png',
        'settings-folders.png',
        'settings-desktop.png',
        'settings-proxy.png',
        'settings-bt.png',
        'settings-bt-queue.png',
        'settings-seeding.png',
        'settings-rss.png',
        'settings-rss-rules.png',
        'settings-watch.png',
        'settings-web.png',
        'settings-web-sec.png',
        'settings-log.png',
        'settings-about.png',
        'settings-download-dark.png'
    )
    $missing = @($expectedShots | Where-Object { !(Test-Path (Join-Path $out $_)) })
    if ($null -eq $proc.ExitCode -or $proc.ExitCode -ne 0 -or $missing.Count -gt 0 -or (Test-Path "$out/error.png")) {
        throw "UI test failed (missing: $($missing -join ', ')). Check $out"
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
