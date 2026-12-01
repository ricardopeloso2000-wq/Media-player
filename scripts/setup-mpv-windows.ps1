<#
.SYNOPSIS
    Downloads and extracts libmpv-2.dll (and optionally yt-dlp.exe) for FloatPlay on Windows.

.DESCRIPTION
    Fetches the latest x86_64 or i686 mpv-dev archive from shinchiro/mpv-winbuild-cmake,
    extracts libmpv-2.dll into the target resource directory (default:
    apps/desktop/src-tauri/resources), verifies its PE header (and SHA-256 when
    provided by the GitHub release asset metadata), and optionally downloads
    yt-dlp.exe (or yt-dlp_x86.exe for x86) with SHA2-256SUMS verification.

.PARAMETER Arch
    Target Windows architecture: "x64" (default, x86_64) or "x86" (i686).

.PARAMETER OutDir
    Destination directory for libmpv-2.dll (and yt-dlp.exe when -IncludeYtDlp is set).
    Defaults to "<repo-root>\apps\desktop\src-tauri\resources".

.PARAMETER MpvReleaseTag
    GitHub release tag in shinchiro/mpv-winbuild-cmake, or "latest".

.PARAMETER IncludeYtDlp
    Also download and verify yt-dlp.exe alongside libmpv-2.dll.

.PARAMETER YtDlpReleaseTag
    GitHub release tag in yt-dlp/yt-dlp, or "latest".

.PARAMETER Force
    Overwrite existing binaries even if already present in OutDir.
#>
[CmdletBinding()]
param(
    [ValidateSet("x64", "x86")]
    [string]$Arch = "x64",
    [string]$OutDir = "",
    [string]$MpvReleaseTag = "latest",
    [switch]$IncludeYtDlp,
    [string]$YtDlpReleaseTag = "latest",
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$RepoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $RepoRoot "apps\desktop\src-tauri\resources"
} else {
    $OutDir = [System.IO.Path]::GetFullPath($OutDir)
}

function Get-GitHubApiHeaders {
    $headers = @{
        "Accept"     = "application/vnd.github+json"
        "User-Agent" = "FloatPlay-Windows-Setup/1.0"
    }
    $token = $env:GITHUB_TOKEN
    if ([string]::IsNullOrWhiteSpace($token)) {
        $token = $env:GH_TOKEN
    }
    if (-not [string]::IsNullOrWhiteSpace($token)) {
        $headers["Authorization"] = "Bearer $token"
    }
    return $headers
}

function Find-SevenZipExecutable {
    foreach ($cmdName in @("7z", "7za", "7zz")) {
        $cmd = Get-Command $cmdName -ErrorAction SilentlyContinue
        if ($cmd -and (Test-Path -LiteralPath $cmd.Source)) {
            return $cmd.Source
        }
    }

    $candidates = @(
        (Join-Path $env:ProgramFiles "7-Zip\7z.exe"),
        (Join-Path ${env:ProgramFiles(x86)} "7-Zip\7z.exe"),
        (Join-Path $env:LOCALAPPDATA "Programs\7-Zip\7z.exe"),
        (Join-Path $env:USERPROFILE "scoop\shims\7z.exe"),
        "C:\ProgramData\chocolatey\bin\7z.exe"
    )
    foreach ($candidate in $candidates) {
        if (-not [string]::IsNullOrWhiteSpace($candidate) -and (Test-Path -LiteralPath $candidate)) {
            return $candidate
        }
    }

    throw "7-Zip (7z.exe) is required to extract mpv-dev .7z archives. Install it via: winget install 7zip.7zip"
}

function Assert-ValidPeBinary {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [int64]$MinBytes = 16384
    )

    if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) {
        throw "Expected binary file does not exist: $FilePath"
    }

    $info = Get-Item -LiteralPath $FilePath
    if ($info.Length -lt $MinBytes) {
        throw "Downloaded file '$FilePath' is unexpectedly small ($($info.Length) bytes)."
    }

    $bytes = [System.IO.File]::ReadAllBytes($FilePath)
    if ($bytes.Length -lt 2 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
        throw "File '$FilePath' is not a valid Windows PE binary (missing MZ header)."
    }
}

function Assert-AssetDigestIfPresent {
    param(
        [Parameter(Mandatory = $true)]$Asset,
        [Parameter(Mandatory = $true)][string]$FilePath
    )

    $digestProp = $Asset.PSObject.Properties["digest"]
    if ($null -eq $digestProp -or [string]::IsNullOrWhiteSpace($digestProp.Value)) {
        return
    }

    $digest = [string]$digestProp.Value
    if ($digest -match '^sha256:([a-fA-F0-9]{64})$') {
        $expected = $Matches[1].ToLowerInvariant()
        $actual = (Get-FileHash -LiteralPath $FilePath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected) {
            throw "SHA-256 mismatch for '$FilePath'. Expected $expected, got $actual."
        }
        Write-Host "Verified SHA-256 checksum ($expected) for $([System.IO.Path]::GetFileName($FilePath))."
    }
}

function Invoke-DownloadFile {
    param(
        [Parameter(Mandatory = $true)][string]$Uri,
        [Parameter(Mandatory = $true)][string]$Destination
    )

    Write-Host "Downloading $Uri ..."
    Invoke-WebRequest -Uri $Uri -OutFile $Destination -Headers @{ "User-Agent" = "FloatPlay-Windows-Setup/1.0" } -UseBasicParsing
}

function Install-LibMpv {
    param(
        [Parameter(Mandatory = $true)][string]$TargetDir,
        [Parameter(Mandatory = $true)][string]$ReleaseTag,
        [Parameter(Mandatory = $true)][string]$TargetArch,
        [Parameter(Mandatory = $true)][bool]$Overwrite
    )

    $destDll = Join-Path $TargetDir "libmpv-2.dll"
    if ((Test-Path -LiteralPath $destDll) -and -not $Overwrite) {
        Assert-ValidPeBinary -FilePath $destDll
        Write-Host "libmpv-2.dll already exists at '$destDll'. Pass -Force to re-download."
        return
    }

    $mpvArchPrefix = if ($TargetArch -eq "x86") { "i686" } else { "x86_64" }
    $sevenZip = Find-SevenZipExecutable
    $apiUrl = if ($ReleaseTag -eq "latest") {
        "https://api.github.com/repos/shinchiro/mpv-winbuild-cmake/releases/latest"
    } else {
        "https://api.github.com/repos/shinchiro/mpv-winbuild-cmake/releases/tags/$ReleaseTag"
    }

    $release = Invoke-RestMethod -Uri $apiUrl -Headers (Get-GitHubApiHeaders) -UseBasicParsing
    $datedPattern = "^mpv-dev-$mpvArchPrefix-\d+.*\.7z$"
    $fallbackPattern = "^mpv-dev-$mpvArchPrefix.*\.7z$"
    $asset = $release.assets |
        Where-Object { $_.name -match $datedPattern } |
        Select-Object -First 1
    if ($null -eq $asset) {
        $asset = $release.assets |
            Where-Object { $_.name -match $fallbackPattern } |
            Select-Object -First 1
    }
    if ($null -eq $asset) {
        throw "Could not find an mpv-dev-$mpvArchPrefix .7z asset in shinchiro/mpv-winbuild-cmake release '$($release.tag_name)'."
    }

    $tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("floatplay-mpv-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $tempDir -Force | Out-Null
    try {
        $archivePath = Join-Path $tempDir $asset.name
        Invoke-DownloadFile -Uri $asset.browser_download_url -Destination $archivePath
        Assert-AssetDigestIfPresent -Asset $asset -FilePath $archivePath

        $extractDir = Join-Path $tempDir "extract"
        New-Item -ItemType Directory -Path $extractDir -Force | Out-Null

        & $sevenZip x $archivePath "-o$extractDir" -y | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "7-Zip extraction failed with exit code $LASTEXITCODE."
        }

        $foundDll = Get-ChildItem -Path $extractDir -Filter "libmpv-2.dll" -Recurse -File | Select-Object -First 1
        if ($null -eq $foundDll) {
            throw "libmpv-2.dll was not found inside '$($asset.name)'."
        }

        Assert-ValidPeBinary -FilePath $foundDll.FullName
        Copy-Item -LiteralPath $foundDll.FullName -Destination $destDll -Force
        Write-Host "Installed libmpv-2.dll ($mpvArchPrefix, $($release.tag_name)) to '$destDll'."
    } finally {
        if (Test-Path -LiteralPath $tempDir) {
            Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

function Install-YtDlp {
    param(
        [Parameter(Mandatory = $true)][string]$TargetDir,
        [Parameter(Mandatory = $true)][string]$ReleaseTag,
        [Parameter(Mandatory = $true)][string]$TargetArch,
        [Parameter(Mandatory = $true)][bool]$Overwrite
    )

    $destExe = Join-Path $TargetDir "yt-dlp.exe"
    if ((Test-Path -LiteralPath $destExe) -and -not $Overwrite) {
        Assert-ValidPeBinary -FilePath $destExe
        Write-Host "yt-dlp.exe already exists at '$destExe'. Pass -Force to re-download."
        return
    }

    $assetName = if ($TargetArch -eq "x86") { "yt-dlp_x86.exe" } else { "yt-dlp.exe" }
    $escapedAssetName = [regex]::Escape($assetName)
    $apiUrl = if ($ReleaseTag -eq "latest") {
        "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest"
    } else {
        "https://api.github.com/repos/yt-dlp/yt-dlp/releases/tags/$ReleaseTag"
    }

    $release = Invoke-RestMethod -Uri $apiUrl -Headers (Get-GitHubApiHeaders) -UseBasicParsing
    $exeAsset = $release.assets | Where-Object { $_.name -eq $assetName } | Select-Object -First 1
    $sumsAsset = $release.assets | Where-Object { $_.name -eq "SHA2-256SUMS" } | Select-Object -First 1
    if ($null -eq $exeAsset) {
        throw "Could not find $assetName in yt-dlp release '$($release.tag_name)'."
    }

    $tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("floatplay-ytdlp-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $tempDir -Force | Out-Null
    try {
        $tmpExe = Join-Path $tempDir $assetName
        Invoke-DownloadFile -Uri $exeAsset.browser_download_url -Destination $tmpExe
        Assert-ValidPeBinary -FilePath $tmpExe

        if ($null -ne $sumsAsset) {
            $sumsPath = Join-Path $tempDir "SHA2-256SUMS"
            Invoke-DownloadFile -Uri $sumsAsset.browser_download_url -Destination $sumsPath
            $sumLine = Get-Content -LiteralPath $sumsPath | Where-Object { $_ -match "\s+\*?$escapedAssetName$" } | Select-Object -First 1
            if ($null -eq $sumLine -or $sumLine -notmatch "^([a-fA-F0-9]{64})\s+\*?$escapedAssetName$") {
                throw "Could not locate $assetName checksum entry in SHA2-256SUMS."
            }
            $expected = $Matches[1].ToLowerInvariant()
            $actual = (Get-FileHash -LiteralPath $tmpExe -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actual -ne $expected) {
                throw "SHA-256 mismatch for $assetName. Expected $expected, got $actual."
            }
            Write-Host "Verified SHA-256 checksum ($expected) for $assetName."
        } else {
            Assert-AssetDigestIfPresent -Asset $exeAsset -FilePath $tmpExe
        }

        Copy-Item -LiteralPath $tmpExe -Destination $destExe -Force
        Write-Host "Installed $assetName ($($release.tag_name)) to '$destExe'."
    } finally {
        if (Test-Path -LiteralPath $tempDir) {
            Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

Install-LibMpv -TargetDir $OutDir -ReleaseTag $MpvReleaseTag -TargetArch $Arch -Overwrite ([bool]$Force)
if ($IncludeYtDlp) {
    Install-YtDlp -TargetDir $OutDir -ReleaseTag $YtDlpReleaseTag -TargetArch $Arch -Overwrite ([bool]$Force)
}
