[CmdletBinding()]
param(
    [switch] $PortableOnly,
    [switch] $SkipBuild,
    [ValidateSet('bundle', 'release')]
    [Alias("Profile")]
    [string] $BuildProfile = 'bundle',
    [string] $WixBin
)
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if (-not $SkipBuild) {
        cargo build --profile $BuildProfile --locked
        if ($LASTEXITCODE -ne 0) { throw 'Build failed' }
    }
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    $options = @('scripts/package.py', '--target', 'x86_64-pc-windows-msvc', '--bin', (Join-Path $target $BuildProfile))
    if (-not $PortableOnly) {
        if (!$WixBin -and $env:WIX) { $WixBin = Join-Path $env:WIX 'bin' }
        if (!$WixBin) { $WixBin = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'WiX Toolset v3.14\bin' }
        if (!(Test-Path -LiteralPath (Join-Path $WixBin 'candle.exe'))) {
            throw 'Install WiX 3.14 or use -WixBin or -PortableOnly.'
        }
        $options += @('--wix', $WixBin)
    }
    python @options
    if ($LASTEXITCODE -ne 0) { throw 'Packaging or verification failed' }
} finally {
    Pop-Location
}
