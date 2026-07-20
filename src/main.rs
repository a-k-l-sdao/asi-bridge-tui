//! asi-bridge — CLI + TUI client for the ASI cross-chain bridge.
//!
//! Bridge ASI tokens between chains (EVM + ASI Chain sends; all chains
//! trackable) and follow transfers through the oracle pipeline
//! (detected → finalized → verified → relayed).

mod amount;
mod api;
mod asi;
mod bridge_op;
mod cli;
mod config;
mod evm;
mod tui;

use anyhow::Result;
use clap::{Parser, Subcommand};

use config::Config;

#[derive(Parser)]
#[command(
    name = "asi-bridge",
    version,
    about = "CLI + TUI for the ASI cross-chain bridge",
    long_about = "Bridge ASI tokens between ASI Chain, Sepolia, Base Sepolia, FetchHub Dorado \
and Cardano Preprod, and track transfers through the oracle pipeline.\n\n\
Keys (only needed to send): ASI_BRIDGE_EVM_KEY (hex, EVM chains), \
ASI_BRIDGE_ASI_KEY (hex, ASI Chain).\n\
Signing-route endpoints and contract IDs must be configured explicitly; only the read-only API has a built-in default.\n\n\
Run with no subcommand to open the TUI."
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Open the interactive TUI (default)
    Tui,
    /// Lock tokens on a source chain to bridge them to a destination chain
    Bridge {
        /// Source chain (asi | sepolia | baseSepolia | route id)
        #[arg(long, short = 'f')]
        from: String,
        /// Destination chain (any chain key or route id)
        #[arg(long, short = 't')]
        to: String,
        /// Amount in ASI (max 8 decimal places)
        #[arg(long, short = 'a')]
        amount: String,
        /// Recipient address on the destination chain (defaults to your own
        /// address there when derivable from your keys)
        #[arg(long, short = 'r')]
        recipient: Option<String>,
        /// Keep polling the API until the transfer is relayed
        #[arg(long, short = 'w')]
        watch: bool,
        /// Skip the confirmation prompt
        #[arg(long, short = 'y')]
        yes: bool,
        /// Permit submission when a queryable destination's liquidity check
        /// fails. Required together with --yes for unattended overrides.
        #[arg(long)]
        allow_unchecked_liquidity: bool,
    },
    /// Show one bridge transfer by its tracking hash (Locked event txHash)
    Tx {
        /// Tracking hash (0x…, printed by `bridge`)
        hash: String,
        /// Poll every 10s until relayed or failed
        #[arg(long, short = 'w')]
        watch: bool,
    },
    /// List bridge transfers (in-flight + relayed)
    Txs {
        /// Filter by status (detected|finalized|verified|relayed|…_failed)
        #[arg(long, short = 's')]
        status: Option<String>,
        /// Filter by source chain (key or route id)
        #[arg(long)]
        from: Option<String>,
        /// Filter by destination chain (key or route id)
        #[arg(long)]
        to: Option<String>,
        /// Max rows
        #[arg(long, short = 'n', default_value_t = 50)]
        limit: u32,
        /// Only completed (relayed) transfers
        #[arg(long, conflicts_with = "inflight")]
        relayed: bool,
        /// Only in-flight transfers
        #[arg(long, conflicts_with = "relayed")]
        inflight: bool,
    },
    /// Bridge pipeline counters from the API
    Status,
    /// ASI token balance on a chain (evm/asi)
    Balance {
        /// Chain key (asi | sepolia | baseSepolia)
        chain: String,
        /// Address to query (defaults to the address of your configured key)
        #[arg(long, short = 'a')]
        address: Option<String>,
    },
    /// Destination liquidity (totalLocked) per chain
    Liquidity,
    /// List supported chains and the active configuration
    Chains,
    /// Validate endpoints, contracts, configuration sources, and send readiness
    Doctor {
        /// Emit a machine-readable report
        #[arg(long)]
        json: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let cfg = Config::load()?;
    match args.command.unwrap_or(Command::Tui) {
        Command::Tui => tui::run(cfg).await,
        Command::Bridge {
            from,
            to,
            amount,
            recipient,
            watch,
            yes,
            allow_unchecked_liquidity,
        } => {
            cli::cmd_bridge(
                &cfg,
                cli::BridgeArgs {
                    from: &from,
                    to: &to,
                    amount: &amount,
                    recipient,
                    watch,
                    assume_yes: yes,
                    allow_unchecked_liquidity,
                },
            )
            .await
        }
        Command::Tx { hash, watch } => cli::cmd_tx(&cfg, &hash, watch).await,
        Command::Txs {
            status,
            from,
            to,
            limit,
            relayed,
            inflight,
        } => cli::cmd_txs(&cfg, status, from, to, limit, relayed, inflight).await,
        Command::Status => cli::cmd_status(&cfg).await,
        Command::Balance { chain, address } => cli::cmd_balance(&cfg, &chain, address).await,
        Command::Liquidity => cli::cmd_liquidity(&cfg).await,
        Command::Chains => {
            cli::print_chains(&cfg);
            Ok(())
        }
        Command::Doctor { json } => cli::cmd_doctor(&cfg, json).await,
    }
}
