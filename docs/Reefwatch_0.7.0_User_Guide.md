# Reefwatch 0.7.0 — User Guide and End-to-End Life Cycle

Reefwatch watches payments for suspicious behaviour, raises alerts, and runs the case work that follows: review, assignment, evidence, a second person's approval, export and audit. This guide gives the exact commands for **Linux (bash)** and **Windows (PowerShell 7)**, walks through a full life cycle, and says what was and was not verified.

Every command below was run against the real server. The two ready-made scripts (`dev/lifecycle.sh`, `dev/lifecycle.ps1`) run all ten steps and finished with **0 failed checks**. The PowerShell script was run with PowerShell 7.7 on Linux; it has not been run on Windows itself.

---

**New in 0.7.0:** the watch desk page (section 13), a sign-in throttle (section 14) and a fix for the full console not starting in a browser (section 15). Sections 1–12 are carried over from the 0.6.0 guide; where they print version 0.6.0, expect 0.7.0.

## 1. What you need

| | Linux | Windows |
|---|---|---|
| Shell | bash, `curl`, `python3` (only the scripts use it for JSON) | **PowerShell 7+** (`pwsh`). Windows PowerShell 5.1 will not work: the scripts use PowerShell 7 features |
| Rust | `rustup` stable (1.91 used) | the same, plus the Visual Studio C++ Build Tools |
| Front end | `rustup target add wasm32-unknown-unknown` and `cargo install wasm-bindgen-cli --version 0.2.130 --locked` | same two commands |
| Optional | Node 20+ for the headless UI check | same |

The `wasm-bindgen-cli` version must match `Cargo.lock`; the build script tells you the exact version if it differs.

## 2. Build

**Linux**
```bash
tar xzf reefwatch_v0_6_0.tar.gz && cd reefwatch_v0.6.0
cargo build --release -p reef-engine --bin reefwatch      # the server
./dev/build-ui.sh                                         # the Yew + Stylist front end -> ./dist_ui
```

**PowerShell**
```powershell
tar xzf reefwatch_v0_6_0.tar.gz; Set-Location reefwatch_v0.6.0
cargo build --release -p reef-engine --bin reefwatch
.\dev\build-ui.ps1
```

A prebuilt `dist_ui` is included in the archive, so you can skip the second command to try things out. Add `--features "postgres kafka rustfs"` to the first command only if you want those optional back ends (section 9).

## 3. Start the server

Pick one. Both serve the web console and the API on `http://127.0.0.1:8080`.

### 3a. Quick try-out (development mode, synthetic data)
Development mode binds to the loopback address only and trusts identity headers, so use it on your own machine only.

```bash
./target/release/reefwatch --dev --seed-demo --dir ./data --ui-dir dist_ui
```
```powershell
.\target\release\reefwatch.exe --dev --seed-demo --dir .\data --ui-dir dist_ui
```
Open <http://127.0.0.1:8080> and choose a role button (Dana, analyst; Omar, compliance officer; Ines, administrator).

### 3b. Real use (bearer tokens and an audit key)
Tokens must be at least 24 characters; the audit key at least 32 bytes. Generate your own and keep them secret. The values in this guide are examples.

```bash
export AIOS_AUDIT_KEY=$(openssl rand -hex 32)
export REEF_TOKENS="$(openssl rand -hex 24)=alice:analyst;$(openssl rand -hex 24)=omar:officer;$(openssl rand -hex 24)=rosa:officer;$(openssl rand -hex 24)=ines:admin"
echo "$REEF_TOKENS"                                       # note your tokens; they are not stored anywhere else
./target/release/reefwatch --dir ./data --addr 127.0.0.1:8080 --ui-dir dist_ui
```
```powershell
function New-Secret($n) { [Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes($n)).ToLower() }
$env:AIOS_AUDIT_KEY = New-Secret 32
$env:REEF_TOKENS = "$(New-Secret 24)=alice:analyst;$(New-Secret 24)=omar:officer;$(New-Secret 24)=rosa:officer;$(New-Secret 24)=ines:admin"
$env:REEF_TOKENS                                           # note your tokens
.\target\release\reefwatch.exe --dir .\data --addr 127.0.0.1:8080 --ui-dir dist_ui
```
**Keep the audit key.** The tamper-evident audit chain is signed with it; if you lose or change it the log can no longer be verified.

Flags worth knowing (`reefwatch --help` lists all): `--dir` data folder (required), `--addr` listen address, `--ui-dir` the built front end, `--read-only` a read-only replica instance.

## 4. Roles

| Role | Can |
|---|---|
| analyst | ingest transactions, screen names, view everything, open and work cases, take an unassigned case or release their own, dismiss lower-severity alerts with a reason |
| officer | everything an analyst can, plus write and back-test rules, request publication, run graph scans, hand cases to others, change priority and deadlines |
| admin | everything, plus create customers, load watchlists, archive the audit log |

**Four-eyes rule.** Publishing a rule and closing a case need approvals from people other than the requester (two for rules and for suspicious-activity-report closures). The server enforces this; asking to approve your own request is refused.

## 5. The web console

Sign in (token, or role button in development mode). The sections:

* **Tide** — transaction flow and alert peaks over time.
* **Alerts** — the queue, with the evidence behind each alert; open a case or dismiss with a reason.
* **Cases** — the work queue.
  * Summary strip: active, overdue, unassigned, mine, waiting for approval.
  * Filters: status, priority, *Mine*, *Unassigned*, free-text search (name, account, case number, owner). Cases are ordered overdue first, then priority, then deadline.
  * Case view: timeline (system activity and notes together), linked alerts with evidence, relationship graph, owner and priority controls, report draft, and the closure request.
  * A case starts with the priority of its most severe alert and a standard deadline (Critical 1 day, High 3, Medium 7, Low 14).
* **Rules** — drafts, back-test results, shadow mode, publication requests.
* **Screening** — check a name against the loaded watchlists.
* **Governance** — pending approvals, with the people who may decide them, and the audit verification.

## 6. The life cycle, step by step

Run the server as in 3b first. The commands use four tokens; set them once.

**Linux**
```bash
B=http://127.0.0.1:8080/api
ALICE=<analyst token>; OMAR=<officer token>; ROSA=<second officer token>; INES=<admin token>
api() { curl -sS -w '\n[HTTP %{http_code}]\n' -X "$1" "$B$2" -H "Authorization: Bearer $3" -H 'Content-Type: application/json' ${4:+-d "$4"}; }
NOW=$(date +%s)
```
**PowerShell**
```powershell
$B = 'http://127.0.0.1:8080/api'
$T = @{ alice = '<analyst token>'; omar = '<officer token>'; rosa = '<second officer token>'; ines = '<admin token>' }
function Api($Method, $Path, $Who, $Body = $null) {
  $p = @{ Uri = "$B$Path"; Method = $Method; Headers = @{ Authorization = "Bearer $($T[$Who])" }; SkipHttpErrorCheck = $true; StatusCodeVariable = 'code' }
  if ($null -ne $Body) { $p.Body = ($Body | ConvertTo-Json -Depth 10 -Compress); $p.ContentType = 'application/json' }
  $r = Invoke-RestMethod @p; "[HTTP $code]"; $r
}
$Now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
```
(In the PowerShell examples below, bodies are written as hashtables; in the Linux ones as JSON strings.)

### Step 1 — Check the service and the front end
```bash
curl -s -o /dev/null -w 'index %{http_code}\n' http://127.0.0.1:8080/
curl -s -o /dev/null -w 'wasm %{http_code} %{content_type}\n' http://127.0.0.1:8080/reef_ui_bg.wasm
api GET /whoami $ALICE          # {"actor":"alice","role":"analyst"}
api GET /whoami wrong-token     # HTTP 401
```
```powershell
(Invoke-WebRequest http://127.0.0.1:8080/ -SkipHttpErrorCheck).StatusCode
Api GET '/whoami' alice
```

### Step 2 — Onboard customers (admin only)
```bash
api POST /customers $INES '{"id":"C-100","name":"Ada Quillfeather","country":"BZ","kind":"individual","risk_tier":"low","pep":false,"opened_ts":1700000000,"attributes":{"segment":"retail"}}'
for i in 200 300 400; do api POST /customers $INES "{\"id\":\"C-$i\",\"name\":\"Customer $i\",\"country\":\"BZ\",\"kind\":\"individual\",\"risk_tier\":\"low\",\"pep\":false,\"opened_ts\":1700000000}"; done
```
```powershell
Api POST '/customers' ines @{ id='C-100'; name='Ada Quillfeather'; country='BZ'; kind='individual'; risk_tier='low'; pep=$false; opened_ts=1700000000; attributes=@{ segment='retail' } }
foreach ($i in 200,300,400) { Api POST '/customers' ines @{ id="C-$i"; name="Customer $i"; country='BZ'; kind='individual'; risk_tier='low'; pep=$false; opened_ts=1700000000 } }
```
An analyst doing this gets HTTP 403.

### Step 3 — Load a sanctions watchlist and screen names
The watchlist is CSV: `name,aliases,list,country` (aliases separated by `|`).
```bash
api POST /watchlist $INES '{"csv":"name,aliases,list,country\nViktor Quillfeather,V. Quillfeather|Victor Quilfeather,DEMO-SANCTIONS,XX\nNorthreach Holdings Ltd,,DEMO-SANCTIONS,XX\n"}'
api POST /screen $ALICE '{"name":"Quillfeather Viktor"}'     # reordered name: still the top hit, score 1
api POST /screen $ALICE '{"name":"Maria Garcia"}'            # []
```
```powershell
Api POST '/watchlist' ines @{ csv = "name,aliases,list,country`nViktor Quillfeather,V. Quillfeather|Victor Quilfeather,DEMO-SANCTIONS,XX`nNorthreach Holdings Ltd,,DEMO-SANCTIONS,XX`n" }
Api POST '/screen' alice @{ name = 'Quillfeather Viktor' }
Api POST '/screen' alice @{ name = 'Maria Garcia' }
```
Real lists (OFAC, UK, and so on) are loaded the same way from a CSV you produce.

### Step 4 — Ingest history
Amounts are in minor units (cents). `POST /txns` accepts one transaction or an array. A repeated `id` is refused with HTTP 409.
```bash
python3 - "$NOW" > baseline.json <<'PY'
import json,sys
now=int(sys.argv[1]); t=[]
for d in range(20,0,-1):
    for c in ("C-100","C-200","C-300","C-400"):
        t.append(dict(id=f"B-{c}-{d}",ts=now-d*86400,account=c,counterparty="grocery",counterparty_country="BZ",amount_minor=4500,currency="USD",direction="out",channel="card"))
print(json.dumps(t))
PY
api POST /txns $ALICE "$(cat baseline.json)"
```
```powershell
$base = foreach ($d in 20..1) { foreach ($c in 'C-100','C-200','C-300','C-400') { @{ id="B-$c-$d"; ts=$Now-$d*86400; account=$c; counterparty='grocery'; counterparty_country='BZ'; amount_minor=4500; currency='USD'; direction='out'; channel='card' } } }
Api POST '/txns' alice @($base)
```
Transactions and customers can also carry **attributes** (device risk, login failures, sanctions or blockchain scores, anything): see section 7.

### Step 5 — Rule life cycle: draft, back-test, shadow, publish
Officers write rules. This rule combines two attributes.
```bash
RULE='{"id":"demo.risky_device","name":"High device risk with repeated login failures","description":"Device risk >= 0.8 and 3+ failed logins","version":0,"severity":"high","score":70,"typology":"device","mode":"draft","expr":{"op":"all","of":[{"op":"attr","key":"device.risk","cmp":"ge","value":0.8},{"op":"attr","key":"login_failures","cmp":"ge","value":3}]}}'
api PUT  /rules $OMAR "$RULE"                       # 200; an analyst gets 403
api POST /rules/demo.risky_device/backtest $OMAR    # replays recent history through the draft
api POST /rules/demo.risky_device/shadow   $OMAR    # runs silently beside live rules
api POST /rules/demo.risky_device/publish  $OMAR    # 202: returns an approval request {"id": 12, ...}
api POST /approvals/12/decide $OMAR '{"approve":true,"note":"self"}'      # 403: author cannot approve
api POST /approvals/12/decide $ROSA '{"approve":true,"note":"reviewed expression and back-test"}'
api POST /approvals/12/decide $INES '{"approve":true,"note":"agree"}'     # second approval: rule is live
```
```powershell
$rule = @{ id='demo.risky_device'; name='High device risk with repeated login failures'; description='Device risk >= 0.8 and 3+ failed logins'; version=0; severity='high'; score=70; typology='device'; mode='draft'
  expr=@{ op='all'; of=@(@{ op='attr'; key='device.risk'; cmp='ge'; value=0.8 }, @{ op='attr'; key='login_failures'; cmp='ge'; value=3 }) } }
Api PUT '/rules' omar $rule
Api POST '/rules/demo.risky_device/backtest' omar
Api POST '/rules/demo.risky_device/shadow' omar
$ap = (Api POST '/rules/demo.risky_device/publish' omar)[-1].id
Api POST "/approvals/$ap/decide" rosa @{ approve=$true; note='reviewed expression and back-test' }
Api POST "/approvals/$ap/decide" ines @{ approve=$true; note='agree' }
```
Use the `id` returned by the publish call in place of `12`. An invalid rule (for example an attribute name with a space) is refused with HTTP 400.

### Step 6 — Live traffic produces alerts
The second transaction hits the new rule; the last three form a payment loop that returns to its start.
```bash
python3 - "$NOW" > live.json <<'PY'
import json,sys
now=int(sys.argv[1]); t=[]
t.append(dict(id="L-1",ts=now-600,account="C-100",counterparty="grocery",counterparty_country="BZ",amount_minor=5200,currency="USD",direction="out",channel="card"))
t.append(dict(id="L-2",ts=now-500,account="C-100",counterparty="crypto-exch",counterparty_country="BZ",amount_minor=9900,currency="USD",direction="out",channel="wire",attributes={"device":{"risk":0.93},"login_failures":5}))
t.append(dict(id="L-3",ts=now-400,account="C-200",counterparty="C-300",counterparty_country="BZ",amount_minor=1500000,currency="USD",direction="out",channel="wire"))
t.append(dict(id="L-4",ts=now-300,account="C-300",counterparty="C-400",counterparty_country="BZ",amount_minor=1480000,currency="USD",direction="out",channel="wire"))
t.append(dict(id="L-5",ts=now-200,account="C-400",counterparty="C-200",counterparty_country="BZ",amount_minor=1470000,currency="USD",direction="out",channel="wire"))
print(json.dumps(t))
PY
api POST /txns $ALICE "$(cat live.json)"
api GET /alerts $ALICE
```
Real result: `L-2` → `review`, risk 70, rule `demo.risky_device`; `L-5` → `review`, risk 65, rule `typology.loop_closed`; the other three are allowed. Each response lists the alerts and their evidence.
```powershell
$live = @(
 @{ id='L-1'; ts=$Now-600; account='C-100'; counterparty='grocery'; counterparty_country='BZ'; amount_minor=5200; currency='USD'; direction='out'; channel='card' },
 @{ id='L-2'; ts=$Now-500; account='C-100'; counterparty='crypto-exch'; counterparty_country='BZ'; amount_minor=9900; currency='USD'; direction='out'; channel='wire'; attributes=@{ device=@{ risk=0.93 }; login_failures=5 } },
 @{ id='L-3'; ts=$Now-400; account='C-200'; counterparty='C-300'; counterparty_country='BZ'; amount_minor=1500000; currency='USD'; direction='out'; channel='wire' },
 @{ id='L-4'; ts=$Now-300; account='C-300'; counterparty='C-400'; counterparty_country='BZ'; amount_minor=1480000; currency='USD'; direction='out'; channel='wire' },
 @{ id='L-5'; ts=$Now-200; account='C-400'; counterparty='C-200'; counterparty_country='BZ'; amount_minor=1470000; currency='USD'; direction='out'; channel='wire' })
Api POST '/txns' alice $live
Api GET '/alerts' alice
```

### Step 7 — Relationship scan (officer)
```bash
api POST /scan $OMAR       # {"cycles_found":1,"new_alerts":4,"gnn_trained":true,...}
```
```powershell
Api POST '/scan' omar
```

### Step 8 — Case management
Take the alert id for `demo.risky_device` from step 6 (`1` in the example run).
```bash
api POST /cases $ALICE '{"alert_ids":[1]}'                              # case 1: priority high, due in 3 days
api GET  /cases/queue $ALICE                                            # cases plus the server clock
api POST /cases/1/assign $ALICE '{"assignee":"alice"}'                  # analyst takes it
api POST /cases/1/assign $ROSA  '{"assignee":"omar"}'                   # an officer may hand it on
api POST /cases/1/assign $ALICE '{"assignee":"alice"}'                  # 403: not hers to take back
api POST /cases/1/assign $OMAR  '{"assignee":"alice"}'                  # officer returns it
api POST /cases/1/priority $ALICE '{"priority":"critical"}'             # 403: officers only
api POST /cases/1/priority $OMAR  '{"priority":"critical","due_in_days":2}'
api POST /cases/1/investigate $ALICE '{}'
api POST /cases/1/note $ALICE '{"text":"Customer has no prior device change; called to confirm."}'
curl -sS -X POST "$B/cases/1/evidence?name=login-log.txt&type=text/plain" -H "Authorization: Bearer $ALICE" --data 'failed logins from new device 203.0.113.9'
api GET  /cases/1/evidence/0 $ALICE                                     # downloads and verifies the file
api GET  /cases/1/alerts $ALICE                                         # every alert in the case, with evidence
api POST /cases/1/report $ALICE '{"text":"Device takeover suspected; funds moved to an exchange within minutes."}'
api POST /cases/1/close $ALICE '{"disposition":"sar_recommended","rationale":"Device takeover pattern with rapid transfer to an exchange"}'   # 202: approval id returned
api POST /approvals/43/decide $ALICE '{"approve":true,"note":"self"}'   # 403: requester cannot approve
api POST /approvals/43/decide $OMAR  '{"approve":true,"note":"evidence supports"}'
api POST /approvals/43/decide $INES  '{"approve":true,"note":"agreed"}'
api GET  /cases/1 $ALICE                                                # status closed, full activity trail
api POST /cases/1/export $OMAR '{}'                                     # markdown dossier with a SHA-256 (201)
```
```powershell
Api POST '/cases' alice @{ alert_ids=@(1) }
Api POST '/cases/1/assign' alice @{ assignee='alice' }
Api POST '/cases/1/assign' rosa  @{ assignee='omar' }
Api POST '/cases/1/priority' omar @{ priority='critical'; due_in_days=2 }
Api POST '/cases/1/investigate' alice
Api POST '/cases/1/note' alice @{ text='Customer has no prior device change; called to confirm.' }
Invoke-RestMethod -Method Post -Uri "$B/cases/1/evidence?name=login-log.txt&type=text/plain" -Headers @{ Authorization="Bearer $($T.alice)" } -ContentType 'text/plain' -Body 'failed logins from new device 203.0.113.9'
Api GET '/cases/1/evidence/0' alice
Api POST '/cases/1/report' alice @{ text='Device takeover suspected; funds moved to an exchange within minutes.' }
$cap = (Api POST '/cases/1/close' alice @{ disposition='sar_recommended'; rationale='Device takeover pattern with rapid transfer to an exchange' })[-1].id
Api POST "/approvals/$cap/decide" omar @{ approve=$true; note='evidence supports' }
Api POST "/approvals/$cap/decide" ines @{ approve=$true; note='agreed' }
Api GET '/cases/1' alice
Api POST '/cases/1/export' omar
```
The real case ended with this activity trail:
```
alice: Case opened with 1 alert; priority High (from the most severe alert).
alice: Assigned to alice.        rosa: Assigned to omar.        omar: Assigned to alice.
omar: Priority Critical (was High); due 2026-12-14 15:24 UTC.
alice: Investigation started.
```
A *suspicious activity report is only recommended*: Reefwatch never files anything with a regulator. Evidence and exports are stored as files under `<data dir>/blobs` (or in S3 storage if configured, section 9).

### Step 9 — Dismissals, archive, calibration, audit
```bash
api POST /alerts/2/dismiss $ALICE '{"reason":"Reviewed: consistent with the customer profile and history"}'   # high severity: 403, open a case instead
api POST /audit/archive $INES '{}'                  # signed audit log copied to storage (admin)
api GET  /calibration $OMAR                         # advisory: rule precision and threshold advice from analyst outcomes
api GET  /overview $ALICE
api GET  /audit/verify $ALICE                       # {"entries":36,"intact":true,"first_bad":null}
```
```powershell
Api POST '/alerts/2/dismiss' alice @{ reason='Reviewed: consistent with the customer profile and history' }
Api POST '/audit/archive' ines
Api GET '/calibration' omar
Api GET '/overview' alice
Api GET '/audit/verify' alice
```

### Step 10 — Restart and confirm persistence
Stop the server (Ctrl+C), start it again with the same `--dir`, token and key settings, then repeat `GET /cases/1`, `GET /rules`, `GET /audit/verify` and a `/screen` call. In the real run the closed case, the live rule, the watchlist and an intact audit chain all survived.

### Run all ten steps automatically
```bash
./dev/lifecycle.sh
```
```powershell
pwsh -File .\dev\lifecycle.ps1
```
Each script starts its own server on `127.0.0.1:8080` with a temporary data folder, runs every step above, prints `ok` or `FAIL` for each check, and ends with `== done: 0 failed checks`.

## 7. Dynamic attributes

Any transaction or customer can carry an `attributes` object with no schema change. Limits: at most 32 names (letters, digits, `_`, `-`), values that are yes/no, a finite number, or text up to 256 characters, or one level of nested object; 4 KiB in all; no nulls or arrays.

Rule expressions: `{"op":"attr","key":"device.risk","cmp":"ge","value":0.8}` (a dotted name reaches into a nested object), `{"op":"attr","source":"customer","key":"segment","cmp":"eq","value":"student"}`, and `{"op":"attr_in_list","key":"wallet_cluster","list":"flagged_clusters"}`. A missing attribute, or one of the wrong type, never matches (not even with `ne`). With PostgreSQL, transaction attributes live in an indexed `JSONB` column.

## 8. Checking the front end without a browser

```bash
wasm-bindgen --target no-modules --no-typescript --out-dir dist_nomod --out-name reef_ui target/wasm32-unknown-unknown/release/reef-ui.wasm
(cd dev/ui-smoke && npm install)
node dev/ui-smoke/ui_smoke.js http://127.0.0.1:8080 <analyst-token> dist_nomod       # token mode
node dev/ui-smoke/ui_smoke.js http://127.0.0.1:8082 dev:omar dist_nomod              # --dev mode
```
It loads the real Yew + Stylist build in a headless DOM, signs in (and checks a wrong token is refused), visits every section, opens a case, takes it, adds a note, changes priority (officer), and uses the filters. Both modes passed. This is not a substitute for looking at the screens in a browser.

## 9. Optional back ends

* **PostgreSQL** (business data, replicas, Redis cache): build with `--features postgres`; set `DATABASE_URL`, optionally `REPLICA_URLS` and `REDIS_URL`. Start extra instances with `--read-only`. `dev/pg-cluster.sh up` starts a local test cluster. The database test suite (12 tests, including the JSONB attribute column and its migration) passed against PostgreSQL 16 with Redis.
* **S3-compatible storage** (for example RustFS): build with `--features rustfs`; set `S3_ENDPOINT`, `S3_BUCKET`, `S3_ACCESS_KEY`, `S3_SECRET_KEY` (keys by environment only). Without it, evidence, exports and archives are files under `<data dir>/blobs`.
* **Kafka** (transaction ingest, event relay, asynchronous loop, fan-out and graph analytics): build with `--features kafka`; `--kafka-brokers`, `--async-analytics`; the standalone worker is `cargo run --release -p reef-stream --bin reef-analytics`. **Not run against a real broker in this work.**

## 10. Operations

* **Back up** the data folder (and, if used, the database) together with the audit key. Stop the server or copy a consistent snapshot first.
* **Verify the audit chain** any time: `GET /api/audit/verify` (the Governance page shows the same result).
* **Upgrade:** stop, replace the binary and `dist_ui`, start with the same settings; PostgreSQL migrations run on start.
* **Run as a service:** put it behind a TLS-terminating reverse proxy; Reefwatch itself speaks plain HTTP. Do not use `--dev` outside your own machine.

## 11. Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `AIOS_AUDIT_KEY` error on start | Required unless `--dev`; at least 32 bytes |
| Tokens rejected at start | Each token must be at least 24 characters; format `token=actor:role;...` |
| HTTP 401 | Missing or unknown token |
| HTTP 403 | The role may not do that (section 4) or the four-eyes rule applies |
| HTTP 409 on `/txns` | Transaction id already used |
| HTTP 409 on evidence or export | Older builds needed S3; this version stores files under `<data dir>/blobs` |
| Blank page | `--ui-dir` points at a folder without `index.html`; run the UI build |
| `wasm-bindgen` version error | Install the exact version the script prints |
| PowerShell: `-SkipHttpErrorCheck` not found | You are on Windows PowerShell 5.1; use `pwsh` (7+) |

## 12. What this version fixes, and what is not verified

Found by running the life cycle and fixed in 0.6.0:
1. **Case evidence, exports and audit archives failed unless an S3 server was configured** (HTTP 409). They now work out of the box, as files under `<data dir>/blobs` (new unit test: round trip, no overwrite, path traversal refused).
2. The workspace version still said 0.3.0; it now says 0.6.0.
3. The README said the browser build had never been compiled and gave only a Trunk command. The build now works with `dev/build-ui.sh` / `dev/build-ui.ps1`, and the usage text and error messages point to them.

Not verified: a graphical browser (only the headless DOM); Windows itself (PowerShell run on Linux); Trunk (the build script uses `cargo` and `wasm-bindgen` instead); Kafka against a real broker; TLS and SASL for Kafka; high-volume load on the HTTP server.

## 13. The watch desk (`/console.html`)

A one-page daily view. It is plain HTML and JavaScript, so it needs no WebAssembly build. Start the server with `--ui-dir dist_ui` and open `http://127.0.0.1:8080/console.html`.

1. Sign in. Paste your access token. In `--dev` mode, leave it empty and type a name; the page then signs in as **admin**.
2. Choose **Show the desk**. Press it again to refresh; the page does not update by itself.
3. Read the page from the top:

| Panel | What it shows | What to do next |
|---|---|---|
| Today | Transactions, open alerts, open cases, waiting approvals, live rules | Approvals waiting: decide them in the full console |
| Case queue | Subject, severity, priority, status, assignee, due date; "overdue" when late | Take unassigned high-severity cases first |
| Alerts | Up to 50 alerts with rule, severity and score | Open a case or dismiss in the full console |
| Screen a name | Matches against the lists loaded on this server | Review each match yourself; no match is not clearance |
| Sign-in security | Failures, refused requests, blocked addresses (officer and admin) | Investigate any address you do not recognise |

The page reads data and screens names. Case work, rules and approvals stay in the full console (`/`). Your token is held only in the page, so reloading signs you out.

## 14. Sign-in throttle

- About ten failed sign-ins in quick succession from one address block that address for 60 seconds. Its API requests get **429** with `Retry-After: 60`, even with a good token. Slower failures fade (the score halves every minute).
- Requests with no credentials are not counted.
- Loopback (`127.0.0.1`, `::1`) is never blocked. **Behind a reverse proxy on the same machine, every user appears as loopback, so the throttle does nothing: rate-limit at the proxy.** Behind a proxy on another machine, all users share its address and can be blocked together, so rate-limit there and watch this status.
- Counts are kept in memory and reset on restart. They are not written to the audit log.
- Status: `GET /api/security/status` (officer or admin) returns `failed_sign_ins`, `refused_requests` and `blocked`.

If you see 429, check for a script using an old token, wait a minute, then sign in again.

## 15. Upgrading from 0.6.0, and what was checked

1. Stop the server and back up the data directory.
2. Build the new source (section 2). The data format code was not changed.
3. Start with `--ui-dir dist_ui` as before.

`dist_ui/index.html` now loads `boot.js`. The server's Content-Security-Policy does not allow inline scripts, which the 0.6.0 page used. `dev/build-ui.sh` now writes `boot.js` and copies the watch desk from `crates/reef-ui/console/`.

Checked on Linux: `reef-engine` tests pass; the API and throttle were exercised against a running server; the watch desk script was run with a stand-in page object. **Not checked:** a graphical browser, the WebAssembly rebuild, Windows, and the PostgreSQL and Kafka back ends.
