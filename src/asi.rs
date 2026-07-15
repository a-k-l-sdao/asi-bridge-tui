//! ASI Chain (F1R3FLY / RNode) client: Rholang deploy signing and the
//! bridge lock/read flows. Faithful port of asi-bridge-ui's crypto.ts +
//! rnode.ts.
//!
//! Deploy signing: protobuf-serialize {term=2, timestamp=3, phloPrice=7,
//! phloLimit=8, validAfterBlockNumber=10, shardId=11} → blake2b-256 →
//! secp256k1 canonical DER signature.

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use blake2::digest::consts::U32;
use blake2::{Blake2b, Digest};
use k256::ecdsa::signature::hazmat::PrehashSigner;
use k256::ecdsa::{Signature, SigningKey};
use serde_json::{json, Value};
use sha3::Keccak256;

const BIG_PHLO_LIMIT: u64 = 5_000_000_000;

type Blake2b256 = Blake2b<U32>;

pub struct AsiKey {
    signing: SigningKey,
    /// Uncompressed secp256k1 public key, hex (65 bytes, 0x04-prefixed).
    pub public_key: String,
    pub eth_address: String,
    pub rev_address: String,
}

impl AsiKey {
    pub fn from_hex(private_key_hex: &str) -> Result<Self> {
        let bytes = hex::decode(private_key_hex.trim().trim_start_matches("0x"))
            .context("ASI private key must be hex")?;
        let signing = SigningKey::from_slice(&bytes).context("invalid secp256k1 private key")?;
        let pubkey = signing.verifying_key().to_encoded_point(false);
        let pubkey_bytes = pubkey.as_bytes();
        let public_key = hex::encode(pubkey_bytes);

        // ETH address: keccak256 of the 64-byte public key (without 0x04 tag).
        let hash = Keccak256::digest(&pubkey_bytes[1..]);
        let eth_address = format!("0x{}", hex::encode(&hash[hash.len() - 20..]));
        let rev_address = rev_address_from_eth(&eth_address)?;
        Ok(AsiKey { signing, public_key, eth_address, rev_address })
    }
}

/// REV address = base58( 000000 | 00 | keccak256(ethAddrBytes) | blake2b256-checksum[..4] )
pub fn rev_address_from_eth(eth_address: &str) -> Result<String> {
    let eth = eth_address.trim_start_matches("0x");
    if eth.len() != 40 {
        bail!("invalid ETH address length");
    }
    let eth_bytes = hex::decode(eth)?;
    let eth_hash = Keccak256::digest(&eth_bytes);
    let mut payload = hex::decode("00000000")?; // coinId(3) + version(1)
    payload.extend_from_slice(&eth_hash);
    let checksum = Blake2b256::digest(&payload);
    let mut full = payload;
    full.extend_from_slice(&checksum[..4]);
    Ok(bs58::encode(full).into_string())
}

fn write_varint(buf: &mut Vec<u8>, mut v: u64) {
    while v > 0x7f {
        buf.push(((v & 0x7f) | 0x80) as u8);
        v >>= 7;
    }
    buf.push(v as u8);
}

fn write_string_field(buf: &mut Vec<u8>, field: u64, s: &str) {
    if s.is_empty() {
        return;
    }
    write_varint(buf, (field << 3) | 2);
    write_varint(buf, s.len() as u64);
    buf.extend_from_slice(s.as_bytes());
}

fn write_int64_field(buf: &mut Vec<u8>, field: u64, v: u64) {
    if v == 0 {
        return;
    }
    write_varint(buf, field << 3);
    write_varint(buf, v);
}

pub struct DeployData {
    pub term: String,
    pub timestamp: u64,
    pub phlo_price: u64,
    pub phlo_limit: u64,
    pub valid_after_block_number: u64,
    pub shard_id: String,
}

fn serialize_deploy(d: &DeployData) -> Vec<u8> {
    let mut buf = Vec::new();
    write_string_field(&mut buf, 2, &d.term);
    write_int64_field(&mut buf, 3, d.timestamp);
    write_int64_field(&mut buf, 7, d.phlo_price);
    write_int64_field(&mut buf, 8, d.phlo_limit);
    write_int64_field(&mut buf, 10, d.valid_after_block_number);
    write_string_field(&mut buf, 11, &d.shard_id);
    buf
}

/// Returns (signature DER hex, deployer pubkey hex).
fn sign_deploy(d: &DeployData, key: &AsiKey) -> Result<(String, String)> {
    let hash = Blake2b256::digest(serialize_deploy(d));
    let sig: Signature = key.signing.sign_prehash(&hash).context("signing deploy")?;
    let sig = sig.normalize_s().unwrap_or(sig); // canonical / low-s
    Ok((hex::encode(sig.to_der().as_bytes()), key.public_key.clone()))
}

#[derive(Debug, Clone)]
pub enum Progress {
    Info(String),
    Submitted { deploy_id: String },
    Included { block_hash: String, cost: u64, errored: bool },
    Result(Value),
}

pub type ProgressTx = tokio::sync::mpsc::UnboundedSender<Progress>;

fn report(tx: &Option<ProgressTx>, p: Progress) {
    if let Some(tx) = tx {
        let _ = tx.send(p);
    }
}

#[derive(Debug, Clone)]
pub struct DeployOutcome {
    pub deploy_id: String,
    pub block_hash: Option<String>,
    pub errored: bool,
    pub system_deploy_error: Option<String>,
    pub result: Option<Value>,
}

#[derive(Clone)]
pub struct AsiClient {
    validator_url: String,
    observer_url: String,
    shard_id: String,
    http: reqwest::Client,
}

impl AsiClient {
    pub fn new(validator_url: &str, observer_url: &str, shard_id: &str) -> Self {
        AsiClient {
            validator_url: validator_url.trim_end_matches('/').to_string(),
            observer_url: observer_url.trim_end_matches('/').to_string(),
            shard_id: shard_id.to_string(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("reqwest client"),
        }
    }

    pub async fn latest_block_number(&self) -> Result<u64> {
        let v: Value = self
            .http
            .get(format!("{}/api/last-finalized-block", self.observer_url))
            .send()
            .await?
            .json()
            .await?;
        Ok(v.pointer("/blockInfo/blockNumber").and_then(|n| n.as_u64()).unwrap_or(0))
    }

    pub async fn balance(&self, rev_address: &str) -> Result<u128> {
        let resp = self
            .http
            .get(format!("{}/api/balance/{}", self.observer_url, rev_address))
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("balance query failed: HTTP {}", resp.status());
        }
        let v: Value = resp.json().await?;
        v.get("balance")
            .and_then(crate::amount::raw_from_json)
            .ok_or_else(|| anyhow!("no balance in response: {v}"))
    }

    /// Free read-only exploratory deploy; returns the expr array.
    pub async fn explore_deploy(&self, term: &str) -> Result<Vec<Value>> {
        let resp = self
            .http
            .post(format!("{}/api/explore-deploy", self.observer_url))
            .json(&json!({ "term": term }))
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            bail!("explore-deploy {status}: {text}");
        }
        let v: Value = serde_json::from_str(&text).context("explore-deploy response")?;
        let exprs = v
            .get("expr")
            .or_else(|| v.get("exprs"))
            .and_then(|e| e.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(exprs)
    }

    /// bridge!("get", "<field>", Nil, *return) via exploratory deploy.
    pub async fn bridge_get(&self, bridge_uri: &str, field: &str) -> Result<Vec<Value>> {
        let term = format!(
            r#"
      new return, lookup(`rho:registry:lookup`), ch in {{
        lookup!(`{bridge_uri}`, *ch) |
        for (bridge <- ch) {{
          bridge!("get", "{field}", Nil, *return)
        }}
      }}
    "#
        );
        self.explore_deploy(&term).await
    }

    pub async fn bridge_total_locked(&self, bridge_uri: &str) -> Result<u128> {
        let exprs = self.bridge_get(bridge_uri, "totalLocked").await?;
        decode_first_int(&exprs).ok_or_else(|| anyhow!("no totalLocked value in {exprs:?}"))
    }

    async fn send_deploy(
        &self,
        term: &str,
        key: &AsiKey,
        phlo_limit: u64,
        progress: &Option<ProgressTx>,
    ) -> Result<String> {
        let block = self.latest_block_number().await?;
        report(progress, Progress::Info(format!("latest finalized block: {block}")));

        let deploy = DeployData {
            term: term.to_string(),
            timestamp: chrono::Utc::now().timestamp_millis() as u64,
            phlo_price: 1,
            phlo_limit,
            valid_after_block_number: block,
            shard_id: self.shard_id.clone(),
        };
        let (sig, deployer) = sign_deploy(&deploy, key)?;
        report(progress, Progress::Info(format!("signed as {}", key.rev_address)));

        let body = json!({
            "data": {
                "term": deploy.term,
                "timestamp": deploy.timestamp,
                "phloPrice": deploy.phlo_price,
                "phloLimit": deploy.phlo_limit,
                "validAfterBlockNumber": deploy.valid_after_block_number,
                "shardId": deploy.shard_id,
            },
            "sigAlgorithm": "secp256k1",
            "signature": sig,
            "deployer": deployer,
        });
        let resp = self
            .http
            .post(format!("{}/api/deploy", self.validator_url))
            .json(&body)
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            bail!("deploy submit {status}: {text}");
        }
        let deploy_id = text
            .split("DeployId is:")
            .nth(1)
            .map(|s| s.trim().trim_matches('"').to_string())
            .unwrap_or_else(|| text.trim().trim_matches('"').to_string());
        if deploy_id.is_empty() {
            bail!("deploy submit returned no deploy id: {text}");
        }
        report(progress, Progress::Submitted { deploy_id: deploy_id.clone() });
        Ok(deploy_id)
    }

    /// Deploy → wait for block inclusion → read the `rho:system:deployId`
    /// channel result. Mirrors rnode.ts fullDeploy (30 × 3s poll).
    pub async fn full_deploy(
        &self,
        term: &str,
        key: &AsiKey,
        phlo_limit: u64,
        progress: Option<ProgressTx>,
    ) -> Result<DeployOutcome> {
        let deploy_id = self.send_deploy(term, key, phlo_limit, &progress).await?;

        let max_attempts = 40;
        let mut last_block_hash: Option<String> = None;
        for attempt in 1..=max_attempts {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let phase = if last_block_hash.is_some() { "result" } else { "inclusion" };
            report(&progress, Progress::Info(format!("waiting for {phase} ({attempt}/{max_attempts})")));

            let d: Value = match self
                .http
                .get(format!("{}/api/deploy/{}", self.observer_url, deploy_id))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => match r.json().await {
                    Ok(v) => v,
                    Err(_) => continue,
                },
                _ => continue,
            };
            let Some(block_hash) = d.get("blockHash").and_then(|v| v.as_str()).map(String::from)
            else {
                continue;
            };

            if last_block_hash.as_deref() != Some(&block_hash) {
                last_block_hash = Some(block_hash.clone());
                let cost = d.get("cost").and_then(|c| c.as_u64()).unwrap_or(0);
                let errored = d.get("errored").and_then(|e| e.as_bool()).unwrap_or(false);
                let sys_err = d
                    .get("systemDeployError")
                    .and_then(|e| e.as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                report(&progress, Progress::Included { block_hash: block_hash.clone(), cost, errored });
                if errored {
                    return Ok(DeployOutcome {
                        deploy_id,
                        block_hash: Some(block_hash),
                        errored: true,
                        system_deploy_error: sys_err,
                        result: None,
                    });
                }
            }

            let data: Result<Value, _> = async {
                self.http
                    .post(format!("{}/api/data-at-name-by-block-hash", self.observer_url))
                    .json(&json!({
                        "name": { "UnforgDeploy": { "data": deploy_id } },
                        "blockHash": block_hash,
                        "usePreStateHash": false,
                    }))
                    .send()
                    .await?
                    .error_for_status()?
                    .json::<Value>()
                    .await
            }
            .await;
            if let Ok(data) = data {
                if let Some(exprs) = data.get("exprs").and_then(|e| e.as_array()) {
                    if !exprs.is_empty() {
                        let decoded = decode_exprs(exprs);
                        report(&progress, Progress::Result(decoded.clone()));
                        return Ok(DeployOutcome {
                            deploy_id,
                            block_hash: Some(block_hash),
                            errored: false,
                            system_deploy_error: None,
                            result: Some(decoded),
                        });
                    }
                }
            }
        }

        Ok(DeployOutcome {
            deploy_id,
            block_hash: last_block_hash,
            errored: false,
            system_deploy_error: None,
            result: None,
        })
    }

    /// bridge!("lock", (fromAddr, amount, recipient, destChainId), *authKey, *ret)
    /// `amount` is in ASI-chain base units (8 decimals).
    pub async fn bridge_lock(
        &self,
        bridge_uri: &str,
        amount: u128,
        recipient: &str,
        dest_chain_id: u64,
        key: &AsiKey,
        progress: Option<ProgressTx>,
    ) -> Result<DeployOutcome> {
        if recipient.contains('"') || recipient.contains('\\') {
            bail!("invalid recipient");
        }
        let term = format!(
            r#"
      new deployId(`rho:system:deployId`),
          deployerId(`rho:system:deployerId`),
          rl(`rho:registry:lookup`),
          VaultAddress(`rho:vault:address`),
          SystemVaultCh, bridgeCh, fromAddrCh, fromAuthKeyCh, ret in {{
        rl!(`rho:vault:system`, *SystemVaultCh) |
        rl!(`{bridge_uri}`, *bridgeCh) |
        for (@(_, SystemVault) <- SystemVaultCh; bridge <- bridgeCh) {{
          VaultAddress!("fromDeployerId", *deployerId, *fromAddrCh) |
          @SystemVault!("deployerAuthKey", *deployerId, *fromAuthKeyCh) |
          for (@fromAddr <- fromAddrCh; fromAuthKey <- fromAuthKeyCh) {{
            bridge!("lock", (fromAddr, {amount}, "{recipient}", {dest_chain_id}), *fromAuthKey, *ret) |
            for (@result <- ret) {{ deployId!(result) }}
          }}
        }}
      }}
    "#
        );
        self.full_deploy(&term, key, BIG_PHLO_LIMIT, progress).await
    }
}

/// The bridge tracking key for ASI-origin transfers:
/// keccak256 of the deploy signature bytes (hex → 0x-prefixed hash).
pub fn asi_tracking_hash(deploy_sig_hex: &str) -> Result<String> {
    let sig = hex::decode(deploy_sig_hex.trim_start_matches("0x"))?;
    Ok(format!("0x{}", hex::encode(Keccak256::digest(&sig))))
}

// --- RhoTypes Par → JSON decoding (tolerant, best effort) ---------------

pub fn decode_exprs(exprs: &[Value]) -> Value {
    let decoded: Vec<Value> = exprs.iter().map(decode_par).collect();
    if decoded.len() == 1 {
        decoded.into_iter().next().unwrap()
    } else {
        Value::Array(decoded)
    }
}

fn decode_par(v: &Value) -> Value {
    if let Some(obj) = v.as_object() {
        for (key, inner) in obj {
            let data = inner.get("data").unwrap_or(inner);
            match key.as_str() {
                "ExprInt" | "ExprBool" | "ExprString" => return data.clone(),
                "ExprBytes" | "ExprUri" | "ExprUnforg" => return data.clone(),
                "ExprTuple" | "ExprList" | "ExprSet" => {
                    let items = data.as_array().map(|a| a.iter().map(decode_par).collect()).unwrap_or_default();
                    return Value::Array(items);
                }
                "ExprMap" => {
                    if let Some(map) = data.as_object() {
                        let mut out = serde_json::Map::new();
                        for (k, val) in map {
                            out.insert(k.clone(), decode_par(val));
                        }
                        return Value::Object(out);
                    }
                    return data.clone();
                }
                _ => {}
            }
        }
    }
    v.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reference vectors generated with the webapp's exact JS crypto path
    // (elliptic + blakejs + js-sha3 + bs58 from asi-bridge-ui) — both sides
    // use RFC6979 deterministic ECDSA, so outputs must match byte-for-byte.
    #[test]
    fn matches_webapp_signing() {
        let key = AsiKey::from_hex("2222222222222222222222222222222222222222222222222222222222222222")
            .unwrap();
        assert_eq!(
            key.public_key,
            "04466d7fcae563e5cb09a0d1870bb580344804617879a14949cf22285f1bae3f276728176c3c6431f8eeda4538dc37c865e2784f3a9e77d044f33e407797e1278a"
        );
        assert_eq!(key.eth_address, "0x1563915e194d8cfba1943570603f7606a3115508");
        assert_eq!(key.rev_address, "1111yoPaoSxvmNRGDpP9GUGToHaCdUFEu3KdbNgTuyydUgg6cty7g");

        let deploy = DeployData {
            term: "new x in { x!(42) }".into(),
            timestamp: 1783700000123,
            phlo_price: 1,
            phlo_limit: 5_000_000_000,
            valid_after_block_number: 361,
            shard_id: "root".into(),
        };
        assert_eq!(
            hex::encode(serialize_deploy(&deploy)),
            "12136e6577207820696e207b20782128343229207d18fb9ab8e6f43338014080e497d01250e9025a04726f6f74"
        );
        assert_eq!(
            hex::encode(Blake2b256::digest(serialize_deploy(&deploy))),
            "04d261dea3c27d2ba62586d26e361e437ad5f764c382ae53ed4eba4ba525bd4a"
        );
        let (sig, deployer) = sign_deploy(&deploy, &key).unwrap();
        assert_eq!(deployer, key.public_key);
        assert_eq!(
            sig,
            "304402203ee13c909f1e7be7a6a7bb961fe9ff88f68654fa8a3a6d8d25211f839326e19902207fe5171541e9940d7a2dc34eda5df61967018416ca89e0bade89c6f7a8c2bd6d"
        );
    }
}

fn decode_first_int(exprs: &[Value]) -> Option<u128> {
    fn walk(v: &Value) -> Option<u128> {
        match v {
            Value::Number(n) => n.as_u64().map(|u| u as u128),
            Value::Array(a) => a.iter().find_map(walk),
            Value::Object(o) => o.values().find_map(walk),
            Value::String(s) => s.parse().ok(),
            _ => None,
        }
    }
    exprs.iter().find_map(|e| walk(&decode_par(e)))
}
