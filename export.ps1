# 导出 Windows Release 包：编译 -> 收集可执行文件与工具链配置 -> 压缩到用户 Downloads 目录
# 用法： powershell -ExecutionPolicy Bypass -File .\export.ps1
[CmdletBinding()]
param(
    [string]$OutputDir = (Join-Path $env:USERPROFILE 'Downloads')
)

$ErrorActionPreference = 'Stop'
$projectRoot = $PSScriptRoot
$stageDir = Join-Path $projectRoot 'target\dist\DTCHelper'

Push-Location $projectRoot
try {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw '未找到 cargo 命令，请确认 Rust 工具链已加入 PATH'
    }

    cargo build --release -p dtc-app
    if ($LASTEXITCODE -ne 0) {
        throw 'cargo build 失败'
    }

    $exe = Join-Path $projectRoot 'target\release\dtc-app.exe'
    if (-not (Test-Path $exe)) {
        throw "未找到构建产物：$exe"
    }

    # 从 workspace Cargo.toml 读取版本号
    $cargo = Get-Content (Join-Path $projectRoot 'Cargo.toml') -Raw -Encoding UTF8
    if ($cargo -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
        throw '无法从 Cargo.toml 解析版本号'
    }
    $version = $Matches[1]

    if (Test-Path $stageDir) {
        Remove-Item $stageDir -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path (Join-Path $stageDir 'assets\toolchains') | Out-Null

    Copy-Item $exe (Join-Path $stageDir 'DTCHelper.exe')
    Copy-Item (Join-Path $projectRoot 'assets\toolchains\*.yaml') (Join-Path $stageDir 'assets\toolchains')

    $files = Get-ChildItem $stageDir -Recurse -File
    $total = ($files | Measure-Object -Property Length -Sum).Sum
    Write-Host ("产物：{0} 个文件，合计 {1:N2} MB" -f $files.Count, ($total / 1MB))
    Write-Host ("可执行文件：{0:N2} MB" -f ((Get-Item (Join-Path $stageDir 'DTCHelper.exe')).Length / 1MB))

    New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
    $zip = Join-Path $OutputDir "DTCHelper-$version-win64.zip"
    if (Test-Path $zip) {
        try {
            Remove-Item $zip -Force -ErrorAction Stop
        }
        catch {
            # 已被资源管理器或安全软件占用时改用带时间戳的文件名。
            $zip = Join-Path $OutputDir ("DTCHelper-$version-win64-{0}.zip" -f (Get-Date -Format 'HHmmss'))
            Write-Host ("同名压缩包被占用，改写为 {0}" -f (Split-Path $zip -Leaf))
        }
    }
    Compress-Archive -Path (Join-Path $stageDir '*') -DestinationPath $zip -CompressionLevel Optimal
    Write-Host ("压缩包：{0}（{1:N2} MB）" -f $zip, ((Get-Item $zip).Length / 1MB))
}
finally {
    Pop-Location
}
