#Requires -Version 5.1
param(
    [string]$Version,
    [ValidateNotNullOrEmpty()]
    [string]$InstallDir = (Join-Path $HOME '.local\bin')
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$repo = 'onichandame/den'

# Query the native processor even when PowerShell itself runs under emulation.
$cpu = Get-CimInstance -ClassName Win32_Processor | Select-Object -First 1
$arch = switch ($cpu.Architecture) {
    9  { 'x86_64' }
    12 { 'aarch64' }
    default { throw "den: unsupported Windows processor architecture $($cpu.Architecture)" }
}

if (-not $PSBoundParameters.ContainsKey('Version')) {
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/latest" -UseBasicParsing
    $Version = $release.tag_name
}
if ($Version -cnotmatch '\Av[0-9]+\.[0-9]+\.[0-9]+\z') {
    throw 'den: expected a release version of the form vX.Y.Z'
}

$asset = "den-$Version-windows-$arch.zip"
$uri = "https://github.com/$repo/releases/download/$Version/$asset"
$InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir)
$destination = Join-Path $InstallDir 'den.exe'
# Stage on the same volume so a failed download or replacement leaves den intact.
$stage = Join-Path $InstallDir ('.den-' + [guid]::NewGuid())
[void][IO.Directory]::CreateDirectory($stage)
try {
    $archive = Join-Path $stage $asset
    $candidate = Join-Path $stage 'den.exe'
    Invoke-WebRequest -Uri $uri -OutFile $archive -UseBasicParsing

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        if ($zip.Entries.Count -ne 1 -or $zip.Entries[0].FullName -cne 'den.exe') {
            throw "den: expected only den.exe at the root of $asset"
        }
        [IO.Compression.ZipFileExtensions]::ExtractToFile($zip.Entries[0], $candidate)
    } finally {
        $zip.Dispose()
    }

    $reported = & $candidate --version
    if ($LASTEXITCODE -ne 0 -or "$reported" -cne "den $($Version.Substring(1))") {
        throw "den: $asset did not report the expected version $Version"
    }

    if (-not [IO.File]::Exists($destination)) {
        [IO.File]::Move($candidate, $destination)
    } elseif ((Get-FileHash -LiteralPath $candidate).Hash -ne (Get-FileHash -LiteralPath $destination).Hash) {
        try {
            [IO.File]::Replace($candidate, $destination, [NullString]::Value)
        } catch {
            throw "den: could not replace $destination. Run 'den daemon stop' in each active repository and retry. $_"
        }
    }
    Write-Output "Installed den $Version at $destination"
    if (($env:PATH -split ';') -notcontains $InstallDir) {
        Write-Output "Add $InstallDir to PATH."
    }
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
