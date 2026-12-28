# Proves that a counter can claim an existing counter of the master.
#
# 1. the master's counters are listed for the account of the shop
# 2. a counter that claims "Counter 1" lands on the register Counter 1 already had
# 3. a counter that claims nothing gets a register of its own

$base = $args[0]
if (-not $base) { $base = 'http://127.0.0.1:8080' }

$email = 'admin@demo.com'
$password = 'admin123'

function Call($path, $body) {
    $json = $body | ConvertTo-Json -Compress
    return Invoke-RestMethod -Uri "$base$path" -Method Post -Body $json -ContentType 'application/json'
}

Write-Host "== the counters of the shop =="
$list = Call '/api/clients/tills' @{ email = $email; password = $password }
$list.tills | Format-Table client_id, label, register_no, status, has_token | Out-String | Write-Host

if (-not $list.tills -or $list.tills.Count -eq 0) {
    Write-Host 'the shop has no counters yet - registering one'
    $created = Call '/api/clients/register' @{ name = 'Counter 1'; email = $email; password = $password }
    $list = Call '/api/clients/tills' @{ email = $email; password = $password }
    $list.tills | Format-Table client_id, label, register_no, status, has_token | Out-String | Write-Host
}

$counter = $list.tills | Where-Object { $_.label -eq 'Counter 1' } | Select-Object -First 1
if (-not $counter) { throw 'Counter 1 is not there' }

Write-Host "== a counter claims Counter 1 (register $($counter.register_no)) =="
$claimed = Call '/api/clients/register' @{
    name      = 'Counter 1'
    email     = $email
    password  = $password
    client_id = $counter.client_id
}
Write-Host ("claimed: client {0}, register {1}, store {2}" -f $claimed.client_id, $claimed.register_no, $claimed.store_id)

if ($claimed.register_no -ne $counter.register_no) {
    throw "the claimed counter landed on register $($claimed.register_no) instead of $($counter.register_no)"
}
if ($claimed.client_id -ne $counter.client_id) {
    throw 'the claimed counter got another id'
}

Write-Host '== a counter that claims nothing gets a register of its own =='
$fresh = Call '/api/clients/register' @{ name = 'Counter 2'; email = $email; password = $password }
Write-Host ("fresh: client {0}, register {1}" -f $fresh.client_id, $fresh.register_no)

if ($fresh.register_no -eq $counter.register_no) {
    throw 'the new counter shares the register of the claimed one'
}

Write-Host ''
Write-Host 'OK - a counter can claim an existing counter and keeps its register'
