//! EVM lock path via alloy: approve (if needed) → Bridge.lock → parse the
//! Locked event for the bridge-internal tracking txHash.

use anyhow::{anyhow, bail, Context, Result};

use alloy::network::EthereumWallet;
use alloy::primitives::{Address, U256};
use alloy::providers::{Provider, ProviderBuilder};
use alloy::signers::local::PrivateKeySigner;
use alloy::sol;

use crate::config::Chain;

const RPC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
const RECEIPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

sol! {
    #[sol(rpc)]
    contract Bridge {
        event Locked(
            address indexed user,
            string recipient,
            uint256 amount,
            bytes32 indexed txHash,
            uint256 indexed nonce,
            uint256 destChainId
        );
        function lock(uint256 amount, string calldata recipient, uint256 destChainId) external;
        function totalLocked() external view returns (uint256);
        function token() external view returns (address);
        function allowedDestinations(uint256 destChainId) external view returns (bool);
    }

    #[sol(rpc)]
    contract Erc20 {
        function approve(address spender, uint256 value) external returns (bool);
        function balanceOf(address account) external view returns (uint256);
        function allowance(address owner, address spender) external view returns (uint256);
        function decimals() external view returns (uint8);
        function symbol() external view returns (string);
    }
}

#[derive(Debug, Clone)]
pub struct LockResult {
    /// On-chain transaction hash of the lock.
    pub eth_tx_hash: String,
    /// Bridge-internal tracking key (Locked.txHash) — poll the API with this.
    pub tracking_hash: Option<String>,
    pub nonce: Option<String>,
    pub block_number: Option<u64>,
}

fn addresses(chain: &Chain) -> Result<(String, Address, Address)> {
    let rpc = chain
        .rpc_url
        .clone()
        .ok_or_else(|| anyhow!("{} has no RPC URL", chain.label))?;
    let bridge: Address = chain
        .bridge_address
        .as_deref()
        .ok_or_else(|| anyhow!("{} has no bridge address", chain.label))?
        .parse()
        .context("bridge address")?;
    let token: Address = chain
        .token_address
        .as_deref()
        .ok_or_else(|| anyhow!("{} has no token address", chain.label))?
        .parse()
        .context("token address")?;
    Ok((rpc, bridge, token))
}

pub fn signer_address(private_key: &str) -> Result<Address> {
    let signer: PrivateKeySigner = private_key
        .trim()
        .trim_start_matches("0x")
        .parse()
        .context("invalid EVM private key")?;
    Ok(signer.address())
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ChainReadiness {
    pub chain_id: u64,
    pub bridge: String,
    pub token: String,
    pub token_decimals: u8,
}

/// Validate network identity and contract relationships before attaching a
/// signer to the provider.
pub async fn validate_chain(chain: &Chain) -> Result<ChainReadiness> {
    let (rpc, bridge_addr, token_addr) = addresses(chain)?;
    let provider = ProviderBuilder::new().connect_http(rpc.parse().context("RPC URL")?);
    let rpc_chain_id = tokio::time::timeout(RPC_TIMEOUT, provider.get_chain_id())
        .await
        .context("eth_chainId timed out")??;
    if rpc_chain_id != chain.route_id {
        bail!(
            "{} RPC is on chain {}, expected {}",
            chain.label,
            rpc_chain_id,
            chain.route_id
        );
    }
    let bridge_code = tokio::time::timeout(RPC_TIMEOUT, provider.get_code_at(bridge_addr))
        .await
        .context("bridge eth_getCode timed out")??;
    if bridge_code.is_empty() {
        bail!(
            "no contract code at configured {} bridge {}",
            chain.label,
            bridge_addr
        );
    }
    let token_code = tokio::time::timeout(RPC_TIMEOUT, provider.get_code_at(token_addr))
        .await
        .context("token eth_getCode timed out")??;
    if token_code.is_empty() {
        bail!(
            "no contract code at configured {} token {}",
            chain.label,
            token_addr
        );
    }

    let bridge = Bridge::new(bridge_addr, &provider);
    let token = Erc20::new(token_addr, &provider);
    let on_chain_token = tokio::time::timeout(RPC_TIMEOUT, bridge.token().call())
        .await
        .context("bridge token() timed out")??;
    if on_chain_token != token_addr {
        bail!(
            "{} bridge token mismatch: configured {}, contract reports {}",
            chain.label,
            token_addr,
            on_chain_token
        );
    }
    let decimals = tokio::time::timeout(RPC_TIMEOUT, token.decimals().call())
        .await
        .context("token decimals() timed out")??;
    if u32::from(decimals) != chain.decimals {
        bail!(
            "{} token decimal mismatch: configured {}, contract reports {}",
            chain.label,
            chain.decimals,
            decimals
        );
    }
    Ok(ChainReadiness {
        chain_id: rpc_chain_id,
        bridge: bridge_addr.to_string(),
        token: token_addr.to_string(),
        token_decimals: decimals,
    })
}

pub async fn total_locked(chain: &Chain) -> Result<u128> {
    let (rpc, bridge_addr, _) = addresses(chain)?;
    let provider = ProviderBuilder::new().connect_http(rpc.parse()?);
    let bridge = Bridge::new(bridge_addr, &provider);
    let v = tokio::time::timeout(RPC_TIMEOUT, bridge.totalLocked().call())
        .await
        .context("totalLocked timed out")??;
    u256_to_u128(v)
}

pub async fn token_balance(chain: &Chain, holder: Address) -> Result<u128> {
    let (rpc, _, token_addr) = addresses(chain)?;
    let provider = ProviderBuilder::new().connect_http(rpc.parse()?);
    let token = Erc20::new(token_addr, &provider);
    let v = tokio::time::timeout(RPC_TIMEOUT, token.balanceOf(holder).call())
        .await
        .context("balanceOf timed out")??;
    u256_to_u128(v)
}

fn u256_to_u128(value: U256) -> Result<u128> {
    value
        .try_into()
        .map_err(|_| anyhow!("EVM value exceeds the client's u128 amount range"))
}

/// Approve (when allowance is short) and lock `amount` (source-chain base
/// units) toward `dest_chain_id`. `progress` receives human-readable steps.
pub async fn lock(
    chain: &Chain,
    private_key: &str,
    amount: u128,
    recipient: &str,
    dest_chain_id: u64,
    progress: Option<tokio::sync::mpsc::UnboundedSender<String>>,
) -> Result<LockResult> {
    let say = |msg: String| {
        if let Some(tx) = &progress {
            let _ = tx.send(msg);
        }
    };
    validate_chain(chain)
        .await
        .context("EVM configuration preflight")?;
    let (rpc, bridge_addr, token_addr) = addresses(chain)?;
    let signer: PrivateKeySigner = private_key
        .trim()
        .trim_start_matches("0x")
        .parse()
        .context("invalid EVM private key")?;
    let from = signer.address();
    let wallet = EthereumWallet::from(signer);
    let provider = ProviderBuilder::new()
        .wallet(wallet)
        .connect_http(rpc.parse().context("RPC URL")?);

    let bridge = Bridge::new(bridge_addr, &provider);
    let token = Erc20::new(token_addr, &provider);
    let amount_u = U256::from(amount);

    let allowed = tokio::time::timeout(
        RPC_TIMEOUT,
        bridge.allowedDestinations(U256::from(dest_chain_id)).call(),
    )
    .await
    .context("allowedDestinations timed out")?
    .context("allowedDestinations")?;
    if !allowed {
        bail!(
            "destination chain {dest_chain_id} is not allowed by the {} bridge",
            chain.label
        );
    }

    let balance = tokio::time::timeout(RPC_TIMEOUT, token.balanceOf(from).call())
        .await
        .context("balanceOf timed out")?
        .context("balanceOf")?;
    if balance < amount_u {
        bail!(
            "insufficient balance on {}: have {}, need {}",
            chain.label,
            crate::amount::format_amount(u256_to_u128(balance)?, chain.decimals),
            crate::amount::format_amount(amount, chain.decimals),
        );
    }

    let allowance = tokio::time::timeout(RPC_TIMEOUT, token.allowance(from, bridge_addr).call())
        .await
        .context("allowance timed out")?
        .context("allowance")?;
    if allowance < amount_u {
        say(format!(
            "approving {} to spend {} base units…",
            bridge_addr, amount
        ));
        let pending =
            tokio::time::timeout(RPC_TIMEOUT, token.approve(bridge_addr, amount_u).send())
                .await
                .context("approve submission timed out")?
                .context("approve")?;
        let receipt = tokio::time::timeout(RECEIPT_TIMEOUT, pending.get_receipt())
            .await
            .context("approve receipt timed out")?
            .context("approve receipt")?;
        if !receipt.status() {
            bail!("approve tx reverted: {}", receipt.transaction_hash);
        }
        say(format!("approve confirmed: {}", receipt.transaction_hash));
    } else {
        say("existing allowance is sufficient, skipping approve".to_string());
    }

    say(format!(
        "sending lock({amount}, {recipient}, {dest_chain_id}) on {}…",
        chain.label
    ));
    let pending = tokio::time::timeout(
        RPC_TIMEOUT,
        bridge
            .lock(amount_u, recipient.to_string(), U256::from(dest_chain_id))
            .send(),
    )
    .await
    .context("lock submission timed out")?
    .context("lock")?;
    let receipt = tokio::time::timeout(RECEIPT_TIMEOUT, pending.get_receipt())
        .await
        .context("lock receipt timed out")?
        .context("lock receipt")?;
    if !receipt.status() {
        bail!("lock tx reverted: {}", receipt.transaction_hash);
    }

    let mut tracking = None;
    let mut nonce = None;
    for log in receipt.inner.logs() {
        if log.address() != bridge_addr {
            continue;
        }
        if let Ok(ev) = log.log_decode::<Bridge::Locked>() {
            if ev.inner.user != from
                || ev.inner.recipient != recipient
                || ev.inner.amount != amount_u
                || ev.inner.destChainId != U256::from(dest_chain_id)
            {
                continue;
            }
            tracking = Some(format!("{}", ev.inner.txHash));
            nonce = Some(ev.inner.nonce.to_string());
        }
    }
    say(format!("lock confirmed: {}", receipt.transaction_hash));

    if tracking.is_none() {
        bail!(
            "lock transaction {} succeeded but emitted no matching Locked event; verify the transaction before retrying",
            receipt.transaction_hash
        );
    }

    let _ = provider; // keep provider alive to end of scope
    Ok(LockResult {
        eth_tx_hash: format!("{}", receipt.transaction_hash),
        tracking_hash: tracking,
        nonce,
        block_number: receipt.block_number,
    })
}
