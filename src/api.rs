//! Client for the read-only bridge REST API (api-ts, Hono, port 3001).
//!
//! Envelope: `{ success, data, error?, meta? }`. Endpoints:
//!   GET /api/v1/status
//!   GET /api/v1/messages?status&source_chain&destination_chain&limit&offset
//!   GET /api/v1/messages/:txHash   (404 right after a lock is normal)
//!   GET /api/v1/relayed?source_chain&destination_chain&limit&offset

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use serde_json::Value;

use crate::amount::{format_amount, raw_from_json, rescale};
use crate::config::{Config, SHARED_DECIMALS};

#[derive(Debug, Clone, Deserialize)]
pub struct BridgeMessage {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub source_chain: String,
    #[serde(default)]
    pub destination_chain: String,
    #[serde(default)]
    pub params: Value,
    #[serde(default)]
    pub source_tx_hash: String,
    #[serde(default)]
    pub source_block_number: Value,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub retry_count: i64,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub relay_tx_hash: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub detected_at: Option<String>,
    #[serde(default)]
    pub relayed_at: Option<String>,
    #[serde(default, rename = "proofCount")]
    pub proof_count: Option<i64>,
    /// Set by us: true when the row came from /relayed (or `relayed: true`).
    #[serde(default)]
    pub relayed: bool,
}

impl BridgeMessage {
    pub fn effective_status(&self) -> &str {
        if self.relayed {
            "relayed"
        } else {
            self.status.as_deref().unwrap_or("unknown")
        }
    }

    pub fn is_failed(&self) -> bool {
        self.effective_status().ends_with("_failed")
    }

    /// Amount in shared 8-decimal units. Prefers the canonical value the
    /// oracle stores; falls back to params.amount in source-native decimals.
    pub fn amount_shared(&self, cfg: &Config) -> Option<u128> {
        if let Some(v) = self.params.pointer("/__canonical/amount") {
            if let Some(raw) = raw_from_json(v) {
                return Some(raw);
            }
        }
        let raw = raw_from_json(self.params.get("amount")?)?;
        let dec = cfg
            .chain_by_route(&self.source_chain)
            .map(|c| c.decimals)
            .unwrap_or(SHARED_DECIMALS);
        Some(rescale(raw, dec, SHARED_DECIMALS))
    }

    pub fn amount_display(&self, cfg: &Config) -> String {
        match self.amount_shared(cfg) {
            Some(raw) => format!("{} ASI", format_amount(raw, SHARED_DECIMALS)),
            None => "—".into(),
        }
    }

    pub fn recipient(&self) -> &str {
        self.params
            .get("recipient")
            .and_then(|v| v.as_str())
            .unwrap_or("")
    }

    pub fn nonce(&self) -> String {
        self.params
            .get("nonce")
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default()
    }

    /// The explorer-resolvable source-chain tx hash. For EVM sources the
    /// `source_tx_hash` is an internal keccak key; the real L1 hash is
    /// `params.logTxHash`.
    pub fn display_src_tx(&self) -> &str {
        self.params
            .get("logTxHash")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.source_tx_hash)
    }

    pub fn block_number(&self) -> String {
        match &self.source_block_number {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        }
    }

    pub fn timestamp(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        let s = self
            .detected_at
            .as_deref()
            .or(self.created_at.as_deref())
            .or(self.relayed_at.as_deref())
            .or(self.updated_at.as_deref())?;
        chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|d| d.with_timezone(&chrono::Utc))
    }

    /// lock→relayed duration, when both ends are known.
    pub fn relay_duration(&self) -> Option<Duration> {
        let start = self.detected_at.as_deref().or(self.created_at.as_deref())?;
        let end = self.relayed_at.as_deref().or(self.updated_at.as_deref())?;
        let start = chrono::DateTime::parse_from_rfc3339(start).ok()?;
        let end = chrono::DateTime::parse_from_rfc3339(end).ok()?;
        (end - start).to_std().ok()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct BridgeStatus {
    #[serde(default)]
    pub messages: StatusCounts,
    #[serde(default)]
    pub proofs: TotalOnly,
    #[serde(default)]
    pub relayed: TotalOnly,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct StatusCounts {
    #[serde(default)]
    pub total: i64,
    #[serde(default, rename = "byStatus")]
    pub by_status: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TotalOnly {
    #[serde(default)]
    pub total: i64,
}

#[derive(Debug, Deserialize)]
struct Envelope<T> {
    success: bool,
    data: Option<T>,
    error: Option<ApiError>,
}

#[derive(Debug, Deserialize)]
struct ApiError {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

#[derive(Clone)]
pub struct ApiClient {
    base: String,
    http: reqwest::Client,
}

impl ApiClient {
    pub fn new(base_url: &str) -> Self {
        ApiClient {
            base: base_url.trim_end_matches('/').to_string(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .expect("reqwest client"),
        }
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{}", self.base, path);
        let resp = self.http.get(&url).send().await.with_context(|| format!("GET {url}"))?;
        let status = resp.status();
        let env: Envelope<T> = resp
            .json()
            .await
            .with_context(|| format!("decoding response from {url} (HTTP {status})"))?;
        if !env.success {
            let e = env.error.unwrap_or(ApiError { code: status.to_string(), message: String::new() });
            bail!("API error {}: {}", e.code, e.message);
        }
        env.data.ok_or_else(|| anyhow!("API returned success without data"))
    }

    pub async fn status(&self) -> Result<BridgeStatus> {
        self.get("/api/v1/status").await
    }

    pub async fn messages(
        &self,
        status: Option<&str>,
        source: Option<&str>,
        dest: Option<&str>,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<BridgeMessage>> {
        let mut path = format!("/api/v1/messages?limit={limit}&offset={offset}");
        if let Some(s) = status {
            path += &format!("&status={s}");
        }
        if let Some(s) = source {
            path += &format!("&source_chain={s}");
        }
        if let Some(d) = dest {
            path += &format!("&destination_chain={d}");
        }
        self.get(&path).await
    }

    pub async fn relayed(
        &self,
        source: Option<&str>,
        dest: Option<&str>,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<BridgeMessage>> {
        let mut path = format!("/api/v1/relayed?limit={limit}&offset={offset}");
        if let Some(s) = source {
            path += &format!("&source_chain={s}");
        }
        if let Some(d) = dest {
            path += &format!("&destination_chain={d}");
        }
        let mut msgs: Vec<BridgeMessage> = self.get(&path).await?;
        for m in &mut msgs {
            m.relayed = true;
        }
        Ok(msgs)
    }

    /// Returns Ok(None) on 404 — normal right after a lock, before the
    /// watcher indexes it.
    pub async fn message(&self, tx_hash: &str) -> Result<Option<BridgeMessage>> {
        let url = format!("{}/api/v1/messages/{}", self.base, tx_hash);
        let resp = self.http.get(&url).send().await.with_context(|| format!("GET {url}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let status = resp.status();
        let raw: Value = resp
            .json()
            .await
            .with_context(|| format!("decoding response from {url} (HTTP {status})"))?;
        if !raw.get("success").and_then(|v| v.as_bool()).unwrap_or(false) {
            bail!("API error: {}", raw.get("error").map(|e| e.to_string()).unwrap_or_default());
        }
        let data = raw.get("data").cloned().unwrap_or(Value::Null);
        let relayed = data.get("relayed").and_then(|v| v.as_bool()).unwrap_or(false);
        let mut msg: BridgeMessage = serde_json::from_value(data)?;
        msg.relayed = relayed;
        Ok(Some(msg))
    }

    /// The combined in-flight + completed view the webapp's pipeline and
    /// explorer are built on, sorted newest first.
    pub async fn all_messages(&self, limit: u32) -> Result<Vec<BridgeMessage>> {
        let (inflight, relayed) = tokio::try_join!(
            self.messages(None, None, None, limit, 0),
            self.relayed(None, None, limit, 0)
        )?;
        let mut all = inflight;
        all.extend(relayed);
        all.sort_by(|a, b| b.timestamp().cmp(&a.timestamp()));
        Ok(all)
    }
}
