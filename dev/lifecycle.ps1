# Reefwatch end-to-end life cycle (PowerShell 7+): start, onboard, ingest, rule lifecycle with four-eyes, alerts,
# screening, graph scan, case management, closure approval, evidence, export, audit, restart.
# Run from the repository root:  pwsh -File .\lifecycle.ps1
param([string]$Bin = $(if ($IsWindows) { '.\target\release\reefwatch.exe' } else { './target/release/reefwatch' }),
      [string]$Ui = 'dist_ui', [string]$Addr = '127.0.0.1:8080', [string]$Dir = (Join-Path ([IO.Path]::GetTempPath()) ("reef-" + [guid]::NewGuid().ToString('N').Substring(0,8))))
$ErrorActionPreference = 'Stop'
$B = "http://$Addr/api"
$env:AIOS_AUDIT_KEY = '0123456789abcdef0123456789abcdef-demo-key'
$T = @{ alice = 'alice-analyst-token-0123456789'; omar = 'omar-officer-token-0123456789'; rosa = 'rosa-officer-token-0123456789'; ines = 'ines-admin-token-0123456789' }
$env:REEF_TOKENS = "$($T.alice)=alice:analyst;$($T.omar)=omar:officer;$($T.rosa)=rosa:officer;$($T.ines)=ines:admin"
$Now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds(); $Fail = 0; $script:Server = $null
New-Item -ItemType Directory -Force -Path $Dir | Out-Null

function Step($t) { Write-Host "`n== $t" }
function Api([string]$Method, [string]$Path, [string]$Who, $Body = $null, [string]$Type = 'application/json') {
    $h = @{ Authorization = "Bearer $($T[$Who])" }
    $p = @{ Uri = "$B$Path"; Method = $Method; Headers = $h; SkipHttpErrorCheck = $true }
    if ($null -ne $Body) { $p.Body = $(if ($Body -is [string]) { $Body } else { $Body | ConvertTo-Json -Depth 10 -Compress }); $p.ContentType = $Type }
    $r = Invoke-WebRequest @p
    $script:Code = [int]$r.StatusCode; $script:Raw = [string]$r.Content
    $script:Json = try { $r.Content | ConvertFrom-Json -Depth 20 } catch { $null }
}
function Expect([string]$Pattern, [string]$Label) {
    if ("$script:Code" -match "^($Pattern)$") { Write-Host "ok   [$script:Code] $Label" }
    else { Write-Host "FAIL [$script:Code] ${Label}: $($script:Raw.Substring(0, [Math]::Min(300, $script:Raw.Length)))"; $script:Fail++ }
}
function Start-Reef {
    $script:Server = Start-Process -FilePath $Bin -ArgumentList @('--dir', $Dir, '--addr', $Addr, '--ui-dir', $Ui) -PassThru -RedirectStandardOutput "$Dir.out.log" -RedirectStandardError "$Dir.err.log"
    for ($i = 0; $i -lt 50; $i++) { try { Invoke-WebRequest "$B/whoami" -Headers @{ Authorization = "Bearer $($T.alice)" } -SkipHttpErrorCheck | Out-Null; return } catch { Start-Sleep -Milliseconds 200 } }
    throw 'server did not start'
}
function Stop-Reef { if ($script:Server -and -not $script:Server.HasExited) { Stop-Process -Id $script:Server.Id; $script:Server.WaitForExit() } }

try {
Step '1. Start the service (production style: bearer tokens, audit key)'
Start-Reef; Write-Host "listening on $Addr, data in $Dir"
$r = Invoke-WebRequest "http://$Addr/" -SkipHttpErrorCheck; Write-Host "front end index: HTTP $([int]$r.StatusCode)"
$r = Invoke-WebRequest "http://$Addr/reef_ui_bg.wasm" -SkipHttpErrorCheck; Write-Host "front end wasm: HTTP $([int]$r.StatusCode) $($r.Headers['Content-Type'])"
Api GET '/whoami' alice; Expect 200 'whoami (analyst)'; Write-Host $Raw
$T.bad = 'bad-token'; Api GET '/whoami' bad; Expect 401 'bad token is refused'

Step '2. Onboard customers (admin only; analyst is refused)'
$cust = @{ id = 'C-100'; name = 'Ada Quillfeather'; country = 'BZ'; kind = 'individual'; risk_tier = 'low'; pep = $false; opened_ts = 1700000000; attributes = @{ segment = 'retail' } }
Api POST '/customers' alice $cust; Expect 403 'analyst cannot create customers'
foreach ($i in 200, 300, 400) { Api POST '/customers' ines @{ id = "C-$i"; name = "Customer $i"; country = 'BZ'; kind = 'individual'; risk_tier = 'low'; pep = $false; opened_ts = 1700000000 } }; Expect 200 'customers created'
Api POST '/customers' ines $cust; Expect 200 'customer with attributes'

Step '3. Load a sanctions watchlist and screen names'
Api POST '/watchlist' ines @{ csv = "name,aliases,list,country`nViktor Quillfeather,V. Quillfeather|Victor Quilfeather,DEMO-SANCTIONS,XX`nNorthreach Holdings Ltd,,DEMO-SANCTIONS,XX`n" }; Expect 200 'watchlist loaded'; Write-Host $Raw
Api POST '/screen' alice @{ name = 'Quillfeather Viktor' }; Expect 200 'screen reordered name'; Write-Host "top hit: $($Json[0].matched) score $($Json[0].score)"
Api POST '/screen' alice @{ name = 'Maria Garcia' }; Expect 200 'screen innocent name'; Write-Host "hits: $($Json.Count)"

Step '4. Baseline history (normal activity)'
$base = foreach ($d in 20..1) { foreach ($c in 'C-100', 'C-200', 'C-300', 'C-400') { @{ id = "B-$c-$d"; ts = $Now - $d * 86400; account = $c; counterparty = 'grocery'; counterparty_country = 'BZ'; amount_minor = 4500; currency = 'USD'; direction = 'out'; channel = 'card' } } }
Api POST '/txns' alice (ConvertTo-Json -InputObject @($base) -Depth 6 -Compress); Expect 200 '80 baseline transactions ingested'

Step '5. Rule lifecycle: draft -> back-test -> shadow -> publish (four-eyes)'
$rule = @{ id = 'demo.risky_device'; name = 'High device risk with repeated login failures'; description = 'Device risk >= 0.8 and 3+ failed logins'; version = 0; severity = 'high'; score = 70; typology = 'device'; mode = 'draft'
  expr = @{ op = 'all'; of = @(@{ op = 'attr'; key = 'device.risk'; cmp = 'ge'; value = 0.8 }, @{ op = 'attr'; key = 'login_failures'; cmp = 'ge'; value = 3 }) } }
Api PUT '/rules' alice $rule; Expect 403 'analyst cannot edit rules'
Api PUT '/rules' omar $rule; Expect 200 'draft saved by officer omar'
Api PUT '/rules' omar @{ id = 'demo.bad'; name = 'bad'; description = ''; version = 0; severity = 'high'; score = 70; typology = 'x'; mode = 'draft'; expr = @{ op = 'attr'; key = 'bad key!'; cmp = 'ge'; value = 1 } }; Expect 400 'invalid attribute name is rejected'
Api POST '/rules/demo.risky_device/backtest' omar; Expect 200 'back-test'; Write-Host "replayed $($Json.txns_replayed) transactions, $($Json.alerts) alerts"
Api POST '/rules/demo.risky_device/shadow' omar; Expect 200 'deployed in shadow mode'
Api POST '/rules/demo.risky_device/publish' omar; Expect 202 'publish requested'; $ap = $Json.id; Write-Host "approval #$ap needs $($Json.needed) approvers"
Api POST "/approvals/$ap/decide" omar @{ approve = $true; note = 'self' }; Expect 403 'author cannot approve own rule'
Api POST "/approvals/$ap/decide" rosa @{ approve = $true; note = 'reviewed expression and back-test' }; Expect 200 'first approval (rosa)'
Api POST "/approvals/$ap/decide" ines @{ approve = $true; note = 'agree' }; Expect 200 'second approval (ines)'
Api GET '/rules' alice; Expect 200 'rules'; Write-Host ("live rules: " + (($Json | Where-Object { $_.active -and $_.active.id -like 'demo.*' } | ForEach-Object { "$($_.active.id) v$($_.active.version)" }) -join ', '))

Step '6. Live traffic: normal, risky device, a payment loop'
$live = @(
  @{ id = 'L-1'; ts = $Now - 600; account = 'C-100'; counterparty = 'grocery'; counterparty_country = 'BZ'; amount_minor = 5200; currency = 'USD'; direction = 'out'; channel = 'card' },
  @{ id = 'L-2'; ts = $Now - 500; account = 'C-100'; counterparty = 'crypto-exch'; counterparty_country = 'BZ'; amount_minor = 9900; currency = 'USD'; direction = 'out'; channel = 'wire'; attributes = @{ device = @{ risk = 0.93 }; login_failures = 5 } },
  @{ id = 'L-3'; ts = $Now - 400; account = 'C-200'; counterparty = 'C-300'; counterparty_country = 'BZ'; amount_minor = 1500000; currency = 'USD'; direction = 'out'; channel = 'wire' },
  @{ id = 'L-4'; ts = $Now - 300; account = 'C-300'; counterparty = 'C-400'; counterparty_country = 'BZ'; amount_minor = 1480000; currency = 'USD'; direction = 'out'; channel = 'wire' },
  @{ id = 'L-5'; ts = $Now - 200; account = 'C-400'; counterparty = 'C-200'; counterparty_country = 'BZ'; amount_minor = 1470000; currency = 'USD'; direction = 'out'; channel = 'wire' })
Api POST '/txns' alice (ConvertTo-Json -InputObject $live -Depth 8 -Compress); Expect 200 'live transactions'
$Json | ForEach-Object { Write-Host "  $($_.txn_id) $($_.action) $($_.risk_score) [$((@($_.alerts) | ForEach-Object { $_.rule_id }) -join ',')]" }
Api POST '/txns' alice (ConvertTo-Json -InputObject $live[0] -Depth 8 -Compress); Expect '4..' 'duplicate transaction id is refused'
Api GET '/alerts' alice; Expect 200 'alert queue'; $alerts = @($Json); $alerts | ForEach-Object { Write-Host "  alert $($_.id) $($_.status) $($_.severity) $($_.rule_id) $($_.account)" }
$alertId = ($alerts | Where-Object { $_.rule_id -eq 'demo.risky_device' } | Select-Object -First 1).id

Step '7. Graph scan (officer)'
Api POST '/scan' alice; Expect 403 'analyst cannot scan'
Api POST '/scan' omar; Expect 200 'relationship scan'; Write-Host $Raw

Step '8. Case management'
Api POST '/cases' alice @{ alert_ids = @($alertId) }; Expect '20.' 'case opened from alert'; $case = $Json.id; Write-Host "  case $case $($Json.status) priority $($Json.priority) assignee $($Json.assignee)"
Api GET '/cases/queue' alice; Expect 200 'queue with server clock'
Api POST "/cases/$case/assign" alice @{ assignee = 'alice' }; Expect 200 'analyst takes the case'
Api POST "/cases/$case/assign" rosa @{ assignee = 'omar' }; Expect 200 'officer hands it to omar'
Api POST "/cases/$case/assign" alice @{ assignee = 'alice' }; Expect 403 'analyst cannot take it back'
Api POST "/cases/$case/assign" omar @{ assignee = 'alice' }; Expect 200 'officer returns it to alice'
Api POST "/cases/$case/priority" alice @{ priority = 'critical' }; Expect 403 'analyst cannot change priority'
Api POST "/cases/$case/priority" omar @{ priority = 'critical'; due_in_days = 2 }; Expect 200 'officer raises priority'
Api POST "/cases/$case/investigate" alice; Expect 200 'investigation started'
Api POST "/cases/$case/note" alice @{ text = 'Customer has no prior device change; called to confirm.' }; Expect 200 'note'
Api POST "/cases/$case/evidence?name=login-log.txt&type=text/plain" alice 'failed logins from new device 203.0.113.9' 'text/plain'; Expect 201 'evidence attached'
Api GET "/cases/$case/evidence/0" alice; Expect 200 'evidence downloads and verifies'; Write-Host "  content: $Raw"
Api GET "/cases/$case/alerts" alice; Expect 200 'linked alerts'
Api POST "/cases/$case/report" alice @{ text = 'Device takeover suspected; funds moved to crypto exchange within minutes.' }; Expect 200 'report draft saved'
Api POST "/cases/$case/close" alice @{ disposition = 'sar_recommended'; rationale = 'Device takeover pattern with rapid transfer to an exchange' }; Expect '20.' 'closure requested'; $cap = $Json.id
Api POST "/approvals/$cap/decide" alice @{ approve = $true; note = 'self' }; Expect 403 'requester cannot approve own closure'
Api POST "/approvals/$cap/decide" omar @{ approve = $true; note = 'evidence supports' }; Expect 200 'closure approval 1'
Api POST "/approvals/$cap/decide" ines @{ approve = $true; note = 'agreed' }; Expect 200 'closure approval 2'
Api GET "/cases/$case" alice; Expect 200 'case after closure'; Write-Host "  status $($Json.status) disposition $($Json.disposition)"; $Json.activity | ForEach-Object { Write-Host "   - $($_.author): $($_.text)" }
Api POST "/cases/$case/export" omar; Expect '20.' 'case exported'; Write-Host "  $Raw"

Step '9. Dismissals, archive, calibration, overview, audit'
Api GET '/alerts?status=open' alice; $open = @($Json)
$high = $open | Where-Object { $_.severity -eq 'high' } | Select-Object -First 1
if ($high) { Api POST "/alerts/$($high.id)/dismiss" alice @{ reason = 'Reviewed: consistent with the customer profile and history' }; Expect 403 'high-severity alerts cannot be dismissed directly (a case is required)' }
$other = $open | Where-Object { $_.severity -ne 'high' } | Select-Object -First 1
if ($other) { Api POST "/alerts/$($other.id)/dismiss" alice @{ reason = 'Reviewed: consistent with the customer profile and history' }; Expect 200 'lower-severity alert dismissed with a reason' }
Api POST '/audit/archive' ines; Expect '20.' 'audit log archived to object storage'
Api GET '/archive' ines; Expect 200 'archive listing'
Api GET '/calibration' omar; Expect 200 'calibration advice (advisory)'
Api GET '/overview' alice; Expect 200 'overview'; Write-Host "  txns $($Json.txns), open alerts $($Json.open_alerts), live rules $($Json.live_rules)"
Api GET '/audit/verify' alice; Expect 200 'audit chain verified'; Write-Host $Raw

Step '10. Restart and confirm everything persisted'
Stop-Reef; Start-Reef
Api GET "/cases/$case" alice; Expect 200 'case survived restart'; Write-Host "  status $($Json.status) assignee $($Json.assignee) priority $($Json.priority)"
Api GET '/rules' alice; Expect 200 'rules survived restart'; Write-Host ("  live rules: " + (($Json | Where-Object { $_.active -and $_.active.id -like 'demo.*' } | ForEach-Object { $_.active.id }) -join ', '))
Api GET '/audit/verify' alice; Expect 200 'audit chain still verifies'; Write-Host $Raw
Api POST '/screen' alice @{ name = 'Victor Quilfeather' }; Expect 200 'watchlist survived restart'; Write-Host "  hits: $(@($Json).Count)"
}
finally { Stop-Reef }
Write-Host "`n== done: $Fail failed checks"
exit $(if ($Fail -eq 0) { 0 } else { 1 })
