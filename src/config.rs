//! Chain registry + endpoint configuration.
//!
//! Defaults mirror the live testnet deployment (the one the oracle at
//! 3.238.228.209:3001 actually watches — verified against live API
//! `source_instance_id` / `destination_domain` fields, which differ from the
//! stale addresses in asi-bridge-ui/.env). Every value can be overridden with
//! an environment variable.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::{anyhow, Context, Result};

pub const SHARED_DECIMALS: u32 = 8;

/// `~/.config/asi-bridge/config.env` (or `$XDG_CONFIG_HOME/asi-bridge/config.env`).
pub fn config_file_path() -> Option<PathBuf> {
    let base = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var("HOME").ok().map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("asi-bridge").join("config.env"))
}

/// KEY=VALUE lines from the config file; `#` comments, blank lines and an
/// optional `export ` prefix are allowed. Parsed once per process.
fn file_vars() -> &'static HashMap<String, String> {
    static VARS: OnceLock<HashMap<String, String>> = OnceLock::new();
    VARS.get_or_init(|| {
        let mut map = HashMap::new();
        let Some(path) = config_file_path() else { return map };
        let Ok(content) = std::fs::read_to_string(path) else { return map };
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            if let Some((key, value)) = line.split_once('=') {
                let value = value.trim().trim_matches('"').trim_matches('\'');
                if !value.is_empty() {
                    map.insert(key.trim().to_string(), value.to_string());
                }
            }
        }
        map
    })
}

/// Environment variable, falling back to the config file, then `default`.
fn setting(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| file_vars().get(key).cloned())
}

fn updated_config_content(existing: &str, values: &[(&str, &str)]) -> String {
    let updates: HashMap<&str, &str> = values.iter().copied().collect();
    let mut written = HashSet::new();
    let mut lines = Vec::new();

    for line in existing.lines() {
        let trimmed = line.trim();
        let assignment = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let key = assignment.split_once('=').map(|(key, _)| key.trim());
        if let Some((key, value)) = key.and_then(|key| updates.get(key).map(|value| (key, *value))) {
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
    lines.join("\n")
}

/// Persist known settings while preserving comments and unknown entries.
pub fn save_config_values(values: &[(&str, &str)]) -> Result<PathBuf> {
    let path = config_file_path().ok_or_else(|| anyhow!("HOME/XDG_CONFIG_HOME is not set"))?;
    let parent = path.parent().ok_or_else(|| anyhow!("invalid config path"))?;
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let content = updated_config_content(&existing, values);
    let temp = path.with_extension("env.tmp");

    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp).with_context(|| format!("opening {}", temp.display()))?;
    file.write_all(content.as_bytes()).with_context(|| format!("writing {}", temp.display()))?;
    file.sync_all().with_context(|| format!("syncing {}", temp.display()))?;
    fs::rename(&temp, &path).with_context(|| format!("replacing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    }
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
    pub fn as_str(&self) -> &'static str {
        match self {
            ChainKind::Evm => "evm",
            ChainKind::Asi => "asi",
            ChainKind::Cosmos => "cosmos",
            ChainKind::Cardano => "cardano",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Chain {
    pub key: &'static str,
    pub label: &'static str,
    pub short: &'static str,
    pub kind: ChainKind,
    /// Cross-chain route id (EVM chain-id for EVM chains, 0 for ASI, ...).
    pub route_id: u64,
    /// Base-unit decimals of the ASI token on this chain.
    pub decimals: u32,
    pub explorer: &'static str,
    /// EVM only.
    pub rpc_url: Option<String>,
    /// EVM: bridge contract. Cosmos/Cardano: bridge address (display only).
    pub bridge_address: Option<String>,
    /// EVM only: ASI ERC-20 address.
    pub token_address: Option<String>,
    /// True if this client can initiate a lock from this chain.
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
                let h = hash.trim_start_matches("0x");
                let h = h.split('#').next().unwrap_or(h);
                format!("{}/transaction/{}", self.explorer, h)
            }
            ChainKind::Evm => format!("{}/tx/{}", self.explorer, hash),
        })
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub api_url: String,
    pub asi_validator_url: String,
    pub asi_observer_url: String,
    pub asi_bridge_uri: String,
    pub asi_shard_id: String,
    /// Optional receiving address used to initialize the Bridge pane.
    pub recipient: Option<String>,
    pub chains: Vec<Chain>,
}

fn envv(key: &str, default: &str) -> String {
    setting(key).unwrap_or_else(|| default.to_string())
}

impl Config {
    pub fn load() -> Self {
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
                rpc_url: Some(envv("SEPOLIA_RPC_URL", "https://sepolia.drpc.org")),
                bridge_address: Some(envv(
                    "SEPOLIA_BRIDGE_ADDRESS",
                    "0x8F8dC06F8ac6E6bc4E87da5c9aF67E689D6B27E5",
                )),
                token_address: Some(envv(
                    "SEPOLIA_TOKEN_ADDRESS",
                    "0x405d7392cf3131c5da5A6478B7D76E8F2967e512",
                )),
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
                rpc_url: Some(envv("BASE_SEPOLIA_RPC_URL", "https://sepolia.base.org")),
                bridge_address: Some(envv(
                    "BASE_SEPOLIA_BRIDGE_ADDRESS",
                    "0x1Fe39Cc2BF28E7FEced3dF486D809453a5e56945",
                )),
                token_address: Some(envv(
                    "BASE_SEPOLIA_TOKEN_ADDRESS",
                    "0x26495582eB6A60c54Cd6813eA9BCFfd54A1Bb37A",
                )),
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
                bridge_address: Some(envv(
                    "FETCHHUB_DORADO_BRIDGE_ADDRESS",
                    "fetch10egmlmc3j6wygy7qe6zdh4k4pd68gw6sg6kgwjwdntsa4tq9k36s2xrnpz",
                )),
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
                bridge_address: Some(envv(
                    "CARDANO_PREPROD_BRIDGE_ADDRESS",
                    "addr_test1wrhfqxewv4uyvw7c4de3amzkrupcuvg2rag83e8y47q5mccnt2ztq",
                )),
                token_address: None,
                can_send: false,
            },
        ];

        Config {
            api_url: envv("ASI_BRIDGE_API_URL", "http://3.238.228.209:3001"),
            asi_validator_url: envv("ASI_VALIDATOR_URL", "http://202.181.159.96:40413"),
            asi_observer_url: envv("ASI_OBSERVER_URL", "http://202.181.159.96:40453"),
            // Matches the deployed oracle (helm values.yaml). Note: some old
            // API rows reference a stale pre-reset URI — this one is live.
            asi_bridge_uri: envv(
                "ASI_BRIDGE_URI",
                "rho:id:rwmk8ohdbenaqayumpusyqycb6sqgepuyxk7kq4doirdhyoq6mtzyc",
            ),
            asi_shard_id: envv("ASI_SHARD_ID", "root"),
            recipient: setting("ASI_BRIDGE_RECIPIENT"),
            chains,
        }
    }

    pub fn chain(&self, key: &str) -> Option<&Chain> {
        let k = key.to_ascii_lowercase();
        self.chains.iter().find(|c| {
            c.key.to_ascii_lowercase() == k
                || c.label.to_ascii_lowercase() == k
                || c.short.to_ascii_lowercase() == k
                || c.route_id.to_string() == k
        })
    }

    pub fn chain_by_route(&self, route_id: &str) -> Option<&Chain> {
        self.chains.iter().find(|c| c.route_id.to_string() == route_id)
    }

    pub fn chain_name(&self, route_id: &str) -> String {
        self.chain_by_route(route_id)
            .map(|c| c.label.to_string())
            .unwrap_or_else(|| route_id.to_string())
    }

    pub fn evm_key(&self) -> Option<String> {
        setting("ASI_BRIDGE_EVM_KEY")
    }

    pub fn asi_key(&self) -> Option<String> {
        setting("ASI_BRIDGE_ASI_KEY")
    }
}

#[cfg(test)]
mod tests {
    use super::updated_config_content;

    #[test]
    fn config_updates_preserve_comments_and_unknown_values() {
        let existing = "# bridge config\nexport ASI_BRIDGE_API_URL=old\nUNKNOWN=keep\n";
        let updated = updated_config_content(
            existing,
            &[("ASI_BRIDGE_API_URL", "new"), ("ASI_BRIDGE_RECIPIENT", "fetch1abc")],
        );
        assert!(updated.contains("# bridge config\n"));
        assert!(updated.contains("ASI_BRIDGE_API_URL=new\n"));
        assert!(updated.contains("UNKNOWN=keep\n"));
        assert!(updated.contains("ASI_BRIDGE_RECIPIENT=fetch1abc\n"));
    }
}
