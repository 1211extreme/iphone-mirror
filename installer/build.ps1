param(
    [string]$Compiler,
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'
$project = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$target = Join-Path $project 'target'
$sources = Join-Path $target 'release-sources'
$notices = Join-Path $target 'setup-notices'
$dist = Join-Path $project 'dist'
$cargo = Join-Path $project '.tools\cargo\bin\cargo.exe'
$environment = @{}
foreach ($name in 'CARGO_HOME', 'RUSTUP_HOME', 'IPHONE_MIRROR_BUILD_ONLY') {
    $environment[$name] = [Environment]::GetEnvironmentVariable($name)
}

if (!$Compiler) {
    $Compiler = Join-Path $project '.tools\inno6\ISCC.exe'
    if (!(Test-Path -LiteralPath $Compiler)) { $Compiler = 'ISCC.exe' }
}
$Compiler = (Get-Command -Name $Compiler -CommandType Application -ErrorAction Stop).Source

if (Test-Path -LiteralPath $cargo) {
    $env:CARGO_HOME = Join-Path $project '.tools\cargo'
    $env:RUSTUP_HOME = Join-Path $project '.tools\rustup'
} else {
    $cargo = 'cargo.exe'
}

Push-Location -LiteralPath $project
try {
    $env:IPHONE_MIRROR_BUILD_ONLY = '1'
    $cargoFlags = @()
    if ($Offline) { $cargoFlags += '--offline' }
    & (Join-Path $project 'Build iPhone Mirror.cmd') @cargoFlags
    if ($LASTEXITCODE -ne 0) { throw 'iPhone Mirror build failed.' }

    $null = New-Item -ItemType Directory -Force -Path $sources, $dist
    if (Test-Path -LiteralPath $notices) {
        $resolved = (Resolve-Path -LiteralPath $notices).Path
        if ($resolved -ne (Join-Path $project 'target\setup-notices') -or
            (Get-Item -LiteralPath $resolved -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'Unexpected notices directory.'
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
    $null = New-Item -ItemType Directory -Path $notices

    $components = @(
        @{
            file = 'ffmpeg-9.0.2.tar.xz'
            url = 'https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz'
            sha256 = '8C3850283EB25FA026482078A04051E0BE17347B09EF81A0849BEC15A96E002E'
            licenses = @('ffmpeg-9.0.2/LICENSE.md', 'ffmpeg-9.0.2/COPYING.LGPLv2.1')
        },
        @{
            file = 'libusb-win32-src-1.2.6.0.zip'
            url = 'https://downloads.sourceforge.net/project/libusb-win32/libusb-win32-releases/1.2.6.0/libusb-win32-src-1.2.6.0.zip'
            sha256 = 'F3FAF094C9B3415EDE42EEB5032FEDA2E71945F13F0CA3DA58CA10DCB439BFEE'
            licenses = @('libusb-win32-src-1.2.6.0/COPYING_GPL.txt', 'libusb-win32-src-1.2.6.0/COPYING_LGPL.txt')
        }
    )
    foreach ($component in $components) {
        $archive = Join-Path $sources $component.file
        $bundled = Join-Path $project ('release-sources\' + $component.file)
        if (!(Test-Path -LiteralPath $archive) -and (Test-Path -LiteralPath $bundled)) {
            Copy-Item -LiteralPath $bundled -Destination $archive
        }
        if (!(Test-Path -LiteralPath $archive)) {
            if ($Offline) { throw "Missing cached source archive: $archive" }
            $partial = "$archive.download"
            Invoke-WebRequest -Uri $component.url -OutFile $partial -TimeoutSec 90
            if ((Get-FileHash -LiteralPath $partial -Algorithm SHA256).Hash -ne $component.sha256) {
                Remove-Item -LiteralPath $partial
                throw "Source checksum does not match: $($component.file)"
            }
            Move-Item -LiteralPath $partial -Destination $archive
        }
        if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $component.sha256) {
            throw "Source checksum does not match: $($component.file)"
        }
        $entries = $component.licenses
        & tar.exe -xf $archive -C $notices @entries
        if ($LASTEXITCODE -ne 0) { throw "Cannot extract licenses from $archive" }
    }
    Copy-Item -LiteralPath 'airplay\playfair\LICENSE.md' -Destination (Join-Path $notices 'PlayFair.txt')

    $metadata = & $cargo metadata --locked --filter-platform x86_64-pc-windows-msvc --format-version 1 @cargoFlags
    if ($LASTEXITCODE -ne 0) { throw 'Cargo could not resolve dependency licenses.' }
    $metadata = $metadata | ConvertFrom-Json
    $resolvedIds = @($metadata.resolve.nodes.id)
    $manifest = foreach ($package in ($metadata.packages | Sort-Object name, version)) {
        if (!$package.source -or $package.id -notin $resolvedIds) { continue }
        $license = if ($package.license) { $package.license } else { $package.license_file }
        "$($package.name) $($package.version) | $license"

        $packageRoot = Split-Path -Parent $package.manifest_path
        $licenseFiles = @(Get-ChildItem -LiteralPath $packageRoot -File | Where-Object {
            $_.Name -match '^(LICENSE|LICENCE|COPYING|NOTICE|COPYRIGHT|THIRD[-_]PARTY)([._-].*)?$'
        })
        if ($package.license_file) {
            $licenseFiles += Get-Item -LiteralPath (Join-Path $packageRoot $package.license_file)
        }
        if ($licenseFiles.Count -gt 0) {
            $destination = Join-Path $notices "Rust\$($package.name)-$($package.version)"
            $null = New-Item -ItemType Directory -Force -Path $destination
            foreach ($file in ($licenseFiles | Sort-Object FullName -Unique)) {
                Copy-Item -LiteralPath $file.FullName -Destination $destination
            }
        }
    }
    $manifest | Set-Content -LiteralPath (Join-Path $notices 'Rust dependencies.txt') -Encoding utf8

    & $Compiler /Qp (Join-Path $PSScriptRoot 'iPhone Mirror.iss')
    if ($LASTEXITCODE -ne 0) { throw 'iPhone Mirror Setup build failed.' }

    $sourceZip = Join-Path $dist 'iPhone Mirror 1.0 Source.zip'
    $sourceFiles = @(
        '.cargo', '.gitignore', 'airplay', 'assets', 'docs', 'driver', 'installer', 'src', 'ui',
        'Build iPhone Mirror.cmd', 'build.rs', 'Cargo.lock', 'Cargo.toml',
        'LICENSE', 'README.md', 'THIRD-PARTY.md'
    )
    $archives = @($components | ForEach-Object { "release-sources/$($_.file)" })
    & tar.exe -a -cf $sourceZip @sourceFiles -C $target @archives
    if ($LASTEXITCODE -ne 0) { throw 'Cannot create the corresponding source archive.' }
    $setupFile = Get-Item -LiteralPath (Join-Path $dist 'iPhone Mirror Setup.exe')
    $version = $setupFile.VersionInfo.FileVersion.Trim()
    $github = (New-Item -ItemType Directory -Force -Path (Join-Path $dist 'github')).FullName
    $releaseSetup = Join-Path $github "iPhone-Mirror-$version-Setup-x64.exe"
    $releaseSource = Join-Path $github "iPhone-Mirror-$version-Source.zip"
    Copy-Item -LiteralPath $setupFile.FullName -Destination $releaseSetup -Force
    Copy-Item -LiteralPath $sourceZip -Destination $releaseSource -Force
    $checksums = Join-Path $github 'SHA256SUMS.txt'
    Get-FileHash -Algorithm SHA256 -LiteralPath @($releaseSetup, $releaseSource) | ForEach-Object {
        '{0}  {1}' -f $_.Hash.ToLowerInvariant(), (Split-Path -Leaf $_.Path)
    } | Set-Content -LiteralPath $checksums -Encoding ascii
    Get-Item -LiteralPath $releaseSetup, $releaseSource, $checksums
} finally {
    Pop-Location
    foreach ($name in $environment.Keys) {
        [Environment]::SetEnvironmentVariable($name, $environment[$name])
    }
}
