<#
.SYNOPSIS
    One-click Windows deploy for wow-bridge-domains:
    stop old daemon -> cargo build --release -> install WowBridge + WowBridgeDomains_* addons -> start daemon.
.EXAMPLE
    .\deploy.ps1
    .\deploy.ps1 --flavor _forever_ --include-demo
    .\deploy.ps1 --skip-build
    .\deploy.ps1 --foreground -- --focus-on-command
#>
$ErrorActionPreference = 'Stop'

$script = Join-Path $PSScriptRoot 'scripts/deploy.py'
$python = $null
foreach ($candidate in @('python', 'py')) {
    if (Get-Command $candidate -ErrorAction SilentlyContinue) {
        $python = $candidate
        break
    }
}
if (-not $python) {
    $venvPy = Join-Path (Split-Path -Parent $PSScriptRoot) 'wow-ah/wow-ah-collector/.venv/Scripts/python.exe'
    if (Test-Path -LiteralPath $venvPy -PathType Leaf) {
        $python = $venvPy
    }
}
if (-not $python) {
    throw 'Python 3 not found on PATH. Install Python 3 or run scripts/deploy.py with your venv python.'
}

if ($python -eq 'py') {
    & py -3 $script @args
} else {
    & $python $script @args
}
exit $LASTEXITCODE
