# asi-bridge — CLI + TUI for the ASI cross-chain bridge

A Rust terminal client for the ASI bridge — the lock/observe/unlock oracle
bridge connecting **ASI Chain**, **Sepolia**, **Base Sepolia**,
**FetchHub Dorado** and **Cardano Preprod**.

It does the two things the bridge's REST API cannot do for you, plus the
tracking it can:

- **Initiate transfers** — sends the on-chain `lock` on the source chain:
  EVM chains via a local key (auto-`approve` + `lock`), ASI Chain via a
  natively signed Rholang deploy. No browser, no wallet extension.
- **Track transfers** — follows any transfer (whoever sent it) through the
  oracle pipeline `detected → finalized → verified → relayed`, in a ratatui
  TUI mirroring the webapp's **Bridge / Pipeline / Explorer** views or via
  plain CLI commands.

```
┌ Chains ──────────────────┐┌ Amount ─────────────────────────────────────┐
│ SRC  ASI Chain       #0  ││ 666  ASI                                    │
│      Sepolia   #11155111 │└─────────────────────────────────────────────┘
│      Base Sepolia #84532 │┌ Recipient on Sepolia ───────────────────────┐
│ DST  FetchHub Dorado ... ││ 0x2C782Ff848163Bfc11127Dd2C731fC5e2Bc04d79  │
│      Cardano Preprod ... │└─────────────────────────────────────────────┘
└──────────────────────────┘  route  ·  balance  ·  liquidity  ·  log …
```

## Build & install

```bash
cargo build --release
# binary: target/release/asi-bridge  — copy it into your PATH if you like:
install -m 755 target/release/asi-bridge ~/.local/bin/
```

Requires only Rust (edition 2021); TLS is rustls, no system OpenSSL needed.

## Quick start

```bash
asi-bridge chains        # supported chains + the config in effect
asi-bridge status        # oracle pipeline counters
asi-bridge               # open the TUI

# to send, configure a key first (see Configuration), then:
asi-bridge bridge --from sepolia --to asi --amount 1.5 --watch
```

## TUI

`asi-bridge` (or `asi-bridge tui`) opens four tabs; data auto-refreshes
every 5 s. Livemap is intentionally not ported.

| Tab | Mirrors webapp | Content |
|---|---|---|
| **1 Bridge** | Bridge | chain list with `SRC`/`DST` markers, amount + recipient inputs, balance/liquidity readout, submit, live progress log |
| **2 Pipeline** | Pipeline | Detected / Finalized / Verified / Relayed columns, Failed section |
| **3 Explorer** | Explorer | sortable, filterable table of all transfers with detail popup |
| **4 Config** | — | edit effective `config.env` values, mask/reveal signing keys, and save with `s` |

**Keys**

- Global: `1`/`2`/`3`/`4` or `Tab` switch view · `r` refresh now · `q` quit
- Bridge: `↑`/`↓` field · `←`/`→` pick chain (on the chain fields) ·
  `space` swap SRC/DST · `Enter` next field / submit
- Pipeline: `←`/`→` column · `↑`/`↓` card · `Enter` details
- Explorer: `↑`/`↓`/`PgUp`/`PgDn` rows · `Enter` details · `/` search ·
  `f` cycle status filter · `s` cycle sort field · `o` flip sort order
- Config: `↑`/`↓` field · `Enter` edit · `s` save · `v` show/hide signing keys
- Detail popup: `Esc` close (shows explorer URLs for both ends)

The recipient auto-fills from `ASI_BRIDGE_RECIPIENT` when configured. When it
is unset, the app uses your own address on EVM or ASI destinations when it can
be derived from a configured signing key.

## CLI

```bash
# list transfers (in-flight + relayed), newest first
asi-bridge txs
asi-bridge txs -s verified --from sepolia --to asi -n 20
asi-bridge txs --relayed              # only completed

# one transfer by tracking hash; --watch polls every 10s until done/failed
asi-bridge tx 0x7e3c407a…b2efe00 --watch

# balances / liquidity
asi-bridge balance sepolia            # uses your key's address
asi-bridge balance asi -a 1111AtahZee…   # or any address
asi-bridge liquidity                  # totalLocked per chain = max bridgeable in

# bridge (asks for confirmation unless -y)
asi-bridge bridge -f asi -t sepolia -a 666 -r 0x2C78… --watch
```

Example output:

```
$ asi-bridge tx 0x7e3c407a1e…5b2efe00
status:       ✔ relayed
route:        ASI Chain → Sepolia
amount:       666 ASI
recipient:    0x2C782Ff848163Bfc11127Dd2C731fC5e2Bc04d79
dst tx:       0x1fdda312df9f28b4…4ee76543ba
dst explorer: https://sepolia.etherscan.io/tx/0x1fdda312…
lock→relayed: 40s
```

## Configuration

Settings are read from **environment variables**, falling back to
**`~/.config/asi-bridge/config.env`** (or
`$XDG_CONFIG_HOME/asi-bridge/config.env`). Copy the example and keep it
private:

```bash
mkdir -p ~/.config/asi-bridge
cp config.env.example ~/.config/asi-bridge/config.env
chmod 600 ~/.config/asi-bridge/config.env
```

The file uses `KEY=VALUE` lines (`#` comments; an optional `export ` prefix
is allowed so the same file can be `source`d from a shell). `asi-bridge
chains` shows whether the file was found and which keys are set.

### Signing keys (only needed to send — tracking works without them)

| Variable | Used for |
|---|---|
| `ASI_BRIDGE_EVM_KEY` | hex private key for Sepolia / Base Sepolia locks (account needs ASI + a little testnet ETH for gas) |
| `ASI_BRIDGE_ASI_KEY` | hex secp256k1 key for ASI Chain deploys (same key as the webapp key panel; check the derived REV address with `asi-bridge balance asi`) |
| `ASI_BRIDGE_RECIPIENT` | initial receiving address preloaded in the Bridge pane; must match the selected destination chain |

### Endpoints & contracts

Defaults target the live testnet deployment (verified against what the
oracle actually watches — note the webapp's `.env` is partly stale):

| Variable | Default |
|---|---|
| `ASI_BRIDGE_API_URL` | `http://3.238.228.209:3001` |
| `ASI_VALIDATOR_URL` / `ASI_OBSERVER_URL` | `http://202.181.159.96:40413` / `…:40453` |
| `ASI_BRIDGE_URI` | `rho:id:rwmk8ohdbenaqayumpusyqycb6sqgepuyxk7kq4doirdhyoq6mtzyc` |
| `ASI_SHARD_ID` | `root` |
| `SEPOLIA_RPC_URL` / `SEPOLIA_BRIDGE_ADDRESS` / `SEPOLIA_TOKEN_ADDRESS` | drpc / `0x8F8dC06F…B27E5` / `0x405d7392…7e512` |
| `BASE_SEPOLIA_RPC_URL` / `BASE_SEPOLIA_BRIDGE_ADDRESS` / `BASE_SEPOLIA_TOKEN_ADDRESS` | base.org / `0x1Fe39Cc2…56945` / `0x26495582…Bb37A` |
| `FETCHHUB_DORADO_BRIDGE_ADDRESS` / `CARDANO_PREPROD_BRIDGE_ADDRESS` | display only |

## How a transfer works

1. **Lock** on the source chain (this client, for EVM/ASI sources):
   - EVM: check `allowedDestinations(destChainId)` → `approve` if the
     allowance is short → `lock(amount, recipient, destChainId)`.
   - ASI: one Rholang deploy that resolves the bridge from the registry and
     calls `bridge!("lock", (fromAddr, amount, recipient, destChainId), …)`.
2. The oracle **watcher** detects the lock; **finalizer** waits for source
   finality; **verifiers** (2-of-3) sign proofs; the **relayer** submits the
   unlock on the destination chain.
3. **Track** via the REST API. The tracking key is the bridge-internal hash
   printed by `bridge` — the `Locked` event's `txHash` on EVM sources,
   `keccak256(deploy signature)` on ASI — **not** the L1 transaction hash.
   Completion = the row moves to `/api/v1/relayed`.

Amounts use the bridge's shared **8-decimal** precision (max 8 dp input);
EVM locks rescale to 18 decimals with no dust. Before locking, the client
checks your balance and warns if the amount exceeds the destination's
`totalLocked` liquidity (the unlockable pool).

Sending **from** FetchHub Dorado or Cardano Preprod needs a browser wallet
(Keplr / CIP-30) — use the webapp for those; this client still tracks them
and accepts them as destinations.

## Architecture

```
src/
├── main.rs        clap commands → cli / tui
├── config.rs      chain registry, env + config-file settings
├── api.rs         REST client (/api/v1/messages, /relayed, /status)
├── amount.rs      u128 base-unit math, 8-decimal shared precision
├── evm.rs         alloy: approve/lock, Locked event, balances, totalLocked
├── asi.rs         RNode HTTP client + deploy signer (protobuf → blake2b-256
│                  → secp256k1 DER), explore-deploy reads, bridge lock term
├── bridge_op.rs   chain-agnostic lock orchestration + validation
├── cli.rs         command implementations
└── tui/           ratatui app (mod.rs: state/events, ui.rs: rendering)
```

The ASI deploy signer is verified **byte-for-byte** against the webapp's JS
implementation (elliptic/blakejs) — see the `matches_webapp_signing` test.
Run tests with `cargo test`.

## Troubleshooting

- **`tx` says "not indexed yet"** right after locking — normal; the watcher
  polls the source chain every ~30 s. Use `--watch`.
- **Explorer shows an odd/unresolvable src tx for EVM sources** — EVM rows
  are keyed by the internal hash; the client automatically prefers
  `params.logTxHash` (the real L1 hash) for display and explorer links.
- **ASI reads return empty** — the ASI devnet resets occasionally; make
  sure `ASI_BRIDGE_URI` matches the currently deployed bridge (old API rows
  may reference a stale URI).
- **`lock` reverts with no allowance error text** — the token uses custom
  errors; re-run, the client pre-checks balance/allowance and prints the
  reason.
