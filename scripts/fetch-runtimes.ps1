<#
.SYNOPSIS
    Downloads and stages the portable PHP + MariaDB runtimes used by the launcher.

.DESCRIPTION
    Downloads official Windows builds:
      * PHP 8.3 (NTS, x64)  -> resources/php
      * MariaDB 11.5 (x64)  -> resources/mariadb

    Downloads are cached in resources/cache so re-runs are instant.

.EXAMPLE
    pwsh -File scripts/fetch-runtimes.ps1
#>
[CmdletBinding()]
param(
    [string]$PhpUrl = 'https://windows.php.net/downloads/releases/latest/php-8.3-nts-Win32-vs16-x64-latest.zip',
    [string]$MariaDbUrl = 'https://archive.mariadb.org/mariadb-11.5.2/winx64-packages/mariadb-11.5.2-winx64.zip'
)

$ErrorActionPreference = 'Stop'

$root      = Split-Path -Parent $PSScriptRoot
$resources = Join-Path $root 'resources'
$cache     = Join-Path $resources 'cache'
$phpDir    = Join-Path $resources 'php'
$mariaDir  = Join-Path $resources 'mariadb'

New-Item -ItemType Directory -Force -Path $cache | Out-Null

function Get-Zip([string]$Url, [string]$OutFile) {
    if (Test-Path $OutFile) {
        Write-Host "cached: $(Split-Path -Leaf $OutFile)"
        return $OutFile
    }
    Write-Host "downloading: $Url"
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Invoke-WebRequest -Uri $Url -OutFile $OutFile -UseBasicParsing
    $sw.Stop()
    Write-Host ("  done in {0:N1}s ({1:N0} MB)" -f $sw.Elapsed.TotalSeconds, ((Get-Item $OutFile).Length / 1MB))
    return $OutFile
}

function Expand-ZipTo([string]$Zip, [string]$Destination, [string]$MarkerFile) {
    # The PHP zip extracts flat (no root folder); MariaDB has one.
    if (Test-Path $Destination) { Remove-Item -Recurse -Force $Destination }
    New-Item -ItemType Directory -Force -Path $Destination | Out-Null
    $tmp = Join-Path (Split-Path -Parent $Destination) '.extract'
    if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
    New-Item -ItemType Directory -Force -Path $tmp | Out-Null
    Expand-Archive -Path $Zip -DestinationPath $tmp -Force

    if (Test-Path (Join-Path $tmp $MarkerFile)) {
        # flat layout - move contents up
        Get-ChildItem $tmp | Move-Item -Destination $Destination -Force
    } else {
        $root = Get-ChildItem $tmp -Directory | Select-Object -First 1
        Get-ChildItem $root.FullName | Move-Item -Destination $Destination -Force
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $root.FullName
    }
    Remove-Item -Recurse -Force $tmp
}

# ---------------------------------------------------------------- PHP
$phpZip = Get-Zip $PhpUrl (Join-Path $cache 'php-8.3-nts-x64.zip')
Write-Host 'extracting PHP...'
Expand-ZipTo $phpZip $phpDir 'php.exe'

# Drop dev-only tooling that has no place in a shipped bundle.
foreach ($junk in @('phpdbg.exe', 'php-win.exe', 'deplister.exe', 'php8phpdbg.dll')) {
    $p = Join-Path $phpDir $junk
    if (Test-Path $p) { Remove-Item -Force $p }
}
if (Test-Path (Join-Path $phpDir 'dev')) { Remove-Item -Recurse -Force (Join-Path $phpDir 'dev') }
if (Test-Path (Join-Path $phpDir 'extras')) { Remove-Item -Recurse -Force (Join-Path $phpDir 'extras') }

# ---------------------------------------------------------------- MariaDB
$mdZip = Get-Zip $MariaDbUrl (Join-Path $cache 'mariadb-11.5.2-winx64.zip')
Write-Host 'extracting MariaDB...'
Expand-ZipTo $mdZip $mariaDir 'bin\mysqld.exe'

# Trim symbols/PDB files and the static libs - not needed to run the server.
Get-ChildItem $mariaDir -Recurse -Include *.pdb, *.lib -File | Remove-Item -Force

# ---------------------------------------------------------------- php.ini
$phpExe = Join-Path $phpDir 'php.exe'
if (-not (Test-Path $phpExe)) { throw "php.exe not found in $phpDir" }

$extensions = @('curl', 'fileinfo', 'gd', 'intl', 'mbstring', 'openssl', 'pdo_mysql', 'pdo_sqlite', 'sqlite3', 'zip')
$extLines = foreach ($e in $extensions) {
    if (Test-Path (Join-Path $phpDir "ext\php_$e.dll")) { "extension=$e" }
}

$ini = @"
[PHP]
extension_dir = "ext"
$($extLines -join "`r`n")

memory_limit = 512M
max_execution_time = 180
max_input_vars = 5000
post_max_size = 64M
upload_max_filesize = 64M
date.timezone = UTC

display_errors = Off
display_startup_errors = Off
log_errors = On
error_reporting = E_ALL & ~E_DEPRECATED & ~E_NOTICE

session.cookie_httponly = 1
session.use_strict_mode = 1

opcache.enable = 1
opcache.enable_cli = 0
opcache.memory_consumption = 128
opcache.max_accelerated_files = 10000
opcache.validate_timestamps = 0
"@

Set-Content -Path (Join-Path $phpDir 'php.ini') -Value $ini -Encoding ASCII

Write-Host ''
Write-Host 'runtimes ready:'
Write-Host ("  php     {0}  ({1:N0} MB)" -f $phpExe, ((Get-ChildItem $phpDir -Recurse -File | Measure-Object Length -Sum).Sum / 1MB))
Write-Host ("  mariadb {0}  ({1:N0} MB)" -f (Join-Path $mariaDir 'bin\mysqld.exe'), ((Get-ChildItem $mariaDir -Recurse -File | Measure-Object Length -Sum).Sum / 1MB))
