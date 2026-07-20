//! Chain-agnostic bridge lock orchestration shared by the CLI and the TUI.

use alloy::primitives::Address;
use anyhow::{anyhow, bail, Context, Result};
use blake2::digest::consts::U32;
use blake2::{Blake2b, Digest};
use tokio::sync::mpsc::UnboundedSender;

use crate::amount::{format_amount, parse_amount, rescale};
use crate::asi::{self, AsiClient, AsiKey, DeployState};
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
            r.parse::<Address>()
                .map_err(|_| anyhow!("recipient must be a valid EVM address for {}", dest.label))?;
        }
        ChainKind::Asi => {
            let decoded = bs58::decode(r)
                .into_vec()
                .map_err(|_| anyhow!("recipient must be a valid REV address for {}", dest.label))?;
            if decoded.len() != 40 || decoded[..4] != [0, 0, 0, 0] {
                bail!("recipient must be a REV address (1111…) for {}", dest.label);
            }
            type Blake2b256 = Blake2b<U32>;
            let expected = Blake2b256::digest(&decoded[..36]);
            if decoded[36..] != expected[..4] {
                bail!("recipient has an invalid REV checksum for {}", dest.label);
            }
        }
        ChainKind::Cosmos => {
            let (hrp, data) = bech32::decode(r).map_err(|_| {
                anyhow!(
                    "recipient must be a checksummed fetch address for {}",
                    dest.label
                )
            })?;
            if hrp.as_str() != "fetch" || data.is_empty() {
                bail!("recipient must be a fetch1… address for {}", dest.label);
            }
        }
        ChainKind::Cardano => {
            let (hrp, data) = bech32::decode(r).map_err(|_| {
                anyhow!(
                    "recipient must be a checksummed Cardano testnet address for {}",
                    dest.label
                )
            })?;
            let valid_shape = data.first().is_some_and(|header| match header >> 4 {
                0..=3 => data.len() == 57,
                4 | 5 => data.len() >= 32,
                6 | 7 => data.len() == 29,
                _ => false,
            });
            if hrp.as_str() != "addr_test"
                || !valid_shape
                || data.first().is_none_or(|header| header & 0x0f != 0)
            {
                bail!(
                    "recipient must be an addr_test… preprod address for {}",
                    dest.label
                );
            }
        }
    }
    Ok(())
}

/// Validate all local source-route inputs before showing a confirmation or
/// making destination network requests.
pub fn validate_source_config(cfg: &Config, source: &Chain) -> Result<()> {
    let validate_http_url = |label: &str, value: &str| -> Result<()> {
        let parsed = reqwest::Url::parse(value).with_context(|| format!("invalid {label} URL"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            bail!("{label} URL must use http or https");
        }
        Ok(())
    };
    match source.kind {
        ChainKind::Evm => {
            let key = cfg
                .evm_key()
                .ok_or_else(|| anyhow!("set ASI_BRIDGE_EVM_KEY to bridge from {}", source.label))?;
            evm::signer_address(key)?;
            let rpc_url = source
                .rpc_url
                .as_deref()
                .ok_or_else(|| anyhow!("{} RPC URL is not configured", source.label))?;
            validate_http_url(&format!("{} RPC", source.label), rpc_url)?;
            source
                .bridge_address
                .as_deref()
                .ok_or_else(|| anyhow!("{} bridge address is not configured", source.label))?
                .parse::<Address>()
                .context("bridge address")?;
            source
                .token_address
                .as_deref()
                .ok_or_else(|| anyhow!("{} token address is not configured", source.label))?
                .parse::<Address>()
                .context("token address")?;
        }
        ChainKind::Asi => {
            let (validator, observer, bridge_uri) = cfg.asi_runtime()?;
            validate_http_url("ASI validator", validator)?;
            validate_http_url("ASI observer", observer)?;
            asi::validate_bridge_uri(bridge_uri)?;
            AsiKey::from_hex(
                cfg.asi_key()
                    .ok_or_else(|| anyhow!("set ASI_BRIDGE_ASI_KEY to bridge from ASI Chain"))?,
            )?;
        }
        ChainKind::Cosmos | ChainKind::Cardano => {
            bail!(
                "bridging from {} requires a wallet extension; use the webapp",
                source.label
            )
        }
    }
    Ok(())
}

/// Destination liquidity (totalLocked) in shared 8-decimal units.
/// None = not queryable from this client (Cosmos/Cardano).
pub async fn dest_liquidity_shared(cfg: &Config, dest: &Chain) -> Result<Option<u128>> {
    match dest.kind {
        ChainKind::Evm => {
            evm::validate_chain(dest).await?;
            let raw = evm::total_locked(dest).await?;
            Ok(Some(
                rescale(raw, dest.decimals, SHARED_DECIMALS).ok_or_else(|| {
                    anyhow!("{} liquidity exceeds the client amount range", dest.label)
                })?,
            ))
        }
        ChainKind::Asi => {
            let (validator, observer, bridge_uri) = cfg.asi_runtime()?;
            let client = AsiClient::new(validator, observer, &cfg.asi_shard_id)?;
            let raw = client.bridge_total_locked(bridge_uri).await?;
            Ok(Some(
                rescale(raw, dest.decimals, SHARED_DECIMALS).ok_or_else(|| {
                    anyhow!("{} liquidity exceeds the client amount range", dest.label)
                })?,
            ))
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
    let native = rescale(shared, SHARED_DECIMALS, source.decimals)
        .ok_or_else(|| anyhow!("amount is too large for {} base units", source.label))?;
    Ok((shared, native))
}

/// Execute the lock on the source chain. `progress` gets human-readable
/// step lines.
pub async fn submit_lock(
    cfg: &Config,
    source: &Chain,
    dest: &Chain,
    amount_input: &str,
    recipient: &str,
    allow_unchecked_liquidity: bool,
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
    validate_source_config(cfg, source)?;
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
        Ok(None) => say(format!(
            "destination liquidity on {} not queryable — skipping cap check",
            dest.label
        )),
        Err(error) if allow_unchecked_liquidity => {
            say(format!(
                "warning: destination liquidity was not checked: {error}"
            ));
        }
        Err(error) => {
            bail!("destination liquidity check failed: {error}; pass --allow-unchecked-liquidity to override")
        }
    }

    match source.kind {
        ChainKind::Evm => {
            let key = cfg
                .evm_key()
                .ok_or_else(|| anyhow!("set ASI_BRIDGE_EVM_KEY to bridge from {}", source.label))?;
            let res = evm::lock(
                source,
                key,
                native_amount,
                recipient.trim(),
                dest.route_id,
                progress.clone(),
            )
            .await?;
            let summary = format!(
                "locked {} ASI on {} → {} | nonce {} | block {} | lock tx {} | tracking key {}",
                format_amount(shared_amount, SHARED_DECIMALS),
                source.label,
                dest.label,
                res.nonce.as_deref().unwrap_or("?"),
                res.block_number
                    .map(|block| block.to_string())
                    .as_deref()
                    .unwrap_or("?"),
                res.eth_tx_hash,
                res.tracking_hash
                    .as_deref()
                    .unwrap_or("(no Locked event found)")
            );
            Ok(LockOutcome {
                source_tx: res.eth_tx_hash,
                tracking_hash: res.tracking_hash,
                summary,
            })
        }
        ChainKind::Asi => {
            let key_hex = cfg
                .asi_key()
                .ok_or_else(|| anyhow!("set ASI_BRIDGE_ASI_KEY to bridge from ASI Chain"))?;
            let key = AsiKey::from_hex(key_hex)?;
            say(format!(
                "deploying lock from REV address {}",
                key.rev_address
            ));
            let (validator, observer, bridge_uri) = cfg.asi_runtime()?;
            let client = AsiClient::new(validator, observer, &cfg.asi_shard_id)?;
            let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
            let fwd = progress.clone();
            let fwd_task = tokio::spawn(async move {
                while let Some(ev) = prx.recv().await {
                    if let Some(tx) = &fwd {
                        let line = match ev {
                            asi::Progress::Info(s) => s,
                            asi::Progress::Submitted { deploy_id } => {
                                format!("deploy submitted: {deploy_id}")
                            }
                            asi::Progress::Included {
                                block_hash,
                                cost,
                                errored,
                            } => {
                                format!("included in block {block_hash} (cost {cost}, errored: {errored})")
                            }
                            asi::Progress::Result(v) => format!("contract result: {v}"),
                        };
                        let _ = tx.send(line);
                    }
                }
            });
            let outcome = client
                .bridge_lock(
                    bridge_uri,
                    native_amount,
                    recipient.trim(),
                    dest.route_id,
                    &key,
                    Some(ptx),
                )
                .await;
            let _ = fwd_task.await;
            let outcome = outcome?;

            let nonce = match &outcome.state {
                DeployState::Confirmed(result) => {
                    asi::validate_lock_result(result, native_amount, dest.route_id)?
                }
                DeployState::ExecutionFailed(error) => {
                    bail!(
                        "lock deploy {} failed{}",
                        outcome.deploy_id,
                        error
                            .as_ref()
                            .map(|error| format!(": {error}"))
                            .unwrap_or_default()
                    )
                }
                DeployState::SubmittedUnconfirmed => {
                    bail!(
                        "lock deploy was submitted but could not be confirmed (deploy_id={}, block={}); verify it before retrying",
                        outcome.deploy_id,
                        outcome.block_hash.as_deref().unwrap_or("not observed")
                    )
                }
            };
            let tracking = asi::asi_tracking_hash(&outcome.deploy_id).ok();
            let summary = format!(
                "locked {} ASI on ASI Chain → {} | nonce {} | deploy {} | tracking key {}",
                format_amount(shared_amount, SHARED_DECIMALS),
                dest.label,
                nonce,
                outcome.deploy_id,
                tracking.as_deref().unwrap_or("?")
            );
            Ok(LockOutcome {
                source_tx: outcome.deploy_id,
                tracking_hash: tracking,
                summary,
            })
        }
        ChainKind::Cosmos | ChainKind::Cardano => {
            bail!(
                "bridging FROM {} needs a wallet extension — use the webapp; this client can still track those transfers",
                source.label
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn destination(kind: ChainKind) -> Chain {
        Chain {
            key: "test",
            label: "Test destination",
            short: "Test",
            kind,
            route_id: 1,
            decimals: 8,
            explorer: "",
            rpc_url: None,
            bridge_address: None,
            token_address: None,
            can_send: false,
        }
    }

    #[test]
    fn validates_destination_specific_recipient_checksums() {
        assert!(validate_recipient(
            &destination(ChainKind::Evm),
            "0x2C782Ff848163Bfc11127Dd2C731fC5e2Bc04d79",
        )
        .is_ok());
        assert!(validate_recipient(&destination(ChainKind::Evm), "0x1234").is_err());

        let rev = AsiKey::from_hex(&format!("{:064x}", 1))
            .unwrap()
            .rev_address;
        assert!(validate_recipient(&destination(ChainKind::Asi), &rev).is_ok());
        let mut invalid_rev = rev.into_bytes();
        let last = invalid_rev.len() - 1;
        invalid_rev[last] = if invalid_rev[last] == b'1' {
            b'2'
        } else {
            b'1'
        };
        assert!(validate_recipient(
            &destination(ChainKind::Asi),
            std::str::from_utf8(&invalid_rev).unwrap(),
        )
        .is_err());

        assert!(validate_recipient(
            &destination(ChainKind::Cosmos),
            "fetch10egmlmc3j6wygy7qe6zdh4k4pd68gw6sg6kgwjwdntsa4tq9k36s2xrnpz",
        )
        .is_ok());
        assert!(validate_recipient(
            &destination(ChainKind::Cardano),
            "addr_test1wrhfqxewv4uyvw7c4de3amzkrupcuvg2rag83e8y47q5mccnt2ztq",
        )
        .is_ok());
        assert!(validate_recipient(
            &destination(ChainKind::Cardano),
            "addr1wrhfqxewv4uyvw7c4de3amzkrupcuvg2rag83e8y47q5mccnt2ztq",
        )
        .is_err());
    }

    #[test]
    fn native_amount_rejects_zero_precision_and_overflow() {
        let evm = destination(ChainKind::Evm);
        let mut evm = Chain {
            decimals: 18,
            ..evm
        };
        assert_eq!(
            parse_native_amount(&evm, "1.25").unwrap(),
            (125_000_000, 1_250_000_000_000_000_000)
        );
        assert!(parse_native_amount(&evm, "0").is_err());
        assert!(parse_native_amount(&evm, "0.000000001").is_err());
        evm.decimals = 38;
        assert!(parse_native_amount(&evm, "999999999999999999999999999999").is_err());
    }

    #[test]
    fn source_configuration_rejects_unsafe_or_missing_endpoints() {
        let mut cfg = Config::test_config();
        let asi = cfg.chains[0].clone();
        assert!(validate_source_config(&cfg, &asi).is_ok());
        cfg.asi_validator_url = Some("file:///tmp/not-an-rpc".into());
        assert!(validate_source_config(&cfg, &asi).is_err());

        let evm = cfg.chains[1].clone();
        assert!(validate_source_config(&cfg, &evm).is_err());
    }
}
