# Coffee Shop — Visual Runs Example

An all-in-one visual web app demonstrating Ironflow X 0.4 **Runs** (functions, event triggers,
steps, retries, replay, leases, `once`, and engine lifecycle events) on top of an embedded
`Engine`, `ironflowx-host`, `ironflowx-doors`, and `ironflowx::proto::Client`.

## Run it

Local-only (defaults to `127.0.0.1:3000`):

```sh
cd examples/coffee-shop
cargo run --locked
```

Accessible from other machines on your LAN (prints tokenized `Local:` and `Network:` URLs):

```sh
make coffee-shop
# or:
cd examples/coffee-shop && cargo run --locked -- --listen 0.0.0.0:3000
```

When listening on a non-loopback address, `/api/*` requires the per-start session token printed in
the startup URLs (`?token=...`).

Options (defaults live in `Config::interactive()`):

- `--listen ADDR` — address to bind the Web UI and Ironflow X HTTP door
- `--data-dir PATH` — override the per-user persistent data directory
- `--reset` — wipe the data directory before starting

## What to try in the UI

1. **Happy path:** Click a drink to emit `order.placed`. Watch `fulfill-order@v1` run
   `validate_order` → `charge_payment` (`once: true`) → `brew_drink` → `serve_order` and emit
   `ironflowx.run.completed`.
2. **Step retries & replay:** Switch **Espresso Machine** to **Flaky (1st)** and place an order.
   `brew_drink` fails attempt #1 and schedules a retry; on attempt #2, `validate_order` and
   `charge_payment` replay straight from the ledger without re-executing.
3. **Worker crash & lease reclaim:** Place an order and click **Kill Worker** while `brew_drink`
   is running. Click **Restart Worker** and watch the lease expire (`LEASE_SECONDS`), replay the
   completed steps, and finish brewing.
4. **`once` side-effect protection:** Check **Arm crash** under **Crash mid-charge (`once: true`)**
   and place an order. The worker crashes right after opening `charge_payment`. Click
   **Restart Worker** — once the lease expires, Ironflow X refuses to double-charge and returns
   `ironflowx.unknown_outcome`, emitting `ironflowx.run.failed`.
5. **Durable restarts:** Press `Ctrl-C` and run again — all historical runs, receipts, and ledger
   events survive intact.
