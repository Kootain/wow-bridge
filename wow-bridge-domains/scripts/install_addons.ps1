<#
.SYNOPSIS
    Install active wow-bridge-domains WoW addon group into World of Warcraft's Interface\AddOns folder.
    Only installs discoverable addons (Core, Auction, Inventory, World, Combat, and optionally DemoApp).
.EXAMPLE
    .\scripts\install_addons.ps1
    .\scripts\install_addons.ps1 -Flavor _forever_
    .\scripts\install_addons.ps1 -Flavor _forever_ -IncludeDemo
    .\scripts\install_addons.ps1 -AddOnsDir "D:\World of Warcraft\_forever_\Interface\AddOns"
#>
param(
    [string]$AddOnsDir = "",
    [string]$Flavor = "_forever_",
    [switch]$IncludeDemo = $false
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

$AddonRoot = Join-Path $RepoRoot "addon"
$Installed = @()

# Remove legacy WowDomains_* folders from AddOnsDir to avoid duplicate entries
Get-ChildItem -Directory $AddOnsDir -Filter "WowDomains_*" -ErrorAction SilentlyContinue | ForEach-Object {
    Remove-Item -Recurse -Force $_.FullName
    Write-Host "[CLEAN] Removed legacy $($_.Name) from $AddOnsDir" -ForegroundColor DarkYellow
}

Get-ChildItem -Directory $AddonRoot | ForEach-Object {
    $name = $_.Name
    $tocPath = Join-Path $_.FullName "$name.toc"
    if (Test-Path $tocPath) {
        $dst = Join-Path $AddOnsDir $name
        if (Test-Path $dst) {
            Remove-Item -Recurse -Force $dst
        }
        Copy-Item -Recurse -Force $_.FullName $dst
        $count = (Get-ChildItem -File -Recurse $dst).Count
        Write-Host "[OK] Installed $name ($count files) -> $dst" -ForegroundColor Green
        $Installed += $name
    } else {
        Write-Host "[SKIP] $name (placeholder without .toc, not discoverable in WoW)" -ForegroundColor DarkGray
    }
}

if ($IncludeDemo) {
    $demoSrc = Join-Path $RepoRoot "examples\WowBridgeDomains_DemoApp"
    if (Test-Path (Join-Path $demoSrc "WowBridgeDomains_DemoApp.toc")) {
        $dst = Join-Path $AddOnsDir "WowBridgeDomains_DemoApp"
        if (Test-Path $dst) {
            Remove-Item -Recurse -Force $dst
        }
        Copy-Item -Recurse -Force $demoSrc $dst
        $count = (Get-ChildItem -File -Recurse $dst).Count
        Write-Host "[OK] Installed WowBridgeDomains_DemoApp ($count files) -> $dst" -ForegroundColor Yellow
        $Installed += "WowBridgeDomains_DemoApp"
    }
}

Write-Host ""
Write-Host "Installed $($Installed.Count) domain addons: $($Installed -join ', ')" -ForegroundColor Cyan
Write-Host "In World of Warcraft, all WowBridgeDomains_* addons are grouped under WowBridge. Enable them and /reload." -ForegroundColor Cyan
