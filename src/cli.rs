//! Plain CLI command implementations (non-TUI).

use std::time::Duration;

use anyhow::{anyhow, Result};

use crate::amount::{format_amount, rescale};
use crate::api::{ApiClient, BridgeMessage};
use crate::asi::{AsiClient, AsiKey};
use crate::bridge_op;
use crate::config::{ChainKind, Config, SHARED_DECIMALS};
use crate::evm;

fn short(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        format!("{}…{}", &s[..n.saturating_sub(8)], &s[s.len() - 6..])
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
    println!("{:<16} {:<9} {:>9}  {:<4} {:<5}  bridge", "chain", "kind", "route id", "dec", "send");
    for c in &cfg.chains {
        println!(
            "{:<16} {:<9} {:>9}  {:<4} {:<5}  {}",
            c.key,
            c.kind.as_str(),
            c.route_id,
            c.decimals,
            if c.can_send { "yes" } else { "no" },
            c.bridge_address.as_deref().unwrap_or(if c.kind == ChainKind::Asi { "(rholang registry uri)" } else { "-" }),
        );
    }
    println!("\nAPI: {}", cfg.api_url);
    println!("ASI bridge URI: {}", cfg.asi_bridge_uri);
    if let Some(path) = crate::config::config_file_path() {
        let state = if path.exists() { "loaded" } else { "not found" };
        println!("config file: {} ({state})", path.display());
    }
    println!(
        "keys: evm {}  asi {}",
        if cfg.evm_key().is_some() { "set" } else { "unset" },
        if cfg.asi_key().is_some() { "set" } else { "unset" },
    );
}

pub async fn cmd_status(cfg: &Config) -> Result<()> {
    let api = ApiClient::new(&cfg.api_url);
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
    let api = ApiClient::new(&cfg.api_url);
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
            api.messages(status.as_deref(), source.as_deref(), dest.as_deref(), limit, 0)
                .await?,
        );
    }
    if !inflight_only && status.as_deref().map_or(true, |s| s == "relayed") {
        msgs.extend(api.relayed(source.as_deref(), dest.as_deref(), limit, 0).await?);
    }
    msgs.sort_by(|a, b| b.timestamp().cmp(&a.timestamp()));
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
    println!("status:       {} {}", status_icon(m.effective_status()), m.effective_status());
    println!("route:        {} → {}", cfg.chain_name(&m.source_chain), cfg.chain_name(&m.destination_chain));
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
    let api = ApiClient::new(&cfg.api_url);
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
    let chain = cfg.chain(chain_key).ok_or_else(|| anyhow!("unknown chain: {chain_key}"))?;
    match chain.kind {
        ChainKind::Evm => {
            let addr = match address {
                Some(a) => a.parse()?,
                None => evm::signer_address(
                    &cfg.evm_key().ok_or_else(|| anyhow!("pass --address or set ASI_BRIDGE_EVM_KEY"))?,
                )?,
            };
            let raw = evm::token_balance(chain, addr).await?;
            println!("{} ASI on {} ({})", format_amount(raw, chain.decimals), chain.label, addr);
        }
        ChainKind::Asi => {
            let rev = match address {
                Some(a) => a,
                None => {
                    let key = AsiKey::from_hex(
                        &cfg.asi_key().ok_or_else(|| anyhow!("pass --address or set ASI_BRIDGE_ASI_KEY"))?,
                    )?;
                    key.rev_address
                }
            };
            let client = AsiClient::new(&cfg.asi_validator_url, &cfg.asi_observer_url, &cfg.asi_shard_id);
            let raw = client.balance(&rev).await?;
            println!("{} ASI on {} ({})", format_amount(raw, chain.decimals), chain.label, rev);
        }
        _ => {
            return Err(anyhow!("balance queries for {} are not supported here", chain.label));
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

pub async fn cmd_bridge(
    cfg: &Config,
    from: &str,
    to: &str,
    amount: &str,
    recipient: Option<String>,
    watch: bool,
    assume_yes: bool,
) -> Result<()> {
    let source = cfg.chain(from).ok_or_else(|| anyhow!("unknown source chain: {from}"))?;
    let dest = cfg.chain(to).ok_or_else(|| anyhow!("unknown destination chain: {to}"))?;

    // Default the recipient to our own address on the destination chain.
    let recipient = match recipient {
        Some(r) => r,
        None => match dest.kind {
            ChainKind::Evm => evm::signer_address(
                &cfg.evm_key()
                    .ok_or_else(|| anyhow!("no --recipient given and ASI_BRIDGE_EVM_KEY not set"))?,
            )?
            .to_string(),
            ChainKind::Asi => {
                AsiKey::from_hex(
                    &cfg.asi_key()
                        .ok_or_else(|| anyhow!("no --recipient given and ASI_BRIDGE_ASI_KEY not set"))?,
                )?
                .rev_address
            }
            _ => return Err(anyhow!("--recipient is required for {} destinations", dest.label)),
        },
    };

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
    let outcome = bridge_op::submit_lock(cfg, source, dest, amount, &recipient, Some(ptx)).await;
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
pub fn shared_display(raw: u128, decimals: u32) -> String {
    format_amount(rescale(raw, decimals, SHARED_DECIMALS), SHARED_DECIMALS)
}
