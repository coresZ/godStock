# 生成自动更新清单 update.json（免安装版）。
# 用法：pwsh scripts/generate-update-json.ps1 -Version 1.8.0 \
#         -NotesFile release/RELEASE_NOTES-v1.8.0.md \
#         -ExePath release-package/TianTi.exe \
#         -OutFile release-package/update.json
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$NotesFile,
    [Parameter(Mandatory = $true)][string]$ExePath,
    [Parameter(Mandatory = $true)][string]$OutFile,
    [string]$Repo = "coresZ/godStock",
    [string]$MinSupportedVersion = "1.7.0"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$Version = $Version.TrimStart("v")
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "非法版本号：$Version" }
if (-not (Test-Path -LiteralPath $NotesFile)) { throw "找不到发行说明：$NotesFile" }
if (-not (Test-Path -LiteralPath $ExePath)) { throw "找不到 TianTi.exe：$ExePath" }

$exeName = Split-Path -Leaf $ExePath
$exeHash = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash.ToUpperInvariant()
$exeSize = (Get-Item -LiteralPath $ExePath).Length
$notes = [System.IO.File]::ReadAllText($NotesFile, [System.Text.Encoding]::UTF8).Trim()
$publishedAt = [DateTime]::UtcNow.ToString("yyyy-MM-ddTHH:mm:ssZ")
$url = "https://github.com/$Repo/releases/download/v$Version/$exeName"

$manifest = [ordered]@{
    schema              = 1
    version             = $Version
    pubDate             = $publishedAt
    notes               = $notes
    minSupportedVersion = $MinSupportedVersion
    assets              = [ordered]@{
        portable = [ordered]@{
            filename = $exeName
            url      = $url
            size     = $exeSize
            sha256   = $exeHash
        }
    }
}

$json = $manifest | ConvertTo-Json -Depth 8
$dir = Split-Path -Parent $OutFile
if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
[System.IO.File]::WriteAllText($OutFile, $json, (New-Object System.Text.UTF8Encoding($false)))
Write-Host "update.json -> $OutFile (version=$Version, size=$exeSize, sha256=$exeHash)"
