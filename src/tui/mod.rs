//! Ratatui TUI: Bridge form + Pipeline + Explorer + Config views, mirroring the
//! asi-bridge-ui webapp (livemap intentionally omitted).

mod ui;

use std::time::Duration;

use anyhow::Result;
use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::widgets::TableState;
use tokio::sync::mpsc;

use crate::amount::format_amount;
use crate::api::{ApiClient, BridgeMessage, BridgeStatus};
use crate::asi::AsiKey;
use crate::bridge_op::{self, LockOutcome};
use crate::config::{ChainKind, Config, SHARED_DECIMALS};
use crate::evm;

const POLL_INTERVAL: Duration = Duration::from_secs(5);
const PAGE_LIMIT: u32 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Bridge,
    Pipeline,
    Explorer,
    Config,
}

impl Tab {
    pub fn title(&self) -> &'static str {
        match self {
            Tab::Bridge => "Bridge",
            Tab::Pipeline => "Pipeline",
            Tab::Explorer => "Explorer",
            Tab::Config => "Config",
        }
    }
    fn next(&self) -> Tab {
        match self {
            Tab::Bridge => Tab::Pipeline,
            Tab::Pipeline => Tab::Explorer,
            Tab::Explorer => Tab::Config,
            Tab::Config => Tab::Bridge,
        }
    }
    fn prev(&self) -> Tab {
        match self {
            Tab::Bridge => Tab::Config,
            Tab::Pipeline => Tab::Bridge,
            Tab::Explorer => Tab::Pipeline,
            Tab::Config => Tab::Explorer,
        }
    }
}

pub struct ConfigItem {
    pub key: &'static str,
    pub label: &'static str,
    pub value: String,
    pub secret: bool,
}

fn config_items(cfg: &Config) -> Vec<ConfigItem> {
    let chain_value = |chain: &str, field: fn(&crate::config::Chain) -> &Option<String>| {
        cfg.chain(chain).and_then(|c| field(c).clone()).unwrap_or_default()
    };
    vec![
        ConfigItem { key: "ASI_BRIDGE_RECIPIENT", label: "Receiving address", value: cfg.recipient.clone().unwrap_or_default(), secret: false },
        ConfigItem { key: "ASI_BRIDGE_EVM_KEY", label: "EVM signing key", value: cfg.evm_key().unwrap_or_default(), secret: true },
        ConfigItem { key: "ASI_BRIDGE_ASI_KEY", label: "ASI signing key", value: cfg.asi_key().unwrap_or_default(), secret: true },
        ConfigItem { key: "ASI_BRIDGE_API_URL", label: "Bridge API", value: cfg.api_url.clone(), secret: false },
        ConfigItem { key: "ASI_VALIDATOR_URL", label: "ASI validator", value: cfg.asi_validator_url.clone(), secret: false },
        ConfigItem { key: "ASI_OBSERVER_URL", label: "ASI observer", value: cfg.asi_observer_url.clone(), secret: false },
        ConfigItem { key: "ASI_BRIDGE_URI", label: "ASI bridge URI", value: cfg.asi_bridge_uri.clone(), secret: false },
        ConfigItem { key: "ASI_SHARD_ID", label: "ASI shard", value: cfg.asi_shard_id.clone(), secret: false },
        ConfigItem { key: "SEPOLIA_RPC_URL", label: "Sepolia RPC", value: chain_value("sepolia", |c| &c.rpc_url), secret: false },
        ConfigItem { key: "SEPOLIA_BRIDGE_ADDRESS", label: "Sepolia bridge", value: chain_value("sepolia", |c| &c.bridge_address), secret: false },
        ConfigItem { key: "SEPOLIA_TOKEN_ADDRESS", label: "Sepolia token", value: chain_value("sepolia", |c| &c.token_address), secret: false },
        ConfigItem { key: "BASE_SEPOLIA_RPC_URL", label: "Base RPC", value: chain_value("baseSepolia", |c| &c.rpc_url), secret: false },
        ConfigItem { key: "BASE_SEPOLIA_BRIDGE_ADDRESS", label: "Base bridge", value: chain_value("baseSepolia", |c| &c.bridge_address), secret: false },
        ConfigItem { key: "BASE_SEPOLIA_TOKEN_ADDRESS", label: "Base token", value: chain_value("baseSepolia", |c| &c.token_address), secret: false },
        ConfigItem { key: "FETCHHUB_DORADO_BRIDGE_ADDRESS", label: "FetchHub bridge", value: chain_value("fetchhubDorado", |c| &c.bridge_address), secret: false },
        ConfigItem { key: "CARDANO_PREPROD_BRIDGE_ADDRESS", label: "Cardano bridge", value: chain_value("cardanoPreprod", |c| &c.bridge_address), secret: false },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeField {
    SourceChain,
    DestChain,
    Amount,
    Recipient,
    Submit,
}

impl BridgeField {
    fn next(&self) -> Self {
        match self {
            BridgeField::SourceChain => BridgeField::DestChain,
            BridgeField::DestChain => BridgeField::Amount,
            BridgeField::Amount => BridgeField::Recipient,
            BridgeField::Recipient => BridgeField::Submit,
            BridgeField::Submit => BridgeField::SourceChain,
        }
    }
    fn prev(&self) -> Self {
        match self {
            BridgeField::SourceChain => BridgeField::Submit,
            BridgeField::DestChain => BridgeField::SourceChain,
            BridgeField::Amount => BridgeField::DestChain,
            BridgeField::Recipient => BridgeField::Amount,
            BridgeField::Submit => BridgeField::Recipient,
        }
    }
}

pub const SORT_FIELDS: &[&str] = &["time", "status", "source", "dest", "amount"];
pub const STATUS_FILTERS: &[&str] = &[
    "all",
    "detected",
    "finalized",
    "verified",
    "relayed",
    "finality_failed",
    "verify_failed",
    "relay_failed",
];

pub enum AppEvent {
    Input(KeyEvent),
    Data(Result<(Vec<BridgeMessage>, BridgeStatus), String>),
    LockProgress(String),
    LockDone(Box<Result<LockOutcome, String>>),
    ChainInfo { src_idx: usize, dst_idx: usize, src_balance: Option<String>, dest_liq: Option<String> },
    Tick,
}

pub struct App {
    pub cfg: Config,
    pub tab: Tab,
    pub should_quit: bool,

    // shared data
    pub messages: Vec<BridgeMessage>,
    pub status: BridgeStatus,
    pub api_error: Option<String>,
    pub last_refresh: Option<chrono::DateTime<chrono::Utc>>,

    // bridge form
    pub src_idx: usize,
    pub dst_idx: usize,
    pub amount: String,
    pub recipient: String,
    pub field: BridgeField,
    pub submitting: bool,
    pub log: Vec<String>,
    pub tracking_hash: Option<String>,
    pub src_balance: Option<String>,
    pub dest_liq: Option<String>,

    // pipeline
    pub pipe_col: usize,
    pub pipe_sel: usize,

    // explorer
    pub table_state: TableState,
    pub search: String,
    pub search_mode: bool,
    pub status_filter: usize,
    pub sort_field: usize,
    pub sort_desc: bool,

    pub detail: Option<BridgeMessage>,

    // config editor
    pub config_items: Vec<ConfigItem>,
    pub config_selected: usize,
    pub config_editing: bool,
    pub config_edit_original: String,
    pub config_show_secrets: bool,
    pub config_message: Option<String>,

    events_tx: mpsc::UnboundedSender<AppEvent>,
    api: ApiClient,
    info_gen: u64,
}

impl App {
    fn new(cfg: Config, events_tx: mpsc::UnboundedSender<AppEvent>) -> Self {
        let api = ApiClient::new(&cfg.api_url);
        let config_items = config_items(&cfg);
        // default route mirrors the webapp: ASI → first non-ASI dest
        let src_idx = 0;
        let dst_idx = cfg.chains.iter().position(|c| c.key == "fetchhubDorado").unwrap_or(1);
        App {
            cfg,
            tab: Tab::Bridge,
            should_quit: false,
            messages: Vec::new(),
            status: BridgeStatus::default(),
            api_error: None,
            last_refresh: None,
            src_idx,
            dst_idx,
            amount: String::new(),
            recipient: String::new(),
            field: BridgeField::SourceChain,
            submitting: false,
            log: Vec::new(),
            tracking_hash: None,
            src_balance: None,
            dest_liq: None,
            pipe_col: 0,
            pipe_sel: 0,
            table_state: TableState::default(),
            search: String::new(),
            search_mode: false,
            status_filter: 0,
            sort_field: 0,
            sort_desc: true,
            detail: None,
            config_items,
            config_selected: 0,
            config_editing: false,
            config_edit_original: String::new(),
            config_show_secrets: false,
            config_message: None,
            events_tx,
            api,
            info_gen: 0,
        }
    }

    // ---- derived data ---------------------------------------------------

    pub fn pipeline_columns(&self) -> [Vec<&BridgeMessage>; 4] {
        let mut cols: [Vec<&BridgeMessage>; 4] = [vec![], vec![], vec![], vec![]];
        for m in &self.messages {
            match m.effective_status() {
                "detected" | "finalizing" => cols[0].push(m),
                "finalized" | "verifying" => cols[1].push(m),
                "verified" | "relaying" => cols[2].push(m),
                "relayed" => cols[3].push(m),
                _ => {}
            }
        }
        cols
    }

    pub fn failed_messages(&self) -> Vec<&BridgeMessage> {
        self.messages.iter().filter(|m| m.is_failed()).collect()
    }

    pub fn explorer_rows(&self) -> Vec<&BridgeMessage> {
        let filter = STATUS_FILTERS[self.status_filter];
        let needle = self.search.to_lowercase();
        let mut rows: Vec<&BridgeMessage> = self
            .messages
            .iter()
            .filter(|m| filter == "all" || m.effective_status() == filter)
            .filter(|m| {
                if needle.is_empty() {
                    return true;
                }
                m.display_src_tx().to_lowercase().contains(&needle)
                    || m.source_tx_hash.to_lowercase().contains(&needle)
                    || m.recipient().to_lowercase().contains(&needle)
                    || self.cfg.chain_name(&m.source_chain).to_lowercase().contains(&needle)
                    || self.cfg.chain_name(&m.destination_chain).to_lowercase().contains(&needle)
                    || m.source_chain.contains(&needle)
                    || m.destination_chain.contains(&needle)
            })
            .collect();
        rows.sort_by(|a, b| {
            let ord = match SORT_FIELDS[self.sort_field] {
                "status" => a.effective_status().cmp(b.effective_status()),
                "source" => self.cfg.chain_name(&a.source_chain).cmp(&self.cfg.chain_name(&b.source_chain)),
                "dest" => self
                    .cfg
                    .chain_name(&a.destination_chain)
                    .cmp(&self.cfg.chain_name(&b.destination_chain)),
                "amount" => a.amount_shared(&self.cfg).cmp(&b.amount_shared(&self.cfg)),
                _ => a.timestamp().cmp(&b.timestamp()),
            };
            if self.sort_desc {
                ord.reverse()
            } else {
                ord
            }
        });
        rows
    }

    pub fn can_submit(&self) -> bool {
        !self.submitting
            && self.cfg.chains[self.src_idx].can_send
            && self.src_idx != self.dst_idx
            && !self.amount.trim().is_empty()
            && !self.recipient.trim().is_empty()
    }

    fn push_log(&mut self, line: String) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        self.log.push(format!("[{ts}] {line}"));
        if self.log.len() > 200 {
            self.log.drain(..self.log.len() - 200);
        }
    }

    // ---- async side effects ---------------------------------------------

    fn spawn_refresh(&self) {
        let api = self.api.clone();
        let tx = self.events_tx.clone();
        tokio::spawn(async move {
            let res = async {
                let (msgs, status) = tokio::try_join!(api.all_messages(PAGE_LIMIT), api.status())?;
                Ok::<_, anyhow::Error>((msgs, status))
            }
            .await
            .map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::Data(res));
        });
    }

    fn spawn_chain_info(&mut self) {
        self.info_gen += 1;
        self.src_balance = None;
        self.dest_liq = None;
        let cfg = self.cfg.clone();
        let (src_idx, dst_idx) = (self.src_idx, self.dst_idx);
        let tx = self.events_tx.clone();
        tokio::spawn(async move {
            let src = &cfg.chains[src_idx];
            let dst = &cfg.chains[dst_idx];
            let src_balance = match src.kind {
                ChainKind::Evm => match cfg.evm_key().and_then(|k| evm::signer_address(&k).ok()) {
                    Some(addr) => evm::token_balance(src, addr)
                        .await
                        .ok()
                        .map(|raw| crate::cli::shared_display(raw, src.decimals)),
                    None => None,
                },
                ChainKind::Asi => match cfg.asi_key().and_then(|k| AsiKey::from_hex(&k).ok()) {
                    Some(key) => {
                        let client = crate::asi::AsiClient::new(
                            &cfg.asi_validator_url,
                            &cfg.asi_observer_url,
                            &cfg.asi_shard_id,
                        );
                        client
                            .balance(&key.rev_address)
                            .await
                            .ok()
                            .map(|raw| crate::cli::shared_display(raw, src.decimals))
                    }
                    None => None,
                },
                _ => None,
            };
            let dest_liq = bridge_op::dest_liquidity_shared(&cfg, dst)
                .await
                .ok()
                .flatten()
                .map(|v| format_amount(v, SHARED_DECIMALS));
            let _ = tx.send(AppEvent::ChainInfo { src_idx, dst_idx, src_balance, dest_liq });
        });
    }

    fn default_recipient(&self) -> Option<String> {
        if let Some(recipient) = &self.cfg.recipient {
            return Some(recipient.clone());
        }
        let dst = &self.cfg.chains[self.dst_idx];
        match dst.kind {
            ChainKind::Evm => self
                .cfg
                .evm_key()
                .and_then(|k| evm::signer_address(&k).ok())
                .map(|a| a.to_string()),
            ChainKind::Asi => self
                .cfg
                .asi_key()
                .and_then(|k| AsiKey::from_hex(&k).ok())
                .map(|k| k.rev_address),
            _ => None,
        }
    }

    fn submit(&mut self) {
        if !self.can_submit() {
            if self.src_idx == self.dst_idx {
                self.push_log("source and destination must differ".into());
            } else if !self.cfg.chains[self.src_idx].can_send {
                self.push_log(format!(
                    "sending from {} needs a wallet extension — use the webapp",
                    self.cfg.chains[self.src_idx].label
                ));
            }
            return;
        }
        let src = self.cfg.chains[self.src_idx].clone();
        let dst = self.cfg.chains[self.dst_idx].clone();
        // preflight validation for immediate feedback
        if let Err(e) = bridge_op::validate_recipient(&dst, &self.recipient) {
            self.push_log(format!("✘ {e}"));
            return;
        }
        if let Err(e) = bridge_op::parse_native_amount(&src, &self.amount) {
            self.push_log(format!("✘ {e}"));
            return;
        }
        self.submitting = true;
        self.tracking_hash = None;
        self.push_log(format!(
            "bridging {} ASI  {} → {}  to {}",
            self.amount.trim(),
            src.label,
            dst.label,
            self.recipient.trim()
        ));
        let cfg = self.cfg.clone();
        let amount = self.amount.trim().to_string();
        let recipient = self.recipient.trim().to_string();
        let tx = self.events_tx.clone();
        tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::unbounded_channel::<String>();
            let fwd = tx.clone();
            let fwd_task = tokio::spawn(async move {
                while let Some(line) = prx.recv().await {
                    let _ = fwd.send(AppEvent::LockProgress(line));
                }
            });
            let res = bridge_op::submit_lock(&cfg, &src, &dst, &amount, &recipient, Some(ptx))
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = fwd_task.await;
            let _ = tx.send(AppEvent::LockDone(Box::new(res)));
        });
    }

    // ---- event handling ---------------------------------------------------

    fn handle_event(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::Input(key) => self.handle_key(key),
            AppEvent::Data(Ok((msgs, status))) => {
                self.messages = msgs;
                self.status = status;
                self.api_error = None;
                self.last_refresh = Some(chrono::Utc::now());
            }
            AppEvent::Data(Err(e)) => {
                self.api_error = Some(e);
            }
            AppEvent::LockProgress(line) => self.push_log(line),
            AppEvent::LockDone(res) => {
                self.submitting = false;
                match *res {
                    Ok(outcome) => {
                        self.push_log(format!("✔ {}", outcome.summary));
                        if let Some(t) = &outcome.tracking_hash {
                            self.push_log(format!("tracking key: {t} — watch it in Pipeline/Explorer"));
                        }
                        self.tracking_hash = outcome.tracking_hash;
                        self.spawn_refresh();
                        self.spawn_chain_info();
                    }
                    Err(e) => self.push_log(format!("✘ {e}")),
                }
            }
            AppEvent::ChainInfo { src_idx, dst_idx, src_balance, dest_liq } => {
                if src_idx == self.src_idx && dst_idx == self.dst_idx {
                    self.src_balance = src_balance;
                    self.dest_liq = dest_liq;
                }
            }
            AppEvent::Tick => {}
        }
    }

    fn editing_text(&self) -> bool {
        (self.tab == Tab::Bridge
            && matches!(self.field, BridgeField::Amount | BridgeField::Recipient))
            || (self.tab == Tab::Explorer && self.search_mode)
            || (self.tab == Tab::Config && self.config_editing)
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        // detail popup swallows keys
        if self.detail.is_some() {
            if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                self.detail = None;
            }
            return;
        }
        // global
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }
        if !self.editing_text() {
            match key.code {
                KeyCode::Char('q') => {
                    self.should_quit = true;
                    return;
                }
                KeyCode::Char('1') => {
                    self.tab = Tab::Bridge;
                    return;
                }
                KeyCode::Char('2') => {
                    self.tab = Tab::Pipeline;
                    return;
                }
                KeyCode::Char('3') => {
                    self.tab = Tab::Explorer;
                    return;
                }
                KeyCode::Char('4') => {
                    self.tab = Tab::Config;
                    return;
                }
                KeyCode::Char('r') => {
                    self.spawn_refresh();
                    return;
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Tab => {
                self.tab = self.tab.next();
                return;
            }
            KeyCode::BackTab => {
                self.tab = self.tab.prev();
                return;
            }
            _ => {}
        }
        match self.tab {
            Tab::Bridge => self.handle_bridge_key(key),
            Tab::Pipeline => self.handle_pipeline_key(key),
            Tab::Explorer => self.handle_explorer_key(key),
            Tab::Config => self.handle_config_key(key),
        }
    }

    fn cycle_chain(&mut self, source: bool, delta: i64) {
        let n = self.cfg.chains.len() as i64;
        let cur = if source { self.src_idx } else { self.dst_idx } as i64;
        let new = (cur + delta).rem_euclid(n) as usize;
        if source {
            self.src_idx = new;
        } else {
            self.dst_idx = new;
        }
        // landing on the other endpoint pushes it one further along
        if self.src_idx == self.dst_idx {
            let bumped = ((new as i64 + delta).rem_euclid(n)) as usize;
            if source {
                self.dst_idx = bumped;
            } else {
                self.src_idx = bumped;
            }
        }
        if self.recipient.trim().is_empty() {
            if let Some(r) = self.default_recipient() {
                self.recipient = r;
            }
        }
        self.spawn_chain_info();
    }

    fn handle_bridge_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.field = self.field.prev(),
            KeyCode::Down => self.field = self.field.next(),
            KeyCode::Enter => match self.field {
                BridgeField::Submit => self.submit(),
                _ => self.field = self.field.next(),
            },
            KeyCode::Left | KeyCode::Right => {
                let delta = if key.code == KeyCode::Left { -1 } else { 1 };
                match self.field {
                    BridgeField::SourceChain => self.cycle_chain(true, delta),
                    BridgeField::DestChain => self.cycle_chain(false, delta),
                    _ => {}
                }
            }
            KeyCode::Backspace => match self.field {
                BridgeField::Amount => {
                    self.amount.pop();
                }
                BridgeField::Recipient => {
                    self.recipient.pop();
                }
                _ => {}
            },
            KeyCode::Char(c) => match self.field {
                BridgeField::Amount => {
                    if c.is_ascii_digit() || (c == '.' && !self.amount.contains('.')) {
                        self.amount.push(c);
                    }
                }
                BridgeField::Recipient => {
                    if !c.is_control() {
                        self.recipient.push(c);
                    }
                }
                BridgeField::SourceChain | BridgeField::DestChain if c == ' ' => {
                    std::mem::swap(&mut self.src_idx, &mut self.dst_idx);
                    self.spawn_chain_info();
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn handle_pipeline_key(&mut self, key: KeyEvent) {
        let col_len = {
            let cols = self.pipeline_columns();
            cols[self.pipe_col].len()
        };
        match key.code {
            KeyCode::Left => {
                self.pipe_col = self.pipe_col.saturating_sub(1);
                self.pipe_sel = 0;
            }
            KeyCode::Right => {
                self.pipe_col = (self.pipe_col + 1).min(3);
                self.pipe_sel = 0;
            }
            KeyCode::Up => self.pipe_sel = self.pipe_sel.saturating_sub(1),
            KeyCode::Down => {
                if col_len > 0 {
                    self.pipe_sel = (self.pipe_sel + 1).min(col_len - 1);
                }
            }
            KeyCode::Enter => {
                let msg = self.pipeline_columns()[self.pipe_col]
                    .get(self.pipe_sel)
                    .map(|m| (*m).clone());
                if let Some(m) = msg {
                    self.detail = Some(m);
                }
            }
            _ => {}
        }
    }

    fn handle_explorer_key(&mut self, key: KeyEvent) {
        if self.search_mode {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.search_mode = false,
                KeyCode::Backspace => {
                    self.search.pop();
                }
                KeyCode::Char(c) if !c.is_control() => self.search.push(c),
                _ => {}
            }
            return;
        }
        let len = self.explorer_rows().len();
        match key.code {
            KeyCode::Char('/') => {
                self.search_mode = true;
                self.search.clear();
            }
            KeyCode::Char('f') => {
                self.status_filter = (self.status_filter + 1) % STATUS_FILTERS.len();
                self.table_state.select(Some(0));
            }
            KeyCode::Char('s') => {
                self.sort_field = (self.sort_field + 1) % SORT_FIELDS.len();
            }
            KeyCode::Char('o') => self.sort_desc = !self.sort_desc,
            KeyCode::Esc => {
                self.search.clear();
            }
            KeyCode::Up => {
                let cur = self.table_state.selected().unwrap_or(0);
                self.table_state.select(Some(cur.saturating_sub(1)));
            }
            KeyCode::Down => {
                let cur = self.table_state.selected().unwrap_or(0);
                if len > 0 {
                    self.table_state.select(Some((cur + 1).min(len - 1)));
                }
            }
            KeyCode::PageUp => {
                let cur = self.table_state.selected().unwrap_or(0);
                self.table_state.select(Some(cur.saturating_sub(10)));
            }
            KeyCode::PageDown => {
                let cur = self.table_state.selected().unwrap_or(0);
                if len > 0 {
                    self.table_state.select(Some((cur + 10).min(len - 1)));
                }
            }
            KeyCode::Enter => {
                if let Some(sel) = self.table_state.selected() {
                    let msg = self.explorer_rows().get(sel).map(|m| (*m).clone());
                    if let Some(m) = msg {
                        self.detail = Some(m);
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_config_key(&mut self, key: KeyEvent) {
        if self.config_editing {
            match key.code {
                KeyCode::Esc => {
                    self.config_items[self.config_selected].value = self.config_edit_original.clone();
                    self.config_editing = false;
                }
                KeyCode::Enter => self.config_editing = false,
                KeyCode::Backspace => {
                    self.config_items[self.config_selected].value.pop();
                }
                KeyCode::Char(c) if !c.is_control() => {
                    self.config_items[self.config_selected].value.push(c);
                }
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Up => self.config_selected = self.config_selected.saturating_sub(1),
            KeyCode::Down => {
                self.config_selected = (self.config_selected + 1).min(self.config_items.len() - 1);
            }
            KeyCode::Enter => {
                self.config_edit_original = self.config_items[self.config_selected].value.clone();
                self.config_editing = true;
                self.config_message = None;
            }
            KeyCode::Char('v') => self.config_show_secrets = !self.config_show_secrets,
            KeyCode::Char('s') => self.save_config(),
            _ => {}
        }
    }

    fn save_config(&mut self) {
        let values: Vec<(&str, &str)> = self
            .config_items
            .iter()
            .map(|item| (item.key, item.value.as_str()))
            .collect();
        match crate::config::save_config_values(&values) {
            Ok(path) => {
                let recipient = self
                    .config_items
                    .iter()
                    .find(|item| item.key == "ASI_BRIDGE_RECIPIENT")
                    .map(|item| item.value.trim().to_string())
                    .unwrap_or_default();
                self.cfg.recipient = (!recipient.is_empty()).then_some(recipient.clone());
                if !recipient.is_empty() {
                    self.recipient = recipient;
                }
                self.config_message = Some(format!("saved {} — restart to apply endpoint/key changes", path.display()));
            }
            Err(error) => self.config_message = Some(format!("save failed: {error:#}")),
        }
    }
}

pub async fn run(cfg: Config) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let mut app = App::new(cfg, tx.clone());
    if let Some(r) = app.default_recipient() {
        app.recipient = r;
    }
    app.spawn_refresh();
    app.spawn_chain_info();

    // input reader thread
    {
        let tx = tx.clone();
        std::thread::spawn(move || loop {
            match crossterm::event::read() {
                Ok(CtEvent::Key(key)) => {
                    if tx.send(AppEvent::Input(key)).is_err() {
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        });
    }

    // periodic refresh + render tick
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(POLL_INTERVAL);
            loop {
                interval.tick().await;
                if tx.send(AppEvent::Tick).is_err() {
                    break;
                }
            }
        });
    }

    let mut terminal = ratatui::init();
    let result = async {
        let mut last_poll = std::time::Instant::now();
        loop {
            terminal.draw(|f| ui::draw(f, &mut app))?;
            let Some(ev) = rx.recv().await else { break };
            if matches!(ev, AppEvent::Tick) && last_poll.elapsed() >= POLL_INTERVAL {
                last_poll = std::time::Instant::now();
                app.spawn_refresh();
            }
            app.handle_event(ev);
            // drain any queued events before redrawing
            while let Ok(ev) = rx.try_recv() {
                app.handle_event(ev);
            }
            if app.should_quit {
                break;
            }
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    ratatui::restore();
    result
}
