//! Plain CLI command implementations (non-TUI).

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde::Serialize;

use crate::amount::{format_amount, rescale};
use crate::api::{ApiClient, BridgeMessage};
use crate::asi::{AsiClient, AsiKey};
use crate::bridge_op;
use crate::config::{ChainKind, Config, SHARED_DECIMALS};
use crate::evm;

fn short(s: &str, n: usize) -> String {
    let characters: Vec<char> = s.chars().collect();
    if characters.len() <= n {
        s.to_string()
    } else {
        let head: String = characters[..n.saturating_sub(7)].iter().collect();
        let tail: String = characters[characters.len() - 6..].iter().collect();
        format!("{head}…{tail}")
    }
}

fn status_icon(status: &str) -> &'static str {
    match status {
        "relayed" => "✔",
        s if s.ends_with("_failed") => "✘",
        _ => "…",
    }
}

pub fn print_chains(cfg: &Config) {
    println!(
        "{:<16} {:<9} {:>9}  {:<4} {:<5} {:<8} bridge",
        "chain", "kind", "route id", "dec", "send", "config"
    );
    for c in &cfg.chains {
        let keys: &[&str] = if c.kind == ChainKind::Asi {
            &["ASI_VALIDATOR_URL", "ASI_OBSERVER_URL", "ASI_BRIDGE_URI"]
        } else {
            c.config_keys()
        };
        let readiness = if keys.is_empty() {
            "n/a"
        } else if keys.iter().all(|key| cfg.source(key).is_explicit()) {
            "ready"
        } else {
            "missing"
        };
        println!(
            "{:<16} {:<9} {:>9}  {:<4} {:<5} {:<8} {}",
            c.key,
            c.kind.as_str(),
            c.route_id,
            c.decimals,
            if c.can_send { "yes" } else { "no" },
            readiness,
            c.bridge_address
                .as_deref()
                .unwrap_or(if c.kind == ChainKind::Asi {
                    "(rholang registry uri)"
                } else {
                    "-"
                }),
        );
    }
    println!("\nAPI: {}", cfg.api_url);
    println!(
        "ASI bridge URI: {}",
        cfg.asi_bridge_uri.as_deref().unwrap_or("(not configured)")
    );
    if let Some(path) = crate::config::config_file_path() {
        let state = if path.exists() { "loaded" } else { "not found" };
        println!("config file: {} ({state})", path.display());
    }
    println!(
        "keys: evm {}  asi {}",
        if cfg.evm_key().is_some() {
            "set"
        } else {
            "unset"
        },
        if cfg.asi_key().is_some() {
            "set"
        } else {
            "unset"
        },
    );
    println!("configuration sources:");
    for key in [
        "ASI_BRIDGE_API_URL",
        "ASI_VALIDATOR_URL",
        "ASI_OBSERVER_URL",
        "ASI_BRIDGE_URI",
        "ASI_SHARD_ID",
        "ASI_BRIDGE_RECIPIENT",
        "ASI_BRIDGE_EVM_KEY",
        "ASI_BRIDGE_ASI_KEY",
        "SEPOLIA_RPC_URL",
        "SEPOLIA_BRIDGE_ADDRESS",
        "SEPOLIA_TOKEN_ADDRESS",
        "BASE_SEPOLIA_RPC_URL",
        "BASE_SEPOLIA_BRIDGE_ADDRESS",
        "BASE_SEPOLIA_TOKEN_ADDRESS",
        "FETCHHUB_DORADO_BRIDGE_ADDRESS",
        "CARDANO_PREPROD_BRIDGE_ADDRESS",
    ] {
        println!("  {key:<38} {}", cfg.source(key).as_str());
    }
}

pub async fn cmd_status(cfg: &Config) -> Result<()> {
    let api = ApiClient::new(&cfg.api_url)?;
    let s = api.status().await?;
    println!("bridge API: {}", cfg.api_url);
    println!("  in-flight messages: {}", s.messages.total);
    for (status, count) in &s.messages.by_status {
        println!("    {status:<16} {count}");
    }
    println!("  proofs:  {}", s.proofs.total);
    println!("  relayed: {}", s.relayed.total);
    Ok(())
}

fn print_message_row(cfg: &Config, m: &BridgeMessage) {
    let time = m
        .timestamp()
        .map(|t| t.format("%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "?".into());
    println!(
        "{} {:<16} {:<15} → {:<15} {:>16}  {}  {}",
        status_icon(m.effective_status()),
        m.effective_status(),
        cfg.chain_name(&m.source_chain),
        cfg.chain_name(&m.destination_chain),
        m.amount_display(cfg),
        time,
        short(m.display_src_tx(), 20),
    );
}

pub async fn cmd_txs(
    cfg: &Config,
    status: Option<String>,
    source: Option<String>,
    dest: Option<String>,
    limit: u32,
    relayed_only: bool,
    inflight_only: bool,
) -> Result<()> {
    if !(1..=10_000).contains(&limit) {
        bail!("--limit must be between 1 and 10000");
    }
    let api = ApiClient::new(&cfg.api_url)?;
    let to_route = |v: Option<String>| -> Result<Option<String>> {
        v.map(|s| {
            cfg.chain(&s)
                .map(|c| c.route_id.to_string())
                .ok_or_else(|| anyhow!("unknown chain: {s}"))
        })
        .transpose()
    };
    let source = to_route(source)?;
    let dest = to_route(dest)?;

    let mut msgs: Vec<BridgeMessage> = Vec::new();
    if !relayed_only {
        msgs.extend(
            api.messages_up_to(status.as_deref(), source.as_deref(), dest.as_deref(), limit)
                .await?,
        );
    }
    if !inflight_only && status.as_deref().is_none_or(|s| s == "relayed") {
        let relayed = api
            .relayed_up_to(source.as_deref(), dest.as_deref(), limit)
            .await?;
        msgs = crate::api::deduplicate_messages(msgs, relayed);
    }
    msgs.sort_by_key(|message| std::cmp::Reverse(message.timestamp()));
    msgs.truncate(limit as usize);

    if msgs.is_empty() {
        println!("no transactions found");
        return Ok(());
    }
    for m in &msgs {
        print_message_row(cfg, m);
    }
    println!("\n{} transaction(s)", msgs.len());
    Ok(())
}

pub fn print_message_detail(cfg: &Config, m: &BridgeMessage) {
    println!(
        "status:       {} {}",
        status_icon(m.effective_status()),
        m.effective_status()
    );
    println!(
        "route:        {} → {}",
        cfg.chain_name(&m.source_chain),
        cfg.chain_name(&m.destination_chain)
    );
    println!("amount:       {}", m.amount_display(cfg));
    println!("recipient:    {}", m.recipient());
    if !m.nonce().is_empty() {
        println!("nonce:        {}", m.nonce());
    }
    println!("tracking key: {}", m.source_tx_hash);
    let src_tx = m.display_src_tx();
    if src_tx != m.source_tx_hash {
        println!("src tx:       {}", src_tx);
    }
    if let Some(c) = cfg.chain_by_route(&m.source_chain) {
        if let Some(url) = c.tx_url(src_tx) {
            println!("src explorer: {}", url);
        }
    }
    if let Some(rt) = &m.relay_tx_hash {
        println!("dst tx:       {}", rt);
        if let Some(c) = cfg.chain_by_route(&m.destination_chain) {
            if let Some(url) = c.tx_url(rt) {
                println!("dst explorer: {}", url);
            }
        }
    }
    if !m.block_number().is_empty() {
        println!("src block:    {}", m.block_number());
    }
    if let Some(pc) = m.proof_count {
        println!("proofs:       {}", pc);
    }
    if m.retry_count > 0 {
        println!("retries:      {}", m.retry_count);
    }
    if let Some(e) = &m.last_error {
        println!("last error:   {}", e);
    }
    if let Some(t) = m.timestamp() {
        println!("detected:     {}", t.format("%Y-%m-%d %H:%M:%S UTC"));
    }
    if let Some(d) = m.relay_duration() {
        if m.relayed {
            println!("lock→relayed: {}s", d.as_secs());
        }
    }
}

pub async fn cmd_tx(cfg: &Config, hash: &str, watch: bool) -> Result<()> {
    let api = ApiClient::new(&cfg.api_url)?;
    loop {
        match api.message(hash).await? {
            Some(m) => {
                print_message_detail(cfg, &m);
                if !watch || m.relayed || m.is_failed() {
                    return Ok(());
                }
            }
            None => {
                println!("not indexed yet (watcher hasn't seen it — normal right after locking)");
                if !watch {
                    return Ok(());
                }
            }
        }
        println!("--- polling again in 10s (Ctrl-C to stop) ---");
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

pub async fn cmd_balance(cfg: &Config, chain_key: &str, address: Option<String>) -> Result<()> {
    let chain = cfg
        .chain(chain_key)
        .ok_or_else(|| anyhow!("unknown chain: {chain_key}"))?;
    match chain.kind {
        ChainKind::Evm => {
            let addr = match address {
                Some(a) => a.parse()?,
                None => evm::signer_address(
                    cfg.evm_key()
                        .ok_or_else(|| anyhow!("pass --address or set ASI_BRIDGE_EVM_KEY"))?,
                )?,
            };
            let raw = evm::token_balance(chain, addr).await?;
            println!(
                "{} ASI on {} ({})",
                format_amount(raw, chain.decimals),
                chain.label,
                addr
            );
        }
        ChainKind::Asi => {
            let rev = match address {
                Some(a) => a,
                None => {
                    let key = AsiKey::from_hex(
                        cfg.asi_key()
                            .ok_or_else(|| anyhow!("pass --address or set ASI_BRIDGE_ASI_KEY"))?,
                    )?;
                    key.rev_address
                }
            };
            bridge_op::validate_recipient(chain, &rev)?;
            let (validator, observer, _) = cfg.asi_runtime()?;
            let client = AsiClient::new(validator, observer, &cfg.asi_shard_id)?;
            let raw = client.balance(&rev).await?;
            println!(
                "{} ASI on {} ({})",
                format_amount(raw, chain.decimals),
                chain.label,
                rev
            );
        }
        _ => {
            return Err(anyhow!(
                "balance queries for {} are not supported here",
                chain.label
            ));
        }
    }
    Ok(())
}

pub async fn cmd_liquidity(cfg: &Config) -> Result<()> {
    println!("destination liquidity (totalLocked, caps what you can bridge in):");
    for chain in &cfg.chains {
        let res = bridge_op::dest_liquidity_shared(cfg, chain).await;
        let text = match res {
            Ok(Some(v)) => format!("{} ASI", format_amount(v, SHARED_DECIMALS)),
            Ok(None) => "n/a (not queryable from this client)".into(),
            Err(e) => format!("error: {e}"),
        };
        println!("  {:<16} {}", chain.label, text);
    }
    Ok(())
}

pub struct BridgeArgs<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub amount: &'a str,
    pub recipient: Option<String>,
    pub watch: bool,
    pub assume_yes: bool,
    pub allow_unchecked_liquidity: bool,
}

pub async fn cmd_bridge(cfg: &Config, args: BridgeArgs<'_>) -> Result<()> {
    let BridgeArgs {
        from,
        to,
        amount,
        recipient,
        watch,
        assume_yes,
        allow_unchecked_liquidity,
    } = args;
    let source = cfg
        .chain(from)
        .ok_or_else(|| anyhow!("unknown source chain: {from}"))?;
    let dest = cfg
        .chain(to)
        .ok_or_else(|| anyhow!("unknown destination chain: {to}"))?;
    if source.route_id == dest.route_id {
        bail!("source and destination must differ");
    }
    if !source.can_send {
        bail!(
            "bridging from {} requires a wallet extension; use the webapp",
            source.label
        );
    }
    bridge_op::validate_source_config(cfg, source)?;

    // Default the recipient to our own address on the destination chain.
    let recipient =
        match recipient {
            Some(r) => r,
            None => match dest.kind {
                ChainKind::Evm => evm::signer_address(cfg.evm_key().ok_or_else(|| {
                    anyhow!("no --recipient given and ASI_BRIDGE_EVM_KEY not set")
                })?)?
                .to_string(),
                ChainKind::Asi => {
                    AsiKey::from_hex(cfg.asi_key().ok_or_else(|| {
                        anyhow!("no --recipient given and ASI_BRIDGE_ASI_KEY not set")
                    })?)?
                    .rev_address
                }
                _ => {
                    return Err(anyhow!(
                        "--recipient is required for {} destinations",
                        dest.label
                    ))
                }
            },
        };

    bridge_op::validate_recipient(dest, &recipient)?;
    let (shared_amount, _) = bridge_op::parse_native_amount(source, amount)?;
    println!(
        "bridge {} ASI  {} → {}  recipient {}",
        format_amount(shared_amount, SHARED_DECIMALS),
        source.label,
        dest.label,
        recipient
    );
    if !assume_yes {
        eprint!("proceed? [y/N] ");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !matches!(line.trim(), "y" | "Y" | "yes") {
            println!("aborted");
            return Ok(());
        }
    }

    let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let printer = tokio::spawn(async move {
        while let Some(line) = prx.recv().await {
            println!("  · {line}");
        }
    });
    let outcome = bridge_op::submit_lock(
        cfg,
        source,
        dest,
        amount,
        &recipient,
        allow_unchecked_liquidity,
        Some(ptx),
    )
    .await;
    let _ = printer.await;
    let outcome = outcome?;

    println!("\n{}", outcome.summary);
    if let Some(url) = source.tx_url(&outcome.source_tx) {
        println!("explorer: {url}");
    }
    if let Some(track) = &outcome.tracking_hash {
        println!("track with: asi-bridge tx {track} --watch");
        if watch {
            println!();
            cmd_tx(cfg, track, true).await?;
        }
    }
    Ok(())
}

/// Rescale helper used by TUI too: EVM native → shared for display.
pub fn shared_display(raw: u128, decimals: u32) -> Result<String> {
    let shared = rescale(raw, decimals, SHARED_DECIMALS)
        .ok_or_else(|| anyhow!("amount exceeds the client display range"))?;
    Ok(format_amount(shared, SHARED_DECIMALS))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum CheckStatus {
    Pass,
    Fail,
    Skip,
}

#[derive(Debug, Serialize)]
struct DoctorCheck {
    name: String,
    status: CheckStatus,
    detail: String,
}

#[derive(Debug, Serialize)]
struct DoctorReport {
    ok: bool,
    checks: Vec<DoctorCheck>,
}

pub async fn cmd_doctor(cfg: &Config, json_output: bool) -> Result<()> {
    let mut checks = Vec::new();
    let mut api_ok = false;
    let api_status = match ApiClient::new(&cfg.api_url) {
        Ok(api) => api.status().await,
        Err(error) => Err(error),
    };
    match api_status {
        Ok(status) => {
            api_ok = true;
            checks.push(DoctorCheck {
                name: "bridge_api".into(),
                status: CheckStatus::Pass,
                detail: format!(
                    "{} reachable ({} in-flight, {} relayed; source={})",
                    cfg.api_url,
                    status.messages.total,
                    status.relayed.total,
                    cfg.source("ASI_BRIDGE_API_URL").as_str()
                ),
            });
        }
        Err(error) => checks.push(DoctorCheck {
            name: "bridge_api".into(),
            status: CheckStatus::Fail,
            detail: format!("{}: {error:#}", cfg.api_url),
        }),
    }

    let mut ready_routes = 0usize;
    let asi_runtime_keys = ["ASI_VALIDATOR_URL", "ASI_OBSERVER_URL", "ASI_BRIDGE_URI"];
    let missing_asi: Vec<_> = asi_runtime_keys
        .iter()
        .filter(|key| !cfg.source(key).is_explicit())
        .copied()
        .collect();
    let asi_key_configured = cfg.asi_key().is_some();
    if missing_asi.len() == asi_runtime_keys.len() && !asi_key_configured {
        checks.push(DoctorCheck {
            name: "asi_send".into(),
            status: CheckStatus::Skip,
            detail: "ASI sending route is not configured".into(),
        });
    } else if !missing_asi.is_empty() {
        checks.push(DoctorCheck {
            name: "asi_send".into(),
            status: CheckStatus::Fail,
            detail: format!("partially configured; missing {}", missing_asi.join(", ")),
        });
    } else {
        match cfg.asi_runtime() {
            Ok((validator, observer, bridge_uri)) => {
                let result = async {
                    crate::asi::validate_bridge_uri(bridge_uri)?;
                    let client = AsiClient::new(validator, observer, &cfg.asi_shard_id)?;
                    let (block, liquidity) = tokio::try_join!(
                        client.latest_block_number(),
                        client.bridge_total_locked(bridge_uri)
                    )?;
                    let key = cfg.asi_key().map(AsiKey::from_hex).transpose()?;
                    Ok::<_, anyhow::Error>((key, block, liquidity))
                }
                .await;
                match result {
                Ok((Some(key), block, liquidity)) => {
                        ready_routes += 1;
                    checks.push(DoctorCheck {
                        name: "asi_send".into(),
                        status: CheckStatus::Pass,
                        detail: format!(
                                "block {block}, liquidity {} ASI, signer {} ({}); sources: {}",
                            format_amount(liquidity, SHARED_DECIMALS),
                            key.rev_address,
                                key.eth_address(),
                                setting_sources(cfg, &[
                                    "ASI_VALIDATOR_URL",
                                    "ASI_OBSERVER_URL",
                                    "ASI_BRIDGE_URI",
                                    "ASI_BRIDGE_ASI_KEY",
                                ])
                        ),
                    });
                }
                    Ok((None, block, liquidity)) => checks.push(DoctorCheck {
                        name: "asi_send".into(),
                        status: CheckStatus::Skip,
                        detail: format!(
                            "endpoint/contract checks passed at block {block} with {} ASI liquidity; ASI_BRIDGE_ASI_KEY is unset",
                            format_amount(liquidity, SHARED_DECIMALS)
                        ),
                    }),
                Err(error) => checks.push(DoctorCheck {
                    name: "asi_send".into(),
                    status: CheckStatus::Fail,
                    detail: format!("{error:#}"),
                }),
            }
            }
            Err(error) => checks.push(DoctorCheck {
                name: "asi_send".into(),
                status: CheckStatus::Fail,
                detail: format!("{error:#}"),
            }),
        }
    }

    for chain in cfg
        .chains
        .iter()
        .filter(|chain| chain.kind == ChainKind::Evm)
    {
        let missing: Vec<_> = chain
            .config_keys()
            .iter()
            .filter(|key| !cfg.source(key).is_explicit())
            .copied()
            .collect();
        if missing.len() == chain.config_keys().len() && cfg.evm_key().is_none() {
            checks.push(DoctorCheck {
                name: format!("{}_send", chain.key),
                status: CheckStatus::Skip,
                detail: "sending route is not configured".into(),
            });
            continue;
        }
        if !missing.is_empty() {
            checks.push(DoctorCheck {
                name: format!("{}_send", chain.key),
                status: CheckStatus::Fail,
                detail: format!("partially configured; missing {}", missing.join(", ")),
            });
            continue;
        }
        match evm::validate_chain(chain).await {
            Ok(readiness) if cfg.evm_key().is_some() => {
                if let Err(error) = evm::signer_address(cfg.evm_key().unwrap_or_default()) {
                    checks.push(DoctorCheck {
                        name: format!("{}_send", chain.key),
                        status: CheckStatus::Fail,
                        detail: format!("invalid ASI_BRIDGE_EVM_KEY: {error:#}"),
                    });
                    continue;
                }
                ready_routes += 1;
                checks.push(DoctorCheck {
                    name: format!("{}_send", chain.key),
                    status: CheckStatus::Pass,
                    detail: format!(
                        "chain {}, bridge {}, token {}, decimals {}; sources: {}",
                        readiness.chain_id,
                        readiness.bridge,
                        readiness.token,
                        readiness.token_decimals,
                        setting_sources(
                            cfg,
                            &[
                                chain.config_keys()[0],
                                chain.config_keys()[1],
                                chain.config_keys()[2],
                                "ASI_BRIDGE_EVM_KEY",
                            ]
                        )
                    ),
                });
            }
            Ok(readiness) => checks.push(DoctorCheck {
                name: format!("{}_send", chain.key),
                status: CheckStatus::Skip,
                detail: format!(
                    "contract checks passed (chain {}, token {}, decimals {}); ASI_BRIDGE_EVM_KEY is unset",
                    readiness.chain_id, readiness.token, readiness.token_decimals
                ),
            }),
            Err(error) => checks.push(DoctorCheck {
                name: format!("{}_send", chain.key),
                status: CheckStatus::Fail,
                detail: format!("{error:#}"),
            }),
        }
    }

    let report = DoctorReport {
        ok: api_ok && ready_routes > 0,
        checks,
    };
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        for check in &report.checks {
            let marker = match check.status {
                CheckStatus::Pass => "PASS",
                CheckStatus::Fail => "FAIL",
                CheckStatus::Skip => "SKIP",
            };
            println!("{marker:<4} {:<20} {}", check.name, check.detail);
        }
    }
    if !report.ok {
        bail!("doctor found no fully ready sending route or the bridge API is unavailable");
    }
    Ok(())
}

fn setting_sources(cfg: &Config, keys: &[&str]) -> String {
    keys.iter()
        .map(|key| format!("{key}={}", cfg.source(key).as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}
