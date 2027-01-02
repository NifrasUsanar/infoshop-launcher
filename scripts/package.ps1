<#
.SYNOPSIS
    Builds the InfoShop POS portable bundle (and the cPanel-ready release).

.DESCRIPTION
    1. Checks no launcher is running and ensures the portable PHP + MariaDB runtimes are staged.
    2. Runs the Laravel test suite.
    3. Builds the Laravel frontend assets (Vite).
    4. Builds the Rust launcher from current source.
    5. Copies the publishable application into dist/stage/app.
    6. Creates a MariaDB data directory, migrates + seeds it.
    7. Assembles dist/infoshop-pos/, verifies the build manifest/assets/launcher hashes.
    8. Writes version metadata and optionally zips the bundle.
    9. Exports dist/infoshop-release/ (the same app, ready for cPanel).

.EXAMPLE
    pwsh -File scripts/package.ps1 -SkipZip
#>
[CmdletBinding()]
param(
    [string]$AppSource = '',
    [string]$OutputDir = '',
    [string]$Version = '',
    [switch]$SkipTests,
    [switch]$SkipAssets,
    [switch]$SkipLauncherBuild,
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
        $textOutput = $output | ForEach-Object { $_.ToString() }
        $textOutput | ForEach-Object { Write-Host $_ }
        return $textOutput
    } finally {
        $ErrorActionPreference = $previous
    }
}

function Assert-BundleIntegrity([string]$bundleRoot, [string]$expectedExe, [string]$sourceApp, $buildInfo) {
    $appRoot = Join-Path $bundleRoot 'app'

    foreach ($required in @(
        'artisan',
        'vendor\autoload.php',
        'public\index.php',
        'public\build\manifest.json',
        'router.php',
        'version.json'
    )) {
        $path = Join-Path $appRoot $required
        if (-not (Test-Path $path)) {
            throw "bundle is missing required file: app\$required"
        }
    }

    foreach ($forbidden in @(
        'node_modules',
        'tests',
        'public\hot',
        'database\database.sqlite',
        'public\storage'
    )) {
        $path = Join-Path $appRoot $forbidden
        if (Test-Path $path) {
            throw "bundle contains development/runtime path that must not ship: app\$forbidden"
        }
    }

    $sourceManifest = Join-Path $sourceApp 'public\build\manifest.json'
    $bundleManifest = Join-Path $appRoot 'public\build\manifest.json'

    if (-not (Test-Path $sourceManifest)) {
        throw "source build manifest is missing: $sourceManifest (run npm run build)"
    }

    if ((Get-FileHash $sourceManifest).Hash -ne (Get-FileHash $bundleManifest).Hash) {
        throw 'the built frontend manifest in the bundle does not match the source build'
    }

    $manifest = Get-Content $bundleManifest -Raw | ConvertFrom-Json
    $buildDir = Join-Path $appRoot 'public\build'

    foreach ($property in $manifest.PSObject.Properties) {
        $entry = $property.Value
        if ($null -eq $entry) { continue }

        $files = @()
        if ($entry.file) { $files += [string]$entry.file }
        foreach ($item in @($entry.css)) { if ($item) { $files += [string]$item } }
        foreach ($item in @($entry.assets)) { if ($item) { $files += [string]$item } }

        foreach ($relative in $files) {
            $asset = Join-Path $buildDir $relative
            if (-not (Test-Path $asset)) {
                throw "built frontend asset referenced by the manifest is missing: public/build/$relative"
            }
        }
    }

    $exeInBundle = Join-Path $bundleRoot 'infoshop-pos.exe'
    if (-not (Test-Path $exeInBundle)) {
        throw 'bundle is missing infoshop-pos.exe'
    }

    if ((Get-FileHash $exeInBundle).Hash -ne (Get-FileHash $expectedExe).Hash) {
        throw 'the launcher binary in the bundle does not match target\release\infoshop-launcher.exe'
    }

    $bundleVersion = Get-Content (Join-Path $appRoot 'version.json') -Raw | ConvertFrom-Json
    if ($bundleVersion.app_version -ne $buildInfo.app_version) {
        throw 'bundle app version metadata does not match the build version'
    }
    if ($bundleVersion.sync_protocol -ne $buildInfo.sync_protocol) {
        throw 'bundle sync protocol metadata does not match the build version'
    }
    $rootManifestPath = Join-Path $bundleRoot 'version.json'
    if (-not (Test-Path $rootManifestPath)) {
        throw 'bundle root is missing version.json'
    }
    $rootManifest = Get-Content $rootManifestPath -Raw | ConvertFrom-Json
    if ($rootManifest.version -ne $buildInfo.app_version) {
        throw 'bundle root manifest version does not match the build version'
    }
    if ($rootManifest.launcher.version -ne $buildInfo.launcher_version) {
        throw 'bundle root manifest launcher version does not match the build version'
    }
    if ($rootManifest.sync_protocol -ne $buildInfo.sync_protocol) {
        throw 'bundle root manifest sync protocol does not match the build version'
    }

    Say 'bundle integrity verified (manifest, assets, launcher hash, version metadata)'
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

# ---------------------------------------------------------------- version
$appVersion = $Version
if (-not $appVersion) {
    $versionFile = Join-Path $AppSource 'config\version.php'
    $match = Select-String -Path $versionFile -Pattern "'version'\s*=>\s*'([^']+)'" | Select-Object -First 1
    if (-not $match) { throw 'could not read app version from config/version.php' }
    $appVersion = $match.Matches[0].Groups[1].Value
}

$syncProtocol = '1.0.0'
$versionFile = Join-Path $AppSource 'config\version.php'
$syncMatch = Select-String -Path $versionFile -Pattern "'sync_protocol'\s*=>\s*'([^']+)'" | Select-Object -First 1
if ($syncMatch) { $syncProtocol = $syncMatch.Matches[0].Groups[1].Value }

$launcherVersion = '0.0.0'
$cargoToml = Join-Path $root 'Cargo.toml'
$cargoVersionMatch = Get-Content $cargoToml | Select-String -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
if ($cargoVersionMatch) { $launcherVersion = $cargoVersionMatch.Matches[0].Groups[1].Value }

$gitCommit = 'unknown'
try {
    $gitOutput = & git -C $repoRoot rev-parse --short HEAD 2>$null
    if ($LASTEXITCODE -eq 0 -and $gitOutput) {
        $gitCommit = ($gitOutput | Select-Object -First 1).Trim()
    }
} catch { }

$builtAt = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
$buildInfo = [ordered]@{
    app_version      = $appVersion
    launcher_version = $launcherVersion
    sync_protocol    = $syncProtocol
    git_commit       = $gitCommit
    built_at         = $builtAt
}

Say ("building InfoShop {0}, launcher {1}, sync protocol {2}" -f $appVersion, $launcherVersion, $syncProtocol)

# ---------------------------------------------------------------- tests
if (-not $SkipTests) {
    Say 'running Laravel tests...'
    Push-Location $AppSource
    try {
        Invoke-Tool { & $phpExe artisan test }
        if ($LASTEXITCODE -ne 0) { throw 'Laravel tests failed' }
    } finally { Pop-Location }
}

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

$robocopyExit = 1
for ($attempt = 1; $attempt -le 2; $attempt++) {
    & robocopy @robocopyArgs | Out-Null
    $robocopyExit = $LASTEXITCODE
    if ($robocopyExit -lt 8) { break }
    Start-Sleep -Milliseconds 500
}
if ($robocopyExit -ge 8) { throw "robocopy failed with code $robocopyExit" }

# Prune development and orphaned packages from the staged application. The
# source checkout's vendor/ may contain dev tools and packages that are no
# longer in composer.lock (for example a large unused nativephp/desktop
# install with Electron binaries); none of that should ship to a client.
Say 'pruning development dependencies from staged app...'
$composerPhar = $null
$composerCandidates = @(
    'C:\composer\composer.phar',
    (Join-Path $env:ProgramData 'ComposerSetup\bin\composer.phar'),
    (Join-Path $env:APPDATA 'Composer\vendor\bin\composer.phar')
)
foreach ($candidate in $composerCandidates) {
    if ($candidate -and (Test-Path $candidate)) { $composerPhar = $candidate; break }
}
if (-not $composerPhar) {
    throw 'composer.phar was not found - install Composer before packaging'
}
# The bundled PHP intentionally has no sodium extension (not needed by the
# launcher runtime); skip that platform check only while pruning at build time.
Invoke-Tool { & $phpExe $composerPhar install --no-dev --optimize-autoloader --no-interaction --ignore-platform-req=ext-sodium --working-dir="$appStage" }
if ($LASTEXITCODE -ne 0) { throw 'composer install --no-dev failed in the staged app' }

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

# Build metadata travels with the application and the bundle.
$buildInfo | ConvertTo-Json | Set-Content -Path (Join-Path $appStage 'version.json') -Encoding UTF8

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

# Launcher binary: always build it from current source unless explicitly
# skipped. Reusing an old target\release exe was how the bundle drifted from
# the source in the past.
$exe = Join-Path $root 'target\release\infoshop-launcher.exe'
if (-not $SkipLauncherBuild) {
    Say 'building launcher binary (cargo build --release)...'
    $cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (-not (Test-Path $cargo)) {
        $cargoCommand = Get-Command cargo -ErrorAction SilentlyContinue
        if ($cargoCommand) { $cargo = $cargoCommand.Source }
    }
    if (-not (Test-Path $cargo)) {
        throw 'cargo was not found - install Rust or use -SkipLauncherBuild with an existing release binary'
    }

    Push-Location $root
    try {
        Invoke-Tool { & $cargo build --release }
        if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
    } finally { Pop-Location }
}

if (-not (Test-Path $exe)) {
    throw 'target\release\infoshop-launcher.exe is missing; run without -SkipLauncherBuild'
}

$tag = "v$appVersion"
$releaseBase = "https://github.com/NifrasUsanar/InfoShop/releases/download/$tag"
$rootManifest = [ordered]@{
    version          = $appVersion
    tag              = $tag
    released_at      = $builtAt
    min_php          = '8.2'
    sync_protocol    = $syncProtocol
    changelog        = ''
    app_version      = $appVersion
    launcher_version = $launcherVersion
    git_commit       = $gitCommit
    built_at         = $builtAt
    app = [ordered]@{
        version = $appVersion
        url     = "$releaseBase/infoshop-app-$appVersion.zip"
        sha256  = ''
        size    = 0
    }
    launcher = [ordered]@{
        version = $launcherVersion
        url     = "$releaseBase/infoshop-pos-$launcherVersion.zip"
        sha256  = ''
        size    = 0
    }
}

function Write-RootManifest([string]$bundlePath, [string]$releasePath) {
    $json = $rootManifest | ConvertTo-Json -Depth 6
    Set-Content -Path (Join-Path $bundlePath 'version.json') -Value $json -Encoding UTF8
    if ($releasePath -and (Test-Path $releasePath)) {
        Set-Content -Path (Join-Path $releasePath 'version.json') -Value $json -Encoding UTF8
    }
}

Copy-Item $exe (Join-Path $bundle 'infoshop-pos.exe') -Force
Write-RootManifest -bundlePath $bundle -releasePath ''

Assert-BundleIntegrity -bundleRoot $bundle -expectedExe $exe -sourceApp $AppSource -buildInfo $buildInfo

# ---------------------------------------------------------------- release
Say 'exporting cPanel release...'
if (Test-Path $releaseDir) { Remove-Item -Recurse -Force $releaseDir }
New-Item -ItemType Directory -Force -Path $releaseDir | Out-Null
Copy-Item $appStage (Join-Path $releaseDir 'app') -Recurse -Force
Copy-Item (Join-Path $stage 'infoshop.sql') (Join-Path $releaseDir 'infoshop.sql') -Force
Copy-Item (Join-Path $root 'launcher.env') (Join-Path $releaseDir '.env.example') -Force
Write-RootManifest -bundlePath $bundle -releasePath $releaseDir

# ---------------------------------------------------------------- zip
if (-not $SkipZip) {
    $zip = Join-Path $OutputDir "infoshop-pos-$launcherVersion.zip"
    if (Test-Path $zip) { Remove-Item -Force $zip }
    Say 'zipping bundle...'
    Compress-Archive -Path (Join-Path $bundle '*') -DestinationPath $zip -CompressionLevel Optimal
    $zipInfo = Get-Item $zip
    $zipHash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    $rootManifest.launcher.sha256 = $zipHash
    $rootManifest.launcher.size = [int64]$zipInfo.Length
    $manifestJson = $rootManifest | ConvertTo-Json -Depth 6
    Set-Content -Path (Join-Path $releaseDir 'version.json') -Value $manifestJson -Encoding UTF8
    # The release manifest for GitHub Releases sits next to the zip, not
    # inside it, so its hash matches the uploaded launcher asset.
    Set-Content -Path (Join-Path $OutputDir 'version.json') -Value $manifestJson -Encoding UTF8
    Say ("zip: {0} ({1:N0} MB)" -f $zip, ($zipInfo.Length / 1MB))
}

Say 'done'
Say ("version: app {0}, launcher {1}, sync protocol {2}" -f $appVersion, $launcherVersion, $syncProtocol)
Say ("bundle: {0}" -f $bundle)
Say ("release: {0}" -f $releaseDir)
