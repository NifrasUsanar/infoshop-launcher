<#
.SYNOPSIS
    Builds the InfoShop POS portable bundle (and the cPanel-ready release).

.DESCRIPTION
    1. Ensures the portable PHP + MariaDB runtimes are staged.
    2. Builds the Laravel frontend assets (Vite).
    3. Copies the publishable application into dist/stage/app.
    4. Creates a MariaDB data directory, migrates + seeds it.
    5. Assembles dist/infoshop-pos/ and zips it.
    6. Exports dist/infoshop-release/ (the same app, ready for cPanel).

.EXAMPLE
    pwsh -File scripts/package.ps1
#>
[CmdletBinding()]
param(
    [string]$AppSource = '',
    [string]$OutputDir = '',
    [switch]$SkipAssets,
    [switch]$SkipSeed,
    [switch]$SkipZip
)

$ErrorActionPreference = 'Stop'

$root       = Split-Path -Parent $PSScriptRoot
$repoRoot   = Split-Path -Parent $root
$AppSource  = if ($AppSource) { $AppSource } else { Join-Path $repoRoot 'infoshop' }
$OutputDir  = if ($OutputDir) { $OutputDir } else { Join-Path $root 'dist' }

$phpDir     = Join-Path $root 'resources\php'
$mariaDir   = Join-Path $root 'resources\mariadb'
$stage      = Join-Path $OutputDir 'stage'
$bundle     = Join-Path $OutputDir 'infoshop-pos'
$releaseDir = Join-Path $OutputDir 'infoshop-release'

$DbName     = 'infoshop'
$DbUser     = 'infoshop'
$DbPass     = 'infoshop-app'
$RootPass   = 'infoshop-root'
$BuildPort  = 3310

function Say($msg) { Write-Host "[package] $msg" }

# Runs a tool and shows everything it says.
#
# A tool that writes a warning to stderr must not end the script: under
# Windows PowerShell that is an error record, and the error preference of
# the script is "stop". The exit code of the tool is what decides whether
# the step worked.
function Invoke-Tool([scriptblock]$tool) {
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $output = & $tool 2>&1
        $output | ForEach-Object { Write-Host $_ }
        return $output
    } finally {
        $ErrorActionPreference = $previous
    }
}

# A running launcher keeps data\ and the logs locked; the bundle would be
# copied from a live installation and the zip step would fail.
$running = Get-Process -Name 'infoshop-pos', 'infoshop-launcher' -ErrorAction SilentlyContinue
if ($running) {
    throw 'an InfoShop launcher is still running - quit it (tray icon > Quit) and run the package script again'
}

# ---------------------------------------------------------------- runtimes
if (-not (Test-Path (Join-Path $phpDir 'php.exe')) -or -not (Test-Path (Join-Path $mariaDir 'bin\mysqld.exe'))) {
    Say 'staging runtimes (download)...'
    & (Join-Path $PSScriptRoot 'fetch-runtimes.ps1')
}

$phpExe   = Join-Path $phpDir 'php.exe'
$mysqld   = Join-Path $mariaDir 'bin\mysqld.exe'
$mysqlCli = Join-Path $mariaDir 'bin\mysql.exe'
$mysqlAdm = Join-Path $mariaDir 'bin\mysqladmin.exe'
$dumpExe = Join-Path $mariaDir 'bin\mysqldump.exe'
$installDb= Join-Path $mariaDir 'bin\mariadb-install-db.exe'

# ---------------------------------------------------------------- frontend
if (-not $SkipAssets) {
    Say 'building frontend assets (npm run build)...'
    Push-Location $AppSource
    try {
        # The output of the tool is merged with its error stream: under
        # Windows PowerShell a warning on stderr would otherwise end the
        # script before the build is checked.
        Invoke-Tool { & npm run build }
        if ($LASTEXITCODE -ne 0) { throw 'npm run build failed' }
    } finally { Pop-Location }
}

# ---------------------------------------------------------------- stage app
Say 'copying application...'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

$appStage = Join-Path $stage 'app'
$exclude  = @(
    '.git', 'node_modules', '.idea', '.vscode', 'tests',
    'public/hot', '.env', 'database/database.sqlite'
)
$robocopyArgs = @($AppSource, $appStage, '/E', '/XJ', '/NFL', '/NDL', '/NJH', '/NJS', '/NP', '/R:1', '/W:1', '/XD')
foreach ($e in $exclude) { $robocopyArgs += (Join-Path $AppSource $e) }
$robocopyArgs += @('/XF', '*.log', '.env', '*.sqlite')

& robocopy @robocopyArgs | Out-Null
if ($LASTEXITCODE -ge 8) { throw "robocopy failed with code $LASTEXITCODE" }

# Fresh writable directories.
foreach ($d in @('storage\logs', 'storage\framework\cache\data', 'storage\framework\sessions',
                 'storage\framework\views', 'storage\app\public', 'bootstrap\cache')) {
    $p = Join-Path $appStage $d
    New-Item -ItemType Directory -Force -Path $p | Out-Null
    Get-ChildItem $p -File -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
}
Remove-Item (Join-Path $appStage 'public\hot') -Force -ErrorAction SilentlyContinue

# The storage link (junction on Windows) does not survive packaging/zip; the
# launcher recreates public/storage -> storage/app/public at every start.
# A plain copied directory here would hide uploads made after install.
$staleStorage = Join-Path $appStage 'public\storage'
if (Test-Path $staleStorage) { Remove-Item -Recurse -Force $staleStorage }

# Router for the PHP built-in server.
Copy-Item (Join-Path $PSScriptRoot 'router.php') (Join-Path $appStage 'router.php') -Force

# ---------------------------------------------------------------- databases
$datadir = Join-Path $stage 'data\mysql'
Say 'initialising MariaDB data directory...'
New-Item -ItemType Directory -Force -Path $datadir | Out-Null
Invoke-Tool { & $installDb --datadir="$datadir" --port=$BuildPort --password=$RootPass }
if ($LASTEXITCODE -ne 0) { throw 'mariadb-install-db failed' }

$myIni = Join-Path $stage 'data\my.ini'
@"
[mysqld]
basedir=$($mariaDir -replace '\\','/')
datadir=$($datadir -replace '\\','/')
port=$BuildPort
bind-address=127.0.0.1
skip-name-resolve
character-set-server=utf8mb4
collation-server=utf8mb4_unicode_ci
default-storage-engine=InnoDB
innodb-buffer-pool-size=64M
innodb_log_file_size=32M
max-connections=50
skip-ssl

[client]
port=$BuildPort
"@ | Set-Content -Path $myIni -Encoding ASCII

$errFile = Join-Path $stage 'data\mysqld-build.log'
Say 'starting MariaDB for the build...'
$proc = Start-Process -FilePath $mysqld -ArgumentList "--defaults-file=$myIni" -WindowStyle Hidden -PassThru `
        -RedirectStandardError $errFile -RedirectStandardOutput (Join-Path $stage 'data\mysqld-build.out')

$ready = $false
for ($i = 0; $i -lt 60; $i++) {
    Start-Sleep -Milliseconds 500
    if (Get-NetTCPConnection -State Listen -LocalPort $BuildPort -ErrorAction SilentlyContinue) { $ready = $true; break }
    if ($proc.HasExited) { break }
}
if (-not $ready) {
    Get-Content $errFile -Tail 20 -ErrorAction SilentlyContinue | Write-Host
    throw 'MariaDB did not start during the build'
}

function Invoke-Sql([string]$sql) {
    $out = & $mysqlCli --skip-ssl -h 127.0.0.1 -P $BuildPort -u root "-p$RootPass" -e $sql 2>&1
    if ($LASTEXITCODE -ne 0) { throw "mysql failed: $out" }
    return $out
}

Say 'creating database and user...'
Invoke-Sql "CREATE DATABASE IF NOT EXISTS ``$DbName`` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;" | Out-Null
Invoke-Sql "CREATE USER IF NOT EXISTS '$DbUser'@'127.0.0.1' IDENTIFIED BY '$DbPass'; CREATE USER IF NOT EXISTS '$DbUser'@'localhost' IDENTIFIED BY '$DbPass'; GRANT ALL PRIVILEGES ON ``$DbName``.* TO '$DbUser'@'127.0.0.1'; GRANT ALL PRIVILEGES ON ``$DbName``.* TO '$DbUser'@'localhost'; FLUSH PRIVILEGES;" | Out-Null

# ---------------------------------------------------------------- laravel
$envTemplate = Get-Content (Join-Path $root 'launcher.env') -Raw
$buildEnv = $envTemplate -replace '__APP_KEY__', '' -replace '__DB_PORT__', $BuildPort -replace '__HTTP_PORT__', '8080'
Set-Content -Path (Join-Path $appStage '.env') -Value $buildEnv -Encoding UTF8

Say 'generating application key...'
$keyLine = Invoke-Tool { & $phpExe (Join-Path $appStage 'artisan') key:generate --show --force }
$appKey = ($keyLine | Select-Object -Last 1).Trim()
if (-not $appKey.StartsWith('base64:')) { throw "could not read the app key: $appKey" }

$env:DB_CONNECTION = 'mysql'
$env:DB_HOST       = '127.0.0.1'
$env:DB_PORT       = "$BuildPort"
$env:DB_DATABASE   = $DbName
$env:DB_USERNAME   = $DbUser
$env:DB_PASSWORD   = $DbPass

Say 'running migrations...'
Invoke-Tool { & $phpExe (Join-Path $appStage 'artisan') migrate --force }
if ($LASTEXITCODE -ne 0) { throw 'migrations failed' }

if (-not $SkipSeed) {
    Say 'seeding demo data...'
    Invoke-Tool { & $phpExe (Join-Path $appStage 'artisan') db:seed --force }
    if ($LASTEXITCODE -ne 0) { throw 'seeding failed' }
}

Say 'exporting SQL dump for cPanel...'
$sqlPath = Join-Path $stage 'infoshop.sql'
Invoke-Tool { & $dumpExe --skip-ssl -h 127.0.0.1 -P $BuildPort -u root "-p$RootPass" --databases $DbName "--result-file=$sqlPath" }
if ($LASTEXITCODE -ne 0) { throw 'mysqldump failed' }

# ---------------------------------------------------------------- shutdown
Say 'stopping MariaDB...'
Invoke-Tool { & $mysqlAdm --skip-ssl -h 127.0.0.1 -P $BuildPort -u root "-p$RootPass" shutdown }
for ($i = 0; $i -lt 40; $i++) {
    Start-Sleep -Milliseconds 500
    if ($proc.HasExited) { break }
}
if (-not $proc.HasExited) { $proc | Stop-Process -Force }

# Strip build-time artefacts from the data directory.
Remove-Item (Join-Path $datadir 'my.ini') -Force -ErrorAction SilentlyContinue
Get-ChildItem $datadir -Filter '*.err' -File -ErrorAction SilentlyContinue | Remove-Item -Force
Remove-Item (Join-Path $datadir '*.pid') -Force -ErrorAction SilentlyContinue
Remove-Item (Join-Path $stage 'data\mysqld-build.log') -Force -ErrorAction SilentlyContinue
Remove-Item (Join-Path $stage 'data\mysqld-build.out') -Force -ErrorAction SilentlyContinue
Remove-Item (Join-Path $stage 'data\my.ini') -Force -ErrorAction SilentlyContinue

# ---------------------------------------------------------------- assemble
Say 'assembling bundle...'
if (Test-Path $bundle) { Remove-Item -Recurse -Force $bundle }
New-Item -ItemType Directory -Force -Path $bundle | Out-Null

Copy-Item $appStage (Join-Path $bundle 'app') -Recurse -Force
Copy-Item $phpDir   (Join-Path $bundle 'php')     -Recurse -Force
Copy-Item $mariaDir (Join-Path $bundle 'mariadb') -Recurse -Force

New-Item -ItemType Directory -Force -Path (Join-Path $bundle 'data') | Out-Null
Copy-Item $datadir (Join-Path $bundle 'data\mysql') -Recurse -Force

# Runtime logs never ship: they are empty on a fresh install and they would
# block the zip while the app is running.
New-Item -ItemType Directory -Force -Path (Join-Path $bundle 'data\logs') | Out-Null
Get-ChildItem (Join-Path $bundle 'data\logs') -File -ErrorAction SilentlyContinue | Remove-Item -Force

# The .env template ships with the baked key.
Set-Content -Path (Join-Path $bundle 'launcher.env') `
    -Value ($envTemplate -replace '__APP_KEY__', $appKey) -Encoding UTF8

# Launcher binary: one executable that opens the app in its own window
# (--browser switches back to the classic browser launch).
$exe = Join-Path $root 'target\release\infoshop-launcher.exe'
if (-not (Test-Path $exe)) {
    Say 'building launcher binary (cargo build --release)...'
    $cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    & $cargo build --release --manifest-path (Join-Path $root 'Cargo.toml')
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
}
Copy-Item $exe (Join-Path $bundle 'infoshop-pos.exe') -Force

# ---------------------------------------------------------------- release
Say 'exporting cPanel release...'
if (Test-Path $releaseDir) { Remove-Item -Recurse -Force $releaseDir }
New-Item -ItemType Directory -Force -Path $releaseDir | Out-Null
Copy-Item $appStage (Join-Path $releaseDir 'app') -Recurse -Force
Copy-Item (Join-Path $stage 'infoshop.sql') (Join-Path $releaseDir 'infoshop.sql') -Force
Copy-Item (Join-Path $root 'launcher.env') (Join-Path $releaseDir '.env.example') -Force

# ---------------------------------------------------------------- zip
if (-not $SkipZip) {
    $zip = Join-Path $OutputDir 'infoshop-pos.zip'
    if (Test-Path $zip) { Remove-Item -Force $zip }
    Say 'zipping bundle...'
    Compress-Archive -Path (Join-Path $bundle '*') -DestinationPath $zip -CompressionLevel Optimal
    Say ("zip: {0} ({1:N0} MB)" -f $zip, ((Get-Item $zip).Length / 1MB))
}

Say 'done'
Say ("bundle: {0}" -f $bundle)
Say ("release: {0}" -f $releaseDir)
