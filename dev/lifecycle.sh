#!/usr/bin/env bash
# Reefwatch end-to-end life cycle: start, onboard, ingest, rule lifecycle with four-eyes, alerts, screening,
# graph scan, case management, closure approval, export, audit verification, restart. Run from the repository root.
set -uo pipefail
BIN=${BIN:-target/release/reefwatch}; UI=${UI:-dist_ui}; DIR=${DIR:-$(mktemp -d)/reef}; ADDR=127.0.0.1:8080; B=http://$ADDR/api
export AIOS_AUDIT_KEY=${AIOS_AUDIT_KEY:-"0123456789abcdef0123456789abcdef-demo-key"}
T_ALICE=alice-analyst-token-0123456789; T_OMAR=omar-officer-token-0123456789; T_ROSA=rosa-officer-token-0123456789; T_INES=ines-admin-token-0123456789
export REEF_TOKENS="$T_ALICE=alice:analyst;$T_OMAR=omar:officer;$T_ROSA=rosa:officer;$T_INES=ines:admin"
NOW=$(date +%s); FAIL=0
step() { printf '\n== %s\n' "$*"; }
api() { # api METHOD PATH TOKEN [JSON]  -> prints body, sets CODE
  local m=$1 p=$2 t=$3 d=${4:-}; local out; out=$(mktemp)
  if [ -n "$d" ]; then CODE=$(curl -sS -o "$out" -w '%{http_code}' -X "$m" "$B$p" -H "Authorization: Bearer $t" -H 'Content-Type: application/json' -d "$d")
  else CODE=$(curl -sS -o "$out" -w '%{http_code}' -X "$m" "$B$p" -H "Authorization: Bearer $t"); fi
  BODY=$(cat "$out"); rm -f "$out"; }
expect() { # expect CODE-REGEX LABEL
  if [[ $CODE =~ ^($1)$ ]]; then echo "ok   [$CODE] $2"; else echo "FAIL [$CODE] $2: ${BODY:0:300}"; FAIL=$((FAIL+1)); fi; }
jget() { python3 -c "import sys,json; d=json.loads(sys.argv[1]); print(eval(sys.argv[2]))" "$BODY" "$1"; }
start() { "$BIN" --dir "$DIR" --addr $ADDR --ui-dir "$UI" >"$DIR.log" 2>&1 & PID=$!; for i in $(seq 1 50); do curl -s -o /dev/null $B/whoami -H "Authorization: Bearer $T_ALICE" && return 0; sleep 0.2; done; echo "server did not start"; cat "$DIR.log"; exit 1; }
stop() { kill $PID 2>/dev/null; wait $PID 2>/dev/null; }
mkdir -p "$DIR"

step "1. Start the service (production style: bearer tokens, audit key)"; start; echo "listening on $ADDR, data in $DIR"
curl -s -o /dev/null -w "front end index: HTTP %{http_code}\n" http://$ADDR/
curl -s -o /dev/null -w "front end wasm: HTTP %{http_code} %{content_type}\n" http://$ADDR/reef_ui_bg.wasm
api GET /whoami $T_ALICE; expect 200 "whoami (analyst)"; echo "$BODY"
api GET /whoami bad-token; expect 401 "bad token is refused"

step "2. Onboard customers (admin only; analyst is refused)"
CUST='{"id":"C-100","name":"Ada Quillfeather","country":"BZ","kind":"individual","risk_tier":"low","pep":false,"opened_ts":1700000000,"attributes":{"segment":"retail"}}'
api POST /customers $T_ALICE "$CUST"; expect 403 "analyst cannot create customers"
for i in 100 200 300 400; do api POST /customers $T_INES "{\"id\":\"C-$i\",\"name\":\"Customer $i\",\"country\":\"BZ\",\"kind\":\"individual\",\"risk_tier\":\"low\",\"pep\":false,\"opened_ts\":1700000000}"; done; expect 200 "customers created"
api POST /customers $T_INES "$CUST"; expect 200 "customer with attributes"

step "3. Load a sanctions watchlist and screen names"
api POST /watchlist $T_INES '{"csv":"name,aliases,list,country\nViktor Quillfeather,V. Quillfeather|Victor Quilfeather,DEMO-SANCTIONS,XX\nNorthreach Holdings Ltd,,DEMO-SANCTIONS,XX\n"}'; expect 200 "watchlist loaded"; echo "$BODY"
api POST /screen $T_ALICE '{"name":"Quillfeather Viktor"}'; expect 200 "screen reordered name"; echo "$BODY" | head -c 300; echo
api POST /screen $T_ALICE '{"name":"Maria Garcia"}'; expect 200 "screen innocent name"; echo "hits: $BODY"

step "4. Baseline history (normal activity)"
python3 - "$NOW" > /tmp/baseline.json <<'PY'
import json,sys
now=int(sys.argv[1]); t=[]
for d in range(20,0,-1):
    for c in ("C-100","C-200","C-300","C-400"):
        t.append(dict(id=f"B-{c}-{d}",ts=now-d*86400,account=c,counterparty="grocery",counterparty_country="BZ",amount_minor=4500,currency="USD",direction="out",channel="card"))
print(json.dumps(t))
PY
api POST /txns $T_ALICE "$(cat /tmp/baseline.json)"; expect 200 "80 baseline transactions ingested"

step "5. Rule lifecycle: draft -> back-test -> shadow -> publish (four-eyes)"
RULE='{"id":"demo.risky_device","name":"High device risk with repeated login failures","description":"Device risk >= 0.8 and 3+ failed logins","version":0,"severity":"high","score":70,"typology":"device","mode":"draft","expr":{"op":"all","of":[{"op":"attr","key":"device.risk","cmp":"ge","value":0.8},{"op":"attr","key":"login_failures","cmp":"ge","value":3}]}}'
api PUT /rules $T_ALICE "$RULE"; expect 403 "analyst cannot edit rules"
api PUT /rules $T_OMAR "$RULE"; expect 200 "draft saved by officer omar"
BADRULE='{"id":"demo.bad","name":"bad","description":"","version":0,"severity":"high","score":70,"typology":"x","mode":"draft","expr":{"op":"attr","key":"bad key!","cmp":"ge","value":1}}'
api PUT /rules $T_OMAR "$BADRULE"; expect 4.. "invalid attribute name is rejected"
api POST /rules/demo.risky_device/backtest $T_OMAR; expect 200 "back-test"; echo "${BODY:0:240}"
api POST /rules/demo.risky_device/shadow $T_OMAR; expect 200 "deployed in shadow mode"
api POST /rules/demo.risky_device/publish $T_OMAR; expect 202 "publish requested"; echo "${BODY:0:300}"; AP=$(jget "d['id']")
api POST /approvals/$AP/decide $T_OMAR '{"approve":true,"note":"self"}'; expect 4.. "author cannot approve own rule"
api POST /approvals/$AP/decide $T_ROSA '{"approve":true,"note":"reviewed expression and back-test"}'; expect 200 "first approval (rosa)"
api POST /approvals/$AP/decide $T_INES '{"approve":true,"note":"agree"}'; expect 200 "second approval (ines)"; echo "${BODY:0:200}"
api GET /rules $T_ALICE; expect 200 "rules"; echo "$BODY" | python3 -c "import sys,json; print('  live rules:',[(r['active']['id'],'v'+str(r['active']['version'])) for r in json.load(sys.stdin) if r['active'] and r['active']['id'].startswith('demo')])"

step "6. Live traffic: normal, risky device, structuring-style loop, and a sanctioned counterparty"
python3 - "$NOW" > /tmp/live.json <<'PY'
import json,sys
now=int(sys.argv[1]); t=[]
t.append(dict(id="L-1",ts=now-600,account="C-100",counterparty="grocery",counterparty_country="BZ",amount_minor=5200,currency="USD",direction="out",channel="card"))
t.append(dict(id="L-2",ts=now-500,account="C-100",counterparty="crypto-exch",counterparty_country="BZ",amount_minor=9900,currency="USD",direction="out",channel="wire",attributes={"device":{"risk":0.93},"login_failures":5}))
t.append(dict(id="L-3",ts=now-400,account="C-200",counterparty="C-300",counterparty_country="BZ",amount_minor=1500000,currency="USD",direction="out",channel="wire"))
t.append(dict(id="L-4",ts=now-300,account="C-300",counterparty="C-400",counterparty_country="BZ",amount_minor=1480000,currency="USD",direction="out",channel="wire"))
t.append(dict(id="L-5",ts=now-200,account="C-400",counterparty="C-200",counterparty_country="BZ",amount_minor=1470000,currency="USD",direction="out",channel="wire"))
print(json.dumps(t))
PY
api POST /txns $T_ALICE "$(cat /tmp/live.json)"; expect 200 "live transactions"; echo "$BODY" | python3 -c "import sys,json; [print(' ',d['txn_id'],d['action'],d['risk_score'],[a['rule_id'] for a in d['alerts']]) for d in json.load(sys.stdin)]"
api POST /txns $T_ALICE "$(python3 -c "import json;print(json.dumps(json.load(open('/tmp/live.json'))[0]))")"; expect 4.. "duplicate transaction id is refused"
api GET "/alerts" $T_ALICE; expect 200 "alert queue"; echo "$BODY" | python3 -c "import sys,json; d=json.load(sys.stdin); [print(' ',a['id'],a['status'],a['severity'],a['rule_id'],a['account']) for a in d]"
ALERT=$(python3 -c "import sys,json; d=json.loads(sys.argv[1]); print([a['id'] for a in d if a['rule_id']=='demo.risky_device'][0])" "$BODY")

step "7. Graph scan (officer)"
api POST /scan $T_ALICE; expect 403 "analyst cannot scan"
api POST /scan $T_OMAR; expect 200 "relationship scan"; echo "${BODY:0:260}"

step "8. Case management"
api POST /cases $T_ALICE "{\"alert_ids\":[$ALERT]}"; expect 20. "case opened from alert"; CASE=$(jget "d['id']"); echo "$BODY" | python3 -c "import sys,json; c=json.load(sys.stdin); print('  case',c['id'],c['status'],'priority',c['priority'],'due',c['due_ts'],'assignee',c['assignee'])"
api GET /cases/queue $T_ALICE; expect 200 "queue with server clock"
api POST /cases/$CASE/assign $T_ALICE '{"assignee":"alice"}'; expect 200 "analyst takes the case"
api POST /cases/$CASE/assign $T_ROSA '{"assignee":"omar"}'; expect 200 "officer hands it to omar"
api POST /cases/$CASE/assign $T_ALICE '{"assignee":"alice"}'; expect 403 "analyst cannot take it back"
api POST /cases/$CASE/assign $T_OMAR '{"assignee":"alice"}'; expect 200 "officer returns it to alice"
api POST /cases/$CASE/priority $T_ALICE '{"priority":"critical"}'; expect 403 "analyst cannot change priority"
api POST /cases/$CASE/priority $T_OMAR '{"priority":"critical","due_in_days":2}'; expect 200 "officer raises priority"
api POST /cases/$CASE/investigate $T_ALICE; expect 200 "investigation started"
api POST /cases/$CASE/note $T_ALICE '{"text":"Customer has no prior device change; called to confirm."}'; expect 200 "note"
api POST "/cases/$CASE/evidence?name=login-log.txt&type=text/plain" $T_ALICE 'failed logins from new device 203.0.113.9'; expect 201 "evidence attached"
api GET /cases/$CASE/evidence/0 $T_ALICE; expect 200 "evidence downloads and verifies"; echo "  content: $BODY"
api GET /cases/$CASE/alerts $T_ALICE; expect 200 "linked alerts"
api POST /cases/$CASE/report $T_ALICE '{"text":"Device takeover suspected; funds moved to crypto exchange within minutes."}'; expect 200 "report draft saved"
api POST /cases/$CASE/close $T_ALICE '{"disposition":"sar_recommended","rationale":"Device takeover pattern with rapid transfer to an exchange"}'; expect 20. "closure requested"; CAP=$(jget "d['id']")
api POST /approvals/$CAP/decide $T_ALICE '{"approve":true,"note":"self"}'; expect 4.. "requester cannot approve own closure"
api POST /approvals/$CAP/decide $T_OMAR '{"approve":true,"note":"evidence supports"}'; expect 200 "closure approval 1"; echo "${BODY:0:160}"
api POST /approvals/$CAP/decide $T_INES '{"approve":true,"note":"agreed"}'; expect 200 "closure approval 2"
api GET /cases/$CASE $T_ALICE; expect 200 "case after closure"; echo "$BODY" | python3 -c "import sys,json; c=json.load(sys.stdin); print('  status',c['status'],'disposition',c['disposition']); [print('   -',n['author']+':',n['text']) for n in c['activity']]"
api POST /cases/$CASE/export $T_OMAR; expect 20. "case exported"; echo "${BODY:0:200}"

step "9. Dismiss another alert, calibration, overview, audit"
HIGH=$(python3 -c "
import json,urllib.request
r=urllib.request.Request('$B/alerts?status=open',headers={'Authorization':'Bearer $T_ALICE'}); d=json.load(urllib.request.urlopen(r)); print(next((a['id'] for a in d if a['severity']=='high'),''))")
if [ -n "$HIGH" ]; then api POST /alerts/$HIGH/dismiss $T_ALICE '{"reason":"Reviewed: consistent with the customer profile and history"}'; expect 403 "high-severity alerts cannot be dismissed directly (a case is required)"; fi
OTHER=$(python3 -c "
import json,urllib.request
r=urllib.request.Request('$B/alerts?status=open',headers={'Authorization':'Bearer $T_ALICE'}); d=json.load(urllib.request.urlopen(r)); print(next((a['id'] for a in d if a['severity']!='high'),''))")
if [ -n "$OTHER" ]; then api POST /alerts/$OTHER/dismiss $T_ALICE '{"reason":"Reviewed: consistent with the customer profile and history"}'; expect 200 "lower-severity alert dismissed with a reason"; else echo "(no lower-severity alert to dismiss in this run)"; fi
api POST /audit/archive $T_INES; expect 20. "audit log archived to object storage"; echo "  ${BODY:0:200}"
api GET /archive $T_INES; expect 200 "archive listing"
api GET /calibration $T_OMAR; expect 200 "calibration advice (advisory)"
api GET /overview $T_ALICE; expect 200 "overview"; echo "${BODY:0:240}"
api GET /audit/verify $T_ALICE; expect 200 "audit chain verified"; echo "$BODY"
api GET "/audit?limit=5" $T_OMAR; expect 200 "audit tail"

step "10. Restart and confirm everything persisted"
stop; start
api GET /cases/$CASE $T_ALICE; expect 200 "case survived restart"; echo "$BODY" | python3 -c "import sys,json; c=json.load(sys.stdin); print('  status',c['status'],'assignee',c['assignee'],'priority',c['priority'])"
api GET /rules $T_ALICE; expect 200 "rules survived restart"; echo "$BODY" | python3 -c "import sys,json; print('  live rules:',[r['active']['id'] for r in json.load(sys.stdin) if r['active'] and r['active']['id'].startswith('demo')])"
api GET /audit/verify $T_ALICE; expect 200 "audit chain still verifies"; echo "$BODY"
api POST /screen $T_ALICE '{"name":"Victor Quilfeather"}'; expect 200 "watchlist survived restart"; echo "  hits: $(python3 -c "import json,sys; print(len(json.loads(sys.argv[1])))" "$BODY")"
stop
printf '\n== done: %s failed checks\n' "$FAIL"; [ $FAIL -eq 0 ]
