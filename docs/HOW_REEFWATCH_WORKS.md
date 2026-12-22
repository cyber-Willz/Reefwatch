# How Reefwatch works

Reefwatch watches payments for money-laundering and fraud patterns, explains every alert, and makes sure a second person signs off before detection logic changes or a case closes. It runs on your **aios** platform and has a **Yew + Stylist** web interface.

## 1. The big picture

```
 payments in (POST /api/txns)
          |
          v
 +---------------------------------------------------------+
 |  reef-engine                                            |
 |                                                         |
 |  ingest pipeline --> alerts --> cases --> approvals     |
 |        |                |          |          |         |
 |        v                v          v          v         |
 |   rules + typologies   evidence   report     four-eyes   |
 |   + name screening                draft      governance  |
 |                                                         |
 |  built on the aios kernel:                              |
 |    knowledge graph + link GNN   (relationship scan)     |
 |    human-in-the-loop queue      (approvals)             |
 |    HMAC audit chain             (tamper evidence)       |
 +---------------------------------------------------------+
          |  JSON over HTTP, bearer-token auth
          v
 reef-ui (Yew + Stylist): Tide, Alerts, Cases, Rules, Screening, Governance
```

Three crates, one shared vocabulary:

| Crate | Role |
|---|---|
| `reef-types` | The data shapes both sides use (transactions, rules, alerts, cases). Compiles to WebAssembly, so the engine and UI cannot drift apart. |
| `reef-engine` | Detection, cases, governance, HTTP API, and the `reefwatch` server binary. |
| `reef-ui` | The browser interface. |

## 2. What happens to one payment

When a transaction arrives, the engine does these steps in order:

1. **Validate.** Positive amount in minor units (cents), three-letter currency, sane timestamp, field lengths. Bad input is rejected with a clear reason.
2. **Reject duplicates.** A transaction id is accepted once.
3. **Record it.** Appended to the ledger file and added to the account's rolling history (kept 90 days).
4. **Evaluate your rules.** Live rules raise alerts. Shadow rules are evaluated and recorded but never raise live alerts or change the decision.
5. **Run the built-in behaviour detectors** (see section 4).
6. **Screen the counterparty name** against the loaded watchlists.
7. **Suppress repeats.** Once a rule has alerted on an account, it stays quiet for 24 hours of transaction time, so one pattern does not bury analysts in copies. Suppressed matches still count toward the risk score.
8. **Score and decide.** The scores of everything that matched are combined (a payment matching two independent signals scores higher than either alone):
   - 80 or more: **hold**
   - 40 to 79: **review**
   - below 40: **allow**
9. **Log.** Each live alert is written to the tamper-evident audit chain.

The reply includes the decision, the score, the alerts raised, how many shadow rules matched, and any screening hits.

## 3. Rules and why an alert fired

A rule is a small JSON tree. Conditions can look at the payment itself (amount, channel, direction, counterparty country, hour), the customer (country, risk tier, politically exposed, account age), membership in a named list, and **rolling aggregates** over the account's recent history: count, total, largest, average, distinct counterparties, distinct countries, over a window of up to 90 days, optionally filtered.

Every alert carries **evidence**: each condition that was true, the value actually observed, and the limit it crossed. For example, "amount: 9,100 against ≥ 8,000".

The server validates rules before they can be saved and reports every problem at once (wrong value type for a field, unknown list, window out of range, nesting too deep). The starter set is illustrative:

| Rule | Looks for |
|---|---|
| Repeated cash just under the reporting line | Three or more cash movements between 8,000 and 10,000 within three days |
| Wire to a high-risk jurisdiction | Wire of 3,000 or more to a country on your high-risk list |
| Unusually many counterparties | Eight or more distinct counterparties in a day |
| New account with heavy volume | Account under 30 days old moving 20,000 or more in a week |
| Large movement on a PEP account | Single movement of 5,000 or more on a politically exposed customer |

## 4. Behaviour detectors and the relationship scan

Some patterns are about how transactions relate to each other, which one threshold cannot express.

- **Pass-through.** At least 5,000 arrives and 85 to 115 percent of it leaves within 72 hours.
- **Mule hub.** Six or more distinct sources in a week, nearly all of it forwarded, and the top two destinations hold at least 80 percent of the outflow. Ordinary card spending to many merchants does not hide the pattern.
- **Round-trip loop.** Money returns to its origin through two to four other monitored accounts within 30 days, with hop sizes within a factor of two of each other (so value is actually circulating).

The **relationship scan** (run on demand by an officer or admin) does two things:

1. Finds the round-trip loops above across the whole ledger.
2. Trains the aios link model on who pays whom, then flags relationships the model finds structurally unexpected, **only where they touch an account that is already flagged**. This is advisory: it reports the model's own held-out accuracy so you can judge it, and raises a medium alert at most.

## 5. Name screening

You load watchlists as CSV (`name,aliases,list,country`). Matching combines:

- whole-name similarity with word order ignored ("Quillfeather, Viktor" matches "Viktor Quillfeather");
- word-by-word alignment, tolerant of spelling variants, initials and aliases;
- a phonetic check (Soundex) as a small tiebreaker;
- honorifics ignored (Mr, Dr, and so on).

A shared first name alone does not match. The system ships with a **synthetic** list of fictional names only. Real sanctions and PEP data must come from a licensed source.

Customers are screened when created or updated. Counterparty names are screened on every payment.

## 6. Cases

```
 Open --> Investigating --> Waiting for approval --> Closed
                ^                    |
                +----- rejected -----+
```

- An analyst opens a case from one or more alerts. All alerts must be for the same account and live (not shadow).
- Reefwatch drafts a report from the evidence: subject, period, totals, largest counterparties, and the detection basis. The analyst edits it. **Nothing is ever filed with an authority automatically.**
- To close, the analyst states an outcome (no action, or recommend a suspicious activity report) and a reason of at least 20 characters. This creates an approval request.
- High-severity alerts cannot be dismissed directly; they have to go through a case so a second person reviews the closure.

## 7. Governance: nobody approves their own work

Roles: **analyst** (investigate), **officer** (author rules, run scans, approve), **admin** (everything, plus lists, watchlists, customers).

| Action | Who must approve |
|---|---|
| Publish a rule | Two people other than the author |
| Retire a rule | Two people other than the requester |
| Close a case recommending a report | Two people other than the requester |
| Close a high-severity case with no action | Two people other than the requester |
| Close a lower-severity case with no action | One person other than the requester |

Further protections:

- The requester can never decide their own request, and nobody can approve twice.
- An approval is **bound to the exact rule text reviewed**. If the author edits the draft after approval was requested, publication is blocked and logged. Nothing goes live.
- Rules can be **back-tested** on stored history before publication: how many alerts per 1,000 transactions, how many accounts, and which accounts no live rule already catches.
- Rules can run in **shadow** first, recording what they would do on real traffic.

Approvals use the aios human-in-the-loop queue. Every request, vote, rejection and applied change is written to the audit chain.

## 8. The audit chain

Each audit entry is chained to the previous one with an HMAC, using the key in `AIOS_AUDIT_KEY`. Editing or deleting an entry breaks every entry after it. The server verifies the chain on demand (`/api/audit/verify`) and the Tide and Governance screens show the result. In production the server refuses to start without a key of at least 32 bytes.

## 9. The interface

| Screen | What it shows |
|---|---|
| **Tide** | Counts of open alerts, cases, pending approvals and rules, and the tide chart: time runs left to right, the top band is transaction volume, and each alert sinks deeper the higher its score, past labelled review and hold lines. Plus where alerts pile up and by which pattern. |
| **Alerts** | Prioritised list, the evidence table for the chosen alert, open a case, or dismiss with a reason. |
| **Cases** | Work a case: notes, editable report draft, request closure, and a sonar-style graph of payment relationships (rings by distance from the subject; flagged accounts outlined heavily). |
| **Rules** | Each rule in plain language, back-test, shadow, request publication or retirement, JSON editor. |
| **Screening** | Type a name, see matches with similarity and the reason. |
| **Governance** | Approve or reject pending requests; the audit trail and its verification. |

Styling is done with Stylist: a global theme of design tokens (light and dark, following the system setting) plus scoped styles per component. Severity is always shown as a word as well as a colour.

## 10. How aios is used

Reefwatch uses the aios kernel for four things: the **knowledge graph** (who pays whom), the **link GNN** (the advisory relationship scan), the **human-in-the-loop queue** (approvals), and the **HMAC audit chain**. It does not use aios agents, LLM backends or policy engine; detection here is deterministic and explainable by design.

## 11. Security and access

- Every API call except `/api/meta` and the static UI files needs a bearer token mapped to a named actor and role. Tokens must be at least 24 characters and are compared in constant time.
- `--dev` additionally trusts identity headers, enables demo seeding, and **refuses to bind anything but a loopback address**.
- Request bodies are capped at 1 MiB, batches at 1,000 transactions, and static file paths cannot escape the UI directory.
- Responses carry no-store, no-sniff, and a strict content-security policy. Alert text is escaped before display, since counterparty names are attacker-controlled.
- Internal errors return a generic message; details go to the server log.

## 12. Where data lives

There are two storage modes. The engine does not care which: it describes each change to a *store*, and the store writes it atomically.

**Files (default).** In the directory you pass with `--dir`: `ledger.jsonl` (every transaction, appended), `state.json` (rules, alerts, cases, customers, lists, watchlist, counters), and `kernel/` (the aios database).

**PostgreSQL (optional, `--database-url`).** Business data lives in PostgreSQL through SeaORM:

- **One writer.** It holds an advisory lock on its own database session and runs each operation (a transaction plus every alert and counter it caused) as one database transaction. A second writer is refused; one that loses its session cannot commit.
- **Replicas for reading.** Alert, case, customer and account-history lists are served from streaming replicas, not from the engine. After each commit the writer notes its WAL position; a replica is used only once it has replayed that position, otherwise the primary answers. So you never read older data than you just wrote.
- **Redis in front.** Read results are cached; every committed write invalidates the whole cache by bumping a version number. If Redis or a replica is down, reads quietly go to the database.
- **Fail-stop.** If a write is refused, the engine stops accepting writes until restarted, rather than let memory drift from storage.
- **Read-only instances** (`--read-only`) serve those lists and nothing else; everything else returns 503.

Not in PostgreSQL: the aios **audit chain, approvals and knowledge graph** stay in `kernel/` on the writer's disk. Back that up, and give a replacement writer the same directory and audit key. Details and limits: `docs/STORAGE.md`.

On restart the engine reloads state (and the most recent transactions) from the store, rebuilds account history, and verifies the audit chain still checks out.

## 12b. Streaming and object storage (optional)

**Kafka.** The writer can read transactions from a topic instead of (or as well as) the HTTP API. Each fetched batch is processed exactly like an API call, and the position in the topic is saved in the same atomic write as the results, so a restart picks up precisely where the stored data ends. Messages that cannot be used go to a dead-letter topic instead of blocking the line. In the other direction, whenever the engine raises an alert, makes a Review/Hold decision, opens or closes a case, or publishes or retires a rule, it writes an event into an *outbox* in the same atomic write; a relay publishes the outbox to topics and then marks it done. If Kafka is down, nothing is lost and the API keeps working; the events wait. Delivery is at-least-once, so each event has an increasing `id` for consumers to de-duplicate.

**RustFS (S3).** Case evidence files, case exports and audit archives are kept in an S3-compatible bucket. The server hashes each file (SHA-256), saves the hash in the case, and writes it to the audit chain; every download re-hashes the object and refuses to serve it if it no longer matches. Exports and the audit archive are written as new objects and logged with their hashes. See `docs/STREAMING.md`.

## 13. The demo data

`--dev --seed-demo` loads 40 fictional customers and about 1,300 transactions of ordinary activity (payroll, rent, card spending), with eight planted scenarios: structuring, pass-through, a four-account loop, a mule hub, a high-risk wire, a name close to a watchlist entry, a new account with heavy volume, and a large PEP movement. The tests confirm each is detected and that ordinary accounts raise no alerts.

## 14. API at a glance

| Area | Endpoints |
|---|---|
| Ingest | `POST /api/txns` (one or an array) |
| Alerts | `GET /api/alerts`, `GET /api/alerts/{id}`, `POST /api/alerts/{id}/dismiss` |
| Cases | `GET/POST /api/cases`, `GET /api/cases/{id}`, `.../note`, `.../investigate`, `.../report`, `.../close` |
| Rules | `GET /api/rules`, `PUT /api/rules`, `POST /api/rules/{id}/backtest`, `.../shadow`, `.../publish`, `.../retire` |
| Governance | `GET /api/approvals`, `POST /api/approvals/{id}/decide`, `GET /api/audit`, `GET /api/audit/verify` |
| Screening and data | `POST /api/screen`, `POST /api/watchlist`, `GET/POST /api/customers`, `GET /api/accounts/{id}/graph`, `GET /api/accounts/{id}/txns` |
| Operations | `GET /api/overview`, `POST /api/scan`, `GET /api/whoami`, `GET /api/meta`, `GET /api/store/status` |

## 15. What to keep in mind

- The starter thresholds and the `XA/XB/XC` high-risk list are placeholders. Set yours from your regulator's requirements and your own risk assessment.
- The UI has been verified through server-side rendering tests, not yet compiled to WebAssembly or viewed in a browser. Run `trunk build` first.
- One writer, with the working ledger held in memory (cap 1,000,000 transactions) and the link model capped at 5,000 entities.
- Reefwatch supports compliance work. It is not a certified compliance product and does not replace your compliance officer's judgement.
