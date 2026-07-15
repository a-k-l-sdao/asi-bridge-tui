//! Chain-agnostic bridge lock orchestration shared by the CLI and the TUI.

use anyhow::{anyhow, bail, Result};
use tokio::sync::mpsc::UnboundedSender;

use crate::amount::{format_amount, parse_amount, rescale};
use crate::asi::{self, AsiClient, AsiKey};
use crate::config::{Chain, ChainKind, Config, SHARED_DECIMALS};
use crate::evm;

#[derive(Debug, Clone)]
pub struct LockOutcome {
    /// Explorer-resolvable tx hash / deploy id on the source chain.
    pub source_tx: String,
    /// The key to poll `GET /api/v1/messages/:txHash` with.
    pub tracking_hash: Option<String>,
    pub summary: String,
}

pub fn validate_recipient(dest: &Chain, recipient: &str) -> Result<()> {
    let r = recipient.trim();
    if r.is_empty() {
        bail!("recipient is empty");
    }
    match dest.kind {
        ChainKind::Evm => {
            if !(r.len() == 42
                && r.starts_with("0x")
                && r[2..].chars().all(|c| c.is_ascii_hexdigit()))
            {
                bail!("recipient must be a 0x… EVM address for {}", dest.label);
            }
        }
        ChainKind::Asi => {
            if !r.starts_with("1111") || r.len() < 40 || r.len() > 80 || bs58::decode(r).into_vec().is_err() {
                bail!("recipient must be a REV address (1111…) for {}", dest.label);
            }
        }
        ChainKind::Cosmos => {
            if !r.starts_with("fetch1") || r.len() < 39 {
                bail!("recipient must be a fetch1… address for {}", dest.label);
            }
        }
        ChainKind::Cardano => {
            if !(r.starts_with("addr_test1") || r.starts_with("addr1")) {
                bail!("recipient must be an addr…/addr_test… address for {}", dest.label);
            }
        }
    }
    Ok(())
}

/// Destination liquidity (totalLocked) in shared 8-decimal units.
/// None = not queryable from this client (Cosmos/Cardano).
pub async fn dest_liquidity_shared(cfg: &Config, dest: &Chain) -> Result<Option<u128>> {
    match dest.kind {
        ChainKind::Evm => {
            let raw = evm::total_locked(dest).await?;
            Ok(Some(rescale(raw, dest.decimals, SHARED_DECIMALS)))
        }
        ChainKind::Asi => {
            let client = AsiClient::new(&cfg.asi_validator_url, &cfg.asi_observer_url, &cfg.asi_shard_id);
            let raw = client.bridge_total_locked(&cfg.asi_bridge_uri).await?;
            Ok(Some(rescale(raw, dest.decimals, SHARED_DECIMALS)))
        }
        _ => Ok(None),
    }
}

/// Parse a human amount (max 8 dp, the shared precision) and rescale to the
/// source chain's native base units.
pub fn parse_native_amount(source: &Chain, input: &str) -> Result<(u128, u128)> {
    let shared = parse_amount(input, SHARED_DECIMALS)?;
    if shared == 0 {
        bail!("amount must be positive");
    }
    Ok((shared, rescale(shared, SHARED_DECIMALS, source.decimals)))
}

/// Execute the lock on the source chain. `progress` gets human-readable
/// step lines.
pub async fn submit_lock(
    cfg: &Config,
    source: &Chain,
    dest: &Chain,
    amount_input: &str,
    recipient: &str,
    progress: Option<UnboundedSender<String>>,
) -> Result<LockOutcome> {
    let say = |msg: String| {
        if let Some(tx) = &progress {
            let _ = tx.send(msg);
        }
    };
    if source.route_id == dest.route_id {
        bail!("source and destination must differ");
    }
    validate_recipient(dest, recipient)?;
    let (shared_amount, native_amount) = parse_native_amount(source, amount_input)?;

    match dest_liquidity_shared(cfg, dest).await {
        Ok(Some(liq)) => {
            if shared_amount > liq {
                bail!(
                    "amount {} ASI exceeds destination liquidity {} ASI on {}",
                    format_amount(shared_amount, SHARED_DECIMALS),
                    format_amount(liq, SHARED_DECIMALS),
                    dest.label
                );
            }
            say(format!(
                "destination liquidity ok ({} ASI locked on {})",
                format_amount(liq, SHARED_DECIMALS),
                dest.label
            ));
        }
        Ok(None) => say(format!("destination liquidity on {} not queryable — skipping cap check", dest.label)),
        Err(e) => say(format!("warning: could not check destination liquidity: {e}")),
    }

    match source.kind {
        ChainKind::Evm => {
            let key = cfg
                .evm_key()
                .ok_or_else(|| anyhow!("set ASI_BRIDGE_EVM_KEY to bridge from {}", source.label))?;
            let res = evm::lock(source, &key, native_amount, recipient.trim(), dest.route_id, progress.clone()).await?;
            let summary = format!(
                "locked {} ASI on {} → {} | lock tx {} | tracking key {}",
                format_amount(shared_amount, SHARED_DECIMALS),
                source.label,
                dest.label,
                res.eth_tx_hash,
                res.tracking_hash.as_deref().unwrap_or("(no Locked event found)")
            );
            Ok(LockOutcome { source_tx: res.eth_tx_hash, tracking_hash: res.tracking_hash, summary })
        }
        ChainKind::Asi => {
            let key_hex = cfg
                .asi_key()
                .ok_or_else(|| anyhow!("set ASI_BRIDGE_ASI_KEY to bridge from ASI Chain"))?;
            let key = AsiKey::from_hex(&key_hex)?;
            say(format!("deploying lock from REV address {}", key.rev_address));
            let client = AsiClient::new(&cfg.asi_validator_url, &cfg.asi_observer_url, &cfg.asi_shard_id);
            let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
            let fwd = progress.clone();
            let fwd_task = tokio::spawn(async move {
                while let Some(ev) = prx.recv().await {
                    if let Some(tx) = &fwd {
                        let line = match ev {
                            asi::Progress::Info(s) => s,
                            asi::Progress::Submitted { deploy_id } => format!("deploy submitted: {deploy_id}"),
                            asi::Progress::Included { block_hash, cost, errored } => {
                                format!("included in block {block_hash} (cost {cost}, errored: {errored})")
                            }
                            asi::Progress::Result(v) => format!("contract result: {v}"),
                        };
                        let _ = tx.send(line);
                    }
                }
            });
            let outcome = client
                .bridge_lock(&cfg.asi_bridge_uri, native_amount, recipient.trim(), dest.route_id, &key, Some(ptx))
                .await;
            let _ = fwd_task.await;
            let outcome = outcome?;

            if outcome.errored {
                bail!(
                    "lock deploy {} errored{}",
                    outcome.deploy_id,
                    outcome
                        .system_deploy_error
                        .map(|e| format!(": {e}"))
                        .unwrap_or_default()
                );
            }
            if let Some(result) = &outcome.result {
                // bridge returns (false, reason) on rejection
                if let Some(arr) = result.as_array() {
                    if arr.first().and_then(|v| v.as_bool()) == Some(false) {
                        bail!("bridge rejected lock: {}", arr.get(1).cloned().unwrap_or_default());
                    }
                }
            }
            let tracking = asi::asi_tracking_hash(&outcome.deploy_id).ok();
            let summary = format!(
                "locked {} ASI on ASI Chain → {} | deploy {} | tracking key {}",
                format_amount(shared_amount, SHARED_DECIMALS),
                dest.label,
                outcome.deploy_id,
                tracking.as_deref().unwrap_or("?")
            );
            Ok(LockOutcome { source_tx: outcome.deploy_id, tracking_hash: tracking, summary })
        }
        ChainKind::Cosmos | ChainKind::Cardano => {
            bail!(
                "bridging FROM {} needs a wallet extension — use the webapp; this client can still track those transfers",
                source.label
            )
        }
    }
}
