<#
.SYNOPSIS
    Install WowBridge (and optionally WowBridgeDemo) into World of Warcraft's Interface\AddOns folder.
.EXAMPLE
    .\scripts\install_addon.ps1
    .\scripts\install_addon.ps1 -Flavor _retail_ -IncludeDemo
    .\scripts\install_addon.ps1 -AddOnsDir "D:\World of Warcraft\_forever_\Interface\AddOns"
#>
param(
    [string]$AddOnsDir = "",
    [string]$Flavor = "_forever_",
    [switch]$IncludeDemo = $true
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path

if ([string]::IsNullOrWhiteSpace($AddOnsDir)) {
    $candidates = @(
        "E:\World of Warcraft\$Flavor\Interface\AddOns",
        "C:\Program Files (x86)\World of Warcraft\$Flavor\Interface\AddOns",
        "D:\World of Warcraft\$Flavor\Interface\AddOns"
    )
    foreach ($c in $candidates) {
        if (Test-Path $c) {
            $AddOnsDir = $c
            break
        }
    }
}

if ([string]::IsNullOrWhiteSpace($AddOnsDir) -or -not (Test-Path $AddOnsDir)) {
    throw "Could not locate World of Warcraft Interface\AddOns directory. Pass -AddOnsDir explicitly."
}

function Copy-AddonFolder([string]$Src, [string]$Name) {
    $Dst = Join-Path $AddOnsDir $Name
    if (Test-Path $Dst) {
        Remove-Item -Recurse -Force $Dst
    }
    Copy-Item -Recurse -Force $Src $Dst
    $count = (Get-ChildItem -File -Recurse $Dst).Count
    Write-Host "[OK] Installed $Name ($count files) -> $Dst" -ForegroundColor Green
}

Copy-AddonFolder (Join-Path $RepoRoot "addon\WowBridge") "WowBridge"

if ($IncludeDemo) {
    Copy-AddonFolder (Join-Path $RepoRoot "examples\WowBridgeDemo") "WowBridgeDemo"
}

Write-Host ""
Write-Host "Done! In World of Warcraft, run /reload (or enable WowBridge & WowBridgeDemo in AddOns list)." -ForegroundColor Cyan
