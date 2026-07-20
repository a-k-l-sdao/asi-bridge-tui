//! Client for the read-only bridge REST API (api-ts, Hono, port 3001).
//!
//! Envelope: `{ success, data, error?, meta? }`. Endpoints:
//!   GET /api/v1/status
//!   GET /api/v1/messages?status&source_chain&destination_chain&limit&offset
//!   GET /api/v1/messages/:txHash   (404 right after a lock is normal)
//!   GET /api/v1/relayed?source_chain&destination_chain&limit&offset

use std::collections::{BTreeMap, HashSet};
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
        rescale(raw, dec, SHARED_DECIMALS)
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
    #[serde(default)]
    meta: Option<PaginationMeta>,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiError {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PaginationMeta {
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub offset: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct MessagePage {
    pub items: Vec<BridgeMessage>,
    pub meta: PaginationMeta,
}

impl MessagePage {
    pub fn has_more(&self, requested_limit: u32, requested_offset: u32) -> bool {
        let limit = self.meta.limit.unwrap_or(requested_limit).max(1);
        let offset = self.meta.offset.unwrap_or(requested_offset);
        self.meta
            .total
            .map(|total| offset as u64 + (self.items.len() as u64) < total)
            .unwrap_or(self.items.len() >= limit as usize)
    }
}

#[derive(Debug, Clone)]
pub struct CombinedMessagePage {
    pub items: Vec<BridgeMessage>,
    pub has_more: bool,
}

#[derive(Clone)]
pub struct ApiClient {
    base: reqwest::Url,
    http: reqwest::Client,
}

impl ApiClient {
    pub fn new(base_url: &str) -> Result<Self> {
        let mut base = reqwest::Url::parse(base_url.trim())
            .with_context(|| format!("invalid bridge API URL: {base_url}"))?;
        if !matches!(base.scheme(), "http" | "https") {
            bail!("bridge API URL must use http or https");
        }
        base.set_query(None);
        base.set_fragment(None);
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        Ok(ApiClient {
            base,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .context("building bridge API HTTP client")?,
        })
    }

    fn endpoint(&self, path: &str, query: &[(&str, String)]) -> Result<reqwest::Url> {
        let mut url = self
            .base
            .join(path.trim_start_matches('/'))
            .with_context(|| format!("building bridge API path {path}"))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        Ok(url)
    }

    async fn get_envelope<T: serde::de::DeserializeOwned>(
        &self,
        url: reqwest::Url,
    ) -> Result<Envelope<T>> {
        let resp = self
            .http
            .get(url.clone())
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        let status = resp.status();
        let body = resp
            .bytes()
            .await
            .with_context(|| format!("reading response from {url} (HTTP {status})"))?;
        let env: Envelope<T> = serde_json::from_slice(&body)
            .with_context(|| format!("decoding response from {url} (HTTP {status})"))?;
        if !status.is_success() || !env.success {
            let e = env.error.as_ref().cloned().unwrap_or(ApiError {
                code: status.to_string(),
                message: String::new(),
            });
            bail!("API error {}: {}", e.code, e.message);
        }
        Ok(env)
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = self.endpoint(path, &[])?;
        self.get_envelope(url)
            .await?
            .data
            .ok_or_else(|| anyhow!("API returned success without data"))
    }

    pub async fn status(&self) -> Result<BridgeStatus> {
        self.get("/api/v1/status").await
    }

    pub async fn messages_page(
        &self,
        status: Option<&str>,
        source: Option<&str>,
        dest: Option<&str>,
        limit: u32,
        offset: u32,
    ) -> Result<MessagePage> {
        let mut query = vec![("limit", limit.to_string()), ("offset", offset.to_string())];
        if let Some(s) = status {
            query.push(("status", s.to_string()));
        }
        if let Some(s) = source {
            query.push(("source_chain", s.to_string()));
        }
        if let Some(d) = dest {
            query.push(("destination_chain", d.to_string()));
        }
        let url = self.endpoint("api/v1/messages", &query)?;
        let envelope: Envelope<Vec<BridgeMessage>> = self.get_envelope(url).await?;
        Ok(MessagePage {
            items: envelope
                .data
                .ok_or_else(|| anyhow!("API returned success without message data"))?,
            meta: envelope.meta.unwrap_or_default(),
        })
    }

    pub async fn messages_up_to(
        &self,
        status: Option<&str>,
        source: Option<&str>,
        dest: Option<&str>,
        maximum: u32,
    ) -> Result<Vec<BridgeMessage>> {
        let mut messages = Vec::new();
        let mut offset = 0u32;
        while messages.len() < maximum as usize {
            let limit = (maximum - messages.len() as u32).min(100);
            let page = self
                .messages_page(status, source, dest, limit, offset)
                .await?;
            let has_more = page.has_more(limit, offset);
            let count = page.items.len();
            messages.extend(page.items);
            if count == 0 || !has_more {
                break;
            }
            offset = offset.saturating_add(limit);
        }
        messages.truncate(maximum as usize);
        Ok(messages)
    }

    pub async fn relayed_page(
        &self,
        source: Option<&str>,
        dest: Option<&str>,
        limit: u32,
        offset: u32,
    ) -> Result<MessagePage> {
        let mut query = vec![("limit", limit.to_string()), ("offset", offset.to_string())];
        if let Some(s) = source {
            query.push(("source_chain", s.to_string()));
        }
        if let Some(d) = dest {
            query.push(("destination_chain", d.to_string()));
        }
        let url = self.endpoint("api/v1/relayed", &query)?;
        let envelope: Envelope<Vec<BridgeMessage>> = self.get_envelope(url).await?;
        let mut msgs = envelope
            .data
            .ok_or_else(|| anyhow!("API returned success without relayed data"))?;
        for m in &mut msgs {
            m.relayed = true;
        }
        Ok(MessagePage {
            items: msgs,
            meta: envelope.meta.unwrap_or_default(),
        })
    }

    pub async fn relayed_up_to(
        &self,
        source: Option<&str>,
        dest: Option<&str>,
        maximum: u32,
    ) -> Result<Vec<BridgeMessage>> {
        let mut messages = Vec::new();
        let mut offset = 0u32;
        while messages.len() < maximum as usize {
            let limit = (maximum - messages.len() as u32).min(100);
            let page = self.relayed_page(source, dest, limit, offset).await?;
            let has_more = page.has_more(limit, offset);
            let count = page.items.len();
            messages.extend(page.items);
            if count == 0 || !has_more {
                break;
            }
            offset = offset.saturating_add(limit);
        }
        messages.truncate(maximum as usize);
        Ok(messages)
    }

    /// Returns Ok(None) on 404 — normal right after a lock, before the
    /// watcher indexes it.
    pub async fn message(&self, tx_hash: &str) -> Result<Option<BridgeMessage>> {
        validate_tracking_hash(tx_hash)?;
        let url = self.endpoint(&format!("api/v1/messages/{tx_hash}"), &[])?;
        let resp = self
            .http
            .get(url.clone())
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let status = resp.status();
        let body = resp
            .bytes()
            .await
            .with_context(|| format!("reading response from {url} (HTTP {status})"))?;
        let raw: Value = serde_json::from_slice(&body)
            .with_context(|| format!("decoding response from {url} (HTTP {status})"))?;
        if !status.is_success() {
            bail!("API request failed with HTTP {status}");
        }
        if !raw
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            bail!(
                "API error: {}",
                raw.get("error").map(|e| e.to_string()).unwrap_or_default()
            );
        }
        let data = raw.get("data").cloned().unwrap_or(Value::Null);
        let relayed = data
            .get("relayed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut msg: BridgeMessage = serde_json::from_value(data)?;
        msg.relayed = relayed;
        Ok(Some(msg))
    }

    /// The combined in-flight + completed view the webapp's pipeline and
    /// explorer are built on, sorted newest first.
    pub async fn all_messages_page(&self, limit: u32, offset: u32) -> Result<CombinedMessagePage> {
        let (inflight, relayed) = tokio::try_join!(
            self.messages_page(None, None, None, limit, offset),
            self.relayed_page(None, None, limit, offset)
        )?;
        let has_more = inflight.has_more(limit, offset) || relayed.has_more(limit, offset);
        let mut all = deduplicate_messages(inflight.items, relayed.items);
        all.sort_by_key(|message| std::cmp::Reverse(message.timestamp()));
        Ok(CombinedMessagePage {
            items: all,
            has_more,
        })
    }

    pub async fn all_messages(&self, limit: u32) -> Result<Vec<BridgeMessage>> {
        Ok(self.all_messages_page(limit, 0).await?.items)
    }
}

/// Relayed is authoritative when a row temporarily appears in both API
/// endpoints during the watcher-to-relayer transition.
pub(crate) fn deduplicate_messages(
    inflight: Vec<BridgeMessage>,
    relayed: Vec<BridgeMessage>,
) -> Vec<BridgeMessage> {
    let mut all = relayed;
    let mut seen: HashSet<String> = all
        .iter()
        .filter(|message| !message.source_tx_hash.is_empty())
        .map(|message| message.source_tx_hash.clone())
        .collect();
    all.extend(inflight.into_iter().filter(|message| {
        message.source_tx_hash.is_empty() || seen.insert(message.source_tx_hash.clone())
    }));
    all
}

fn validate_tracking_hash(hash: &str) -> Result<()> {
    if hash.len() != 66
        || !hash.starts_with("0x")
        || !hash[2..]
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        bail!("tracking hash must be 0x followed by 64 hexadecimal characters");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values_are_percent_encoded() {
        let api = ApiClient::new("https://example.test/prefix").unwrap();
        let url = api
            .endpoint(
                "api/v1/messages",
                &[("status", "verified&destination_chain=0".to_string())],
            )
            .unwrap();
        assert_eq!(url.path(), "/prefix/api/v1/messages");
        assert_eq!(
            url.query_pairs().collect::<Vec<_>>(),
            vec![("status".into(), "verified&destination_chain=0".into())]
        );
    }

    #[test]
    fn tracking_hash_shape_is_strict() {
        assert!(validate_tracking_hash(&format!("0x{}", "a".repeat(64))).is_ok());
        assert!(validate_tracking_hash(&format!("0X{}", "a".repeat(64))).is_err());
        assert!(validate_tracking_hash("../status").is_err());
        assert!(validate_tracking_hash(&format!("0x{}", "g".repeat(64))).is_err());
    }

    #[test]
    fn relayed_row_wins_during_endpoint_overlap() {
        let inflight = BridgeMessage {
            source_tx_hash: format!("0x{}", "a".repeat(64)),
            status: Some("verified".into()),
            ..serde_json::from_value(serde_json::json!({})).unwrap()
        };
        let mut relayed = inflight.clone();
        relayed.relayed = true;
        relayed.relay_tx_hash = Some(format!("0x{}", "b".repeat(64)));
        let messages = deduplicate_messages(vec![inflight], vec![relayed]);
        assert_eq!(messages.len(), 1);
        assert!(messages[0].relayed);
        assert!(messages[0].relay_tx_hash.is_some());
    }
}
