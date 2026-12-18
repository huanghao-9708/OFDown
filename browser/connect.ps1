[CmdletBinding()]
param(
    [ValidateSet('Preview', 'Install', 'Uninstall')]
    [string] $Action = 'Preview',
    [ValidateSet('Chrome', 'Edge', 'Firefox', 'All')]
    [string] $Browser = 'All'
)
$ErrorActionPreference = 'Stop'
$entries = [ordered]@{
    Chrome = 'Software\Google\Chrome\NativeMessagingHosts\org.ofdown.bridge'
    Edge = 'Software\Microsoft\Edge\NativeMessagingHosts\org.ofdown.bridge'
    Firefox = 'Software\Mozilla\NativeMessagingHosts\org.ofdown.bridge'
}
$root = [Microsoft.Win32.Registry]::CurrentUser
foreach ($name in $entries.Keys) {
    if ($Browser -ne 'All' -and $name -ne $Browser) { continue }
    $key = $entries[$name]
    $file = if ($name -eq 'Firefox') { 'org.ofdown.bridge.firefox.json' } else { 'org.ofdown.bridge.json' }
    $manifest = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot $file))
    if ($Action -ne 'Uninstall') {
        $info = Get-Content -LiteralPath $manifest -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($info.name -ne 'org.ofdown.bridge' -or $info.type -ne 'stdio' -or $info.path -ne 'ofdown-host.exe') {
            throw "Unexpected manifest: $manifest"
        }
        if (!(Test-Path -LiteralPath (Join-Path $PSScriptRoot 'ofdown-host.exe') -PathType Leaf)) {
            throw 'Run this script from the built browser package beside ofdown-host.exe.'
        }
    }
    $current = $root.OpenSubKey($key)
    $registered = $null
    if ($null -ne $current) {
        try { $registered = $current.GetValue('') } finally { $current.Dispose() }
    }
    if ($Action -eq 'Preview') {
        [PSCustomObject]@{ Browser = $name; Manifest = $manifest; Registered = $registered -eq $manifest; Registry = "HKCU\$key" }
        continue
    }
    if ($registered -and $registered -ne $manifest) {
        throw "The $name registration points to another installation. Uninstall it there first."
    }
    if ($Action -eq 'Install') {
        $target = $root.CreateSubKey($key)
        try { $target.SetValue('', $manifest, [Microsoft.Win32.RegistryValueKind]::String) }
        finally { $target.Dispose() }
        Write-Output "Registered $name. Load the matching unpacked extension."
    } elseif ($registered -eq $manifest) {
        $target = $root.OpenSubKey($key, $true)
        try {
            if ($target.GetValue('') -ne $manifest) { throw 'Registration changed.' }
            $target.DeleteValue('')
            $empty = $target.SubKeyCount -eq 0 -and $target.ValueCount -eq 0
        } finally { $target.Dispose() }
        if ($empty) { $root.DeleteSubKey($key, $false) }
        Write-Output "Unregistered $name. Remove the extension in the browser."
    }
}
