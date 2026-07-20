//! Chain registry and source-aware runtime configuration.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use tempfile::NamedTempFile;
use zeroize::{Zeroize, Zeroizing};

pub const SHARED_DECIMALS: u32 = 8;
pub const DEFAULT_API_URL: &str = "http://3.238.228.209:3001";

#[derive(Clone, Default)]
pub struct SecretValue(Zeroizing<String>);

impl SecretValue {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    pub fn expose(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue([REDACTED])")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingSource {
    Environment,
    File,
    Default,
    Unset,
}

impl SettingSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Environment => "env",
            Self::File => "file",
            Self::Default => "default",
            Self::Unset => "unset",
        }
    }

    pub fn is_explicit(self) -> bool {
        matches!(self, Self::Environment | Self::File)
    }
}

/// `~/.config/asi-bridge/config.env` (or `$XDG_CONFIG_HOME/asi-bridge/config.env`).
pub fn config_file_path() -> Option<PathBuf> {
    let base = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var("HOME")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })?;
    Some(base.join("asi-bridge").join("config.env"))
}

fn parse_config_vars(content: &str) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let raw_value = raw_value.trim();
        let value = if raw_value.len() >= 2
            && ((raw_value.starts_with('"') && raw_value.ends_with('"'))
                || (raw_value.starts_with('\'') && raw_value.ends_with('\'')))
        {
            &raw_value[1..raw_value.len() - 1]
        } else {
            raw_value
        };
        if !value.is_empty() {
            values.insert(key.to_string(), value.to_string());
        }
    }
    values
}

fn load_file_vars() -> Result<HashMap<String, String>> {
    let Some(path) = config_file_path() else {
        return Ok(HashMap::new());
    };
    match fs::read_to_string(&path) {
        Ok(content) => {
            let content = Zeroizing::new(content);
            Ok(parse_config_vars(&content))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn resolve_setting(
    key: &str,
    file_vars: &HashMap<String, String>,
    default: Option<&str>,
) -> (Option<String>, SettingSource) {
    if let Some(value) = env::var(key).ok().filter(|value| !value.trim().is_empty()) {
        return (Some(value), SettingSource::Environment);
    }
    if let Some(value) = file_vars.get(key).filter(|value| !value.trim().is_empty()) {
        return (Some(value.clone()), SettingSource::File);
    }
    match default {
        Some(value) => (Some(value.to_string()), SettingSource::Default),
        None => (None, SettingSource::Unset),
    }
}

fn resolve_and_record(
    key: &'static str,
    file_vars: &HashMap<String, String>,
    default: Option<&str>,
    sources: &mut HashMap<String, SettingSource>,
) -> Option<String> {
    let (value, source) = resolve_setting(key, file_vars, default);
    sources.insert(key.to_string(), source);
    value
}

fn validate_config_assignment(key: &str, value: &str) -> Result<()> {
    if key.is_empty()
        || !key
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        bail!("invalid config key: {key:?}");
    }
    if value
        .chars()
        .any(|character| matches!(character, '\n' | '\r' | '\0'))
    {
        bail!("{key} contains an unsupported control character");
    }
    Ok(())
}

fn updated_config_content(existing: &str, values: &[(&str, &str)]) -> Result<String> {
    for (key, value) in values {
        validate_config_assignment(key, value)?;
    }
    let updates: HashMap<&str, &str> = values.iter().copied().collect();
    let mut written = HashSet::new();
    let mut lines = Vec::new();

    for line in existing.lines() {
        let trimmed = line.trim();
        let assignment = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let key = assignment.split_once('=').map(|(key, _)| key.trim());
        if let Some((key, value)) = key.and_then(|key| updates.get(key).map(|value| (key, *value)))
        {
            lines.push(format!("{key}={value}"));
            written.insert(key);
        } else {
            lines.push(line.to_string());
        }
    }

    if !lines.is_empty() && !lines.last().is_some_and(|line| line.is_empty()) {
        lines.push(String::new());
    }
    for (key, value) in values {
        if !written.contains(key) {
            lines.push(format!("{key}={value}"));
        }
    }
    lines.push(String::new());
    Ok(lines.join("\n"))
}

fn save_config_values_at(path: &Path, values: &[(&str, &str)]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("invalid config path"))?;
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let existing = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let content = updated_config_content(&existing, values)?;
    let mut temporary = NamedTempFile::new_in(parent)
        .with_context(|| format!("creating temporary config in {}", parent.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temporary
        .write_all(content.as_bytes())
        .with_context(|| format!("writing temporary config for {}", path.display()))?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("replacing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// Persist changed settings while preserving comments and unknown entries.
pub fn save_config_values(values: &[(&str, &str)]) -> Result<PathBuf> {
    let path = config_file_path().ok_or_else(|| anyhow!("HOME/XDG_CONFIG_HOME is not set"))?;
    save_config_values_at(&path, values)?;
    Ok(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainKind {
    Evm,
    Asi,
    Cosmos,
    Cardano,
}

impl ChainKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Evm => "evm",
            Self::Asi => "asi",
            Self::Cosmos => "cosmos",
            Self::Cardano => "cardano",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Chain {
    pub key: &'static str,
    pub label: &'static str,
    pub short: &'static str,
    pub kind: ChainKind,
    pub route_id: u64,
    pub decimals: u32,
    pub explorer: &'static str,
    pub rpc_url: Option<String>,
    pub bridge_address: Option<String>,
    pub token_address: Option<String>,
    pub can_send: bool,
}

impl Chain {
    pub fn tx_url(&self, hash: &str) -> Option<String> {
        if hash.is_empty() || self.explorer.is_empty() {
            return None;
        }
        Some(match self.kind {
            ChainKind::Asi => format!("{}/transaction/{}", self.explorer, hash),
            ChainKind::Cosmos => format!("{}/transactions/{}", self.explorer, hash),
            ChainKind::Cardano => {
                let hash = hash.trim_start_matches("0x");
                let hash = hash.split('#').next().unwrap_or(hash);
                format!("{}/transaction/{}", self.explorer, hash)
            }
            ChainKind::Evm => format!("{}/tx/{}", self.explorer, hash),
        })
    }

    pub fn config_keys(&self) -> &'static [&'static str] {
        match self.key {
            "sepolia" => &[
                "SEPOLIA_RPC_URL",
                "SEPOLIA_BRIDGE_ADDRESS",
                "SEPOLIA_TOKEN_ADDRESS",
            ],
            "baseSepolia" => &[
                "BASE_SEPOLIA_RPC_URL",
                "BASE_SEPOLIA_BRIDGE_ADDRESS",
                "BASE_SEPOLIA_TOKEN_ADDRESS",
            ],
            "fetchhubDorado" => &["FETCHHUB_DORADO_BRIDGE_ADDRESS"],
            "cardanoPreprod" => &["CARDANO_PREPROD_BRIDGE_ADDRESS"],
            _ => &[],
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub api_url: String,
    pub asi_validator_url: Option<String>,
    pub asi_observer_url: Option<String>,
    pub asi_bridge_uri: Option<String>,
    pub asi_shard_id: String,
    pub recipient: Option<String>,
    pub chains: Vec<Chain>,
    evm_key: Option<SecretValue>,
    asi_key: Option<SecretValue>,
    sources: HashMap<String, SettingSource>,
}

impl Config {
    pub fn load() -> Result<Self> {
        let mut file_vars = load_file_vars()?;
        let mut sources = HashMap::new();
        let mut value = |key, default| resolve_and_record(key, &file_vars, default, &mut sources);

        let api_url = value("ASI_BRIDGE_API_URL", Some(DEFAULT_API_URL))
            .ok_or_else(|| anyhow!("internal error: API default is missing"))?;
        let asi_validator_url = value("ASI_VALIDATOR_URL", None);
        let asi_observer_url = value("ASI_OBSERVER_URL", None);
        let asi_bridge_uri = value("ASI_BRIDGE_URI", None);
        let asi_shard_id = value("ASI_SHARD_ID", Some("root"))
            .ok_or_else(|| anyhow!("internal error: ASI shard default is missing"))?;
        let recipient = value("ASI_BRIDGE_RECIPIENT", None);
        let evm_key = value("ASI_BRIDGE_EVM_KEY", None).map(SecretValue::new);
        let asi_key = value("ASI_BRIDGE_ASI_KEY", None).map(SecretValue::new);

        let sepolia_rpc = value("SEPOLIA_RPC_URL", None);
        let sepolia_bridge = value("SEPOLIA_BRIDGE_ADDRESS", None);
        let sepolia_token = value("SEPOLIA_TOKEN_ADDRESS", None);
        let base_rpc = value("BASE_SEPOLIA_RPC_URL", None);
        let base_bridge = value("BASE_SEPOLIA_BRIDGE_ADDRESS", None);
        let base_token = value("BASE_SEPOLIA_TOKEN_ADDRESS", None);
        let fetch_bridge = value("FETCHHUB_DORADO_BRIDGE_ADDRESS", None);
        let cardano_bridge = value("CARDANO_PREPROD_BRIDGE_ADDRESS", None);
        for key in ["ASI_BRIDGE_EVM_KEY", "ASI_BRIDGE_ASI_KEY"] {
            if let Some(secret) = file_vars.get_mut(key) {
                secret.zeroize();
            }
        }

        let chains = vec![
            Chain {
                key: "asi",
                label: "ASI Chain",
                short: "ASI",
                kind: ChainKind::Asi,
                route_id: 0,
                decimals: 8,
                explorer: "https://explorer.dev.asichain.io",
                rpc_url: None,
                bridge_address: None,
                token_address: None,
                can_send: true,
            },
            Chain {
                key: "sepolia",
                label: "Sepolia",
                short: "Sepolia",
                kind: ChainKind::Evm,
                route_id: 11155111,
                decimals: 18,
                explorer: "https://sepolia.etherscan.io",
                rpc_url: sepolia_rpc,
                bridge_address: sepolia_bridge,
                token_address: sepolia_token,
                can_send: true,
            },
            Chain {
                key: "baseSepolia",
                label: "Base Sepolia",
                short: "Base",
                kind: ChainKind::Evm,
                route_id: 84532,
                decimals: 18,
                explorer: "https://sepolia.basescan.org",
                rpc_url: base_rpc,
                bridge_address: base_bridge,
                token_address: base_token,
                can_send: true,
            },
            Chain {
                key: "fetchhubDorado",
                label: "FetchHub Dorado",
                short: "Dorado",
                kind: ChainKind::Cosmos,
                route_id: 4361,
                decimals: 18,
                explorer: "https://explore-dorado.fetch.ai",
                rpc_url: None,
                bridge_address: fetch_bridge,
                token_address: None,
                can_send: false,
            },
            Chain {
                key: "cardanoPreprod",
                label: "Cardano Preprod",
                short: "Cardano",
                kind: ChainKind::Cardano,
                route_id: 181501,
                decimals: 8,
                explorer: "https://preprod.cardanoscan.io",
                rpc_url: None,
                bridge_address: cardano_bridge,
                token_address: None,
                can_send: false,
            },
        ];

        Ok(Self {
            api_url,
            asi_validator_url,
            asi_observer_url,
            asi_bridge_uri,
            asi_shard_id,
            recipient,
            chains,
            evm_key,
            asi_key,
            sources,
        })
    }

    pub fn source(&self, key: &str) -> SettingSource {
        self.sources
            .get(key)
            .copied()
            .unwrap_or(SettingSource::Unset)
    }

    pub fn chain(&self, key: &str) -> Option<&Chain> {
        let key = key.to_ascii_lowercase();
        self.chains.iter().find(|chain| {
            chain.key.to_ascii_lowercase() == key
                || chain.label.to_ascii_lowercase() == key
                || chain.short.to_ascii_lowercase() == key
                || chain.route_id.to_string() == key
        })
    }

    pub fn chain_by_route(&self, route_id: &str) -> Option<&Chain> {
        self.chains
            .iter()
            .find(|chain| chain.route_id.to_string() == route_id)
    }

    pub fn chain_name(&self, route_id: &str) -> String {
        self.chain_by_route(route_id)
            .map(|chain| chain.label.to_string())
            .unwrap_or_else(|| route_id.to_string())
    }

    pub fn evm_key(&self) -> Option<&str> {
        self.evm_key.as_ref().map(SecretValue::expose)
    }

    pub fn asi_key(&self) -> Option<&str> {
        self.asi_key.as_ref().map(SecretValue::expose)
    }

    pub fn asi_runtime(&self) -> Result<(&str, &str, &str)> {
        Ok((
            self.asi_validator_url
                .as_deref()
                .ok_or_else(|| anyhow!("ASI_VALIDATOR_URL is not configured"))?,
            self.asi_observer_url
                .as_deref()
                .ok_or_else(|| anyhow!("ASI_OBSERVER_URL is not configured"))?,
            self.asi_bridge_uri
                .as_deref()
                .ok_or_else(|| anyhow!("ASI_BRIDGE_URI is not configured"))?,
        ))
    }

    #[cfg(test)]
    pub fn test_config() -> Self {
        let mut sources = HashMap::new();
        sources.insert("ASI_BRIDGE_API_URL".into(), SettingSource::Default);
        Self {
            api_url: DEFAULT_API_URL.into(),
            asi_validator_url: Some("http://127.0.0.1:40403".into()),
            asi_observer_url: Some("http://127.0.0.1:40403".into()),
            asi_bridge_uri: Some(
                "rho:id:nbhkwm5hjryr9m7cqbcsw5a5bfy8us475juqd9ku6mnw66mprmxd96".into(),
            ),
            asi_shard_id: "root".into(),
            recipient: None,
            chains: vec![
                Chain {
                    key: "asi",
                    label: "ASI Chain",
                    short: "ASI",
                    kind: ChainKind::Asi,
                    route_id: 0,
                    decimals: 8,
                    explorer: "https://explorer.dev.asichain.io",
                    rpc_url: None,
                    bridge_address: None,
                    token_address: None,
                    can_send: true,
                },
                Chain {
                    key: "sepolia",
                    label: "Sepolia",
                    short: "Sepolia",
                    kind: ChainKind::Evm,
                    route_id: 11_155_111,
                    decimals: 18,
                    explorer: "https://sepolia.etherscan.io",
                    rpc_url: None,
                    bridge_address: None,
                    token_address: None,
                    can_send: true,
                },
            ],
            evm_key: None,
            asi_key: Some(SecretValue::new(format!("{:064x}", 2))),
            sources,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_updates_preserve_comments_unknown_values_and_clear_values() {
        let existing = "# bridge config\nexport ASI_BRIDGE_API_URL=old\nUNKNOWN=keep\n";
        let updated = updated_config_content(
            existing,
            &[("ASI_BRIDGE_API_URL", "new"), ("ASI_BRIDGE_RECIPIENT", "")],
        )
        .unwrap();
        assert!(updated.contains("# bridge config\n"));
        assert!(updated.contains("ASI_BRIDGE_API_URL=new\n"));
        assert!(updated.contains("UNKNOWN=keep\n"));
        assert!(updated.contains("ASI_BRIDGE_RECIPIENT=\n"));
    }

    #[test]
    fn parser_supports_export_and_matching_quotes() {
        let values = parse_config_vars(
            "export ONE=1\nTWO=\"two words\"\nTHREE='three'\nEMPTY=\n# ignored\n",
        );
        assert_eq!(values.get("ONE").unwrap(), "1");
        assert_eq!(values.get("TWO").unwrap(), "two words");
        assert_eq!(values.get("THREE").unwrap(), "three");
        assert!(!values.contains_key("EMPTY"));
    }

    #[test]
    fn save_is_atomic_private_and_preserves_unknown_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.env");
        fs::write(&path, "# keep\nUNKNOWN=yes\n").unwrap();
        save_config_values_at(&path, &[("ASI_BRIDGE_API_URL", "http://example")]).unwrap();
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("# keep\nUNKNOWN=yes\n"));
        assert!(content.contains("ASI_BRIDGE_API_URL=http://example\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn writer_rejects_multiline_values() {
        assert!(updated_config_content("", &[("KEY", "one\ntwo")]).is_err());
    }
}
