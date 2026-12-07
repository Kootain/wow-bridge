<#
.SYNOPSIS
    一键部署（Windows）：编译 -> 装 _forever_ 插件 -> 更新 Python SDK -> 开启自动切前台启动 daemon。
    首次运行会提示输入 WoW 目录并保存到 .deploy.local.json（已 gitignore）。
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
    throw 'Python 3 not found on PATH.'
}

if ($python -eq 'py') {
    & py -3 $script @args
} else {
    & $python $script @args
}
exit $LASTEXITCODE
