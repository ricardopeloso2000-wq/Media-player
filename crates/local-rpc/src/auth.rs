use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};
use url::Url;
use uuid::Uuid;

use crate::error::LocalRpcError;

/// Allowed URL schemes for media playback and subtitle tracks.
pub const ALLOWED_MEDIA_PROTOCOLS: &[&str] = &[
    "http", "https", "rtsp", "rtmp", "rtmps", "srt", "udp", "mms", "mmsh", "file",
];

const DEFAULT_PROMPT_TIMEOUT_SECS: u64 = 120;
const STORE_SCHEMA_VERSION: u32 = 1;

/// Trust tier associated with the caller submitting a playback or control command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallerTrust {
    /// Local OS file association, `.m3u` open, CLI argument, or Tauri internal action.
    LocalTrustedCli,
    /// Configured paired Browser Extension identified by extension ID or shared token.
    PairedExtension { extension_id: String },
    /// Explicitly user-approved web origin (`https://...` or `http://...`).
    ApprovedWebOrigin { origin: String },
}

impl CallerTrust {
    /// Returns `true` only for local trusted CLI / OS file-association opens.
    ///
    /// Remote/web callers and browser extensions over RPC always have `allow_file_url = false`.
    pub fn allow_file_url(&self) -> bool {
        matches!(self, Self::LocalTrustedCli)
    }

    /// Canonical origin string if the caller came from a web or extension origin.
    pub fn origin(&self) -> Option<&str> {
        match self {
            Self::LocalTrustedCli => None,
            Self::PairedExtension { .. } => None,
            Self::ApprovedWebOrigin { origin } => Some(origin.as_str()),
        }
    }
}

/// Classification of a normalized HTTP/WebSocket `Origin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginKind {
    WebHttp,
    WebHttps,
    BrowserExtension {
        scheme: String,
        extension_id: String,
    },
}

/// Canonicalized caller origin and display domain for HUD prompts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedOrigin {
    pub origin: String,
    pub domain: String,
    pub kind: OriginKind,
}

/// Validates and normalizes an HTTP/WebSocket `Origin` string.
///
/// Rejects `"null"`, `file://`, non-HTTP/extension schemes, credentials, queries, fragments,
/// and non-root paths. Preserves non-default ports for `http://` and `https://` and preserves
/// extension IDs for `chrome-extension://` / `moz-extension://` / `safari-web-extension://`.
pub fn parse_and_normalize_origin(raw: &str) -> Result<NormalizedOrigin, LocalRpcError> {
    if raw.is_empty() || raw.trim() != raw || raw.eq_ignore_ascii_case("null") {
        return Err(LocalRpcError::InvalidOrigin(raw.to_string()));
    }

    let parsed = Url::parse(raw).map_err(|_| LocalRpcError::InvalidOrigin(raw.to_string()))?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(LocalRpcError::InvalidOrigin(raw.to_string()));
    }

    let path = parsed.path();
    if !path.is_empty() && path != "/" {
        return Err(LocalRpcError::InvalidOrigin(raw.to_string()));
    }

    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| LocalRpcError::InvalidOrigin(raw.to_string()))?
        .to_ascii_lowercase();

    match scheme.as_str() {
        "http" | "https" => {
            let host_port = match parsed.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            };
            let origin = format!("{scheme}://{host_port}");
            let kind = if scheme == "https" {
                OriginKind::WebHttps
            } else {
                OriginKind::WebHttp
            };
            Ok(NormalizedOrigin {
                origin,
                domain: host_port,
                kind,
            })
        }
        "chrome-extension" | "moz-extension" | "safari-web-extension" | "extension" => {
            if parsed.port().is_some() {
                return Err(LocalRpcError::InvalidOrigin(raw.to_string()));
            }
            let origin = format!("{scheme}://{host}");
            Ok(NormalizedOrigin {
                origin: origin.clone(),
                domain: origin,
                kind: OriginKind::BrowserExtension {
                    scheme,
                    extension_id: host,
                },
            })
        }
        _ => Err(LocalRpcError::InvalidOrigin(raw.to_string())),
    }
}

/// Validates a media or subtitle URL against `ALLOWED_MEDIA_PROTOCOLS` and `allow_file_url`.
pub fn validate_media_url(
    raw_url: &str,
    field_name: &str,
    allow_file_url: bool,
) -> Result<Url, LocalRpcError> {
    if raw_url.trim().is_empty() {
        return Err(LocalRpcError::InvalidPayload(format!(
            "{field_name} must be a non-empty string"
        )));
    }

    let parsed = Url::parse(raw_url).map_err(|err| {
        LocalRpcError::InvalidPayload(format!("{field_name} must be a valid URL: {err}"))
    })?;

    let scheme = parsed.scheme().to_ascii_lowercase();
    if !ALLOWED_MEDIA_PROTOCOLS.contains(&scheme.as_str()) {
        return Err(LocalRpcError::UnsupportedScheme(scheme));
    }

    if scheme == "file" && !allow_file_url {
        return Err(LocalRpcError::FileUrlForbidden(raw_url.to_string()));
    }

    Ok(parsed)
}

/// Returns `true` if the HTTP `Origin` header belongs to the trusted Tauri HUD itself
/// (or is absent for local IPC/test harness calls). External web origins are never trusted
/// to submit `/v1/auth/decision`.
pub fn is_trusted_hud_origin(raw_origin: Option<&str>) -> bool {
    let Some(raw) = raw_origin else {
        return true;
    };
    let Ok(parsed) = Url::parse(raw) else {
        return false;
    };
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    let path = parsed.path();
    if !path.is_empty() && path != "/" {
        return false;
    }
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    matches!(
        (scheme.as_str(), host.as_str()),
        ("tauri", "localhost") | ("http", "tauri.localhost") | ("https", "tauri.localhost")
    )
}

/// Normalizes an extension identifier, accepting either a raw ID (`abcd...`) or an extension
/// origin URL (`chrome-extension://abcd...`).
pub fn normalize_extension_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        let parsed = parse_and_normalize_origin(trimmed).ok()?;
        match parsed.kind {
            OriginKind::BrowserExtension { extension_id, .. } => Some(extension_id),
            _ => None,
        }
    } else {
        Some(trimmed.to_ascii_lowercase())
    }
}

/// Configuration for [`OriginAuthStore`].
#[derive(Debug, Clone)]
pub struct AuthConfig {
    /// Extension IDs (lowercased) that are automatically trusted without prompting.
    pub paired_extension_ids: HashSet<String>,
    /// Shared extension bearer/hello tokens that are automatically trusted.
    pub paired_extension_tokens: HashSet<String>,
    /// Optional opt-in to trust any `chrome-extension://` / `moz-extension://` origin.
    pub trust_any_extension_scheme: bool,
    /// Optional opt-in to trust `http://127.0.0.1:*` / `http://localhost:*` without prompting.
    pub trust_loopback_http: bool,
    /// Timeout when waiting on an interactive `"Allow <domain>?"` prompt.
    pub prompt_timeout: Duration,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            paired_extension_ids: HashSet::new(),
            paired_extension_tokens: HashSet::new(),
            trust_any_extension_scheme: false,
            trust_loopback_http: false,
            prompt_timeout: Duration::from_secs(DEFAULT_PROMPT_TIMEOUT_SECS),
        }
    }
}

impl AuthConfig {
    /// Registers a paired browser extension ID (either raw ID or `chrome-extension://<id>`).
    pub fn with_paired_extension_id(mut self, ext_id: impl AsRef<str>) -> Self {
        if let Some(norm) = normalize_extension_id(ext_id.as_ref()) {
            self.paired_extension_ids.insert(norm);
        }
        self
    }

    /// Registers a paired browser extension shared token.
    pub fn with_paired_extension_token(mut self, token: impl Into<String>) -> Self {
        let token = token.into();
        if !token.trim().is_empty() {
            self.paired_extension_tokens.insert(token);
        }
        self
    }

    /// Controls whether any `chrome-extension://` / `moz-extension://` origin is trusted.
    pub fn with_trust_any_extension_scheme(mut self, enabled: bool) -> Self {
        self.trust_any_extension_scheme = enabled;
        self
    }

    /// Controls whether loopback HTTP (`localhost` / `127.0.0.1`) origins skip prompting.
    pub fn with_trust_loopback_http(mut self, enabled: bool) -> Self {
        self.trust_loopback_http = enabled;
        self
    }

    /// Sets how long `await_approval` waits for a user decision.
    pub fn with_prompt_timeout(mut self, timeout: Duration) -> Self {
        self.prompt_timeout = timeout;
        self
    }
}

/// Persisted record for a user-approved web origin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedOriginRecord {
    pub origin: String,
    pub domain: String,
    pub token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    pub approved_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
}

/// On-disk JSON representation for approved and blocked origins.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedAuthData {
    pub version: u32,
    #[serde(default)]
    pub approved_origins: Vec<ApprovedOriginRecord>,
    #[serde(default)]
    pub denied_origins: Vec<String>,
}

impl Default for PersistedAuthData {
    fn default() -> Self {
        Self {
            version: STORE_SCHEMA_VERSION,
            approved_origins: Vec::new(),
            denied_origins: Vec::new(),
        }
    }
}

/// One-time HUD toast payload emitted when an unknown web origin requests RPC access.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuthPrompt {
    pub prompt_id: String,
    pub origin: String,
    pub domain: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    pub message: String,
    pub created_at: DateTime<Utc>,
}

/// Decision posted by the desktop HUD (`POST /v1/auth/decision`) or internal Tauri command.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuthDecisionRequest {
    #[serde(default)]
    pub prompt_id: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    pub approved: bool,
    /// When `approved == false` and `remember == true`, persistently blocks this origin.
    #[serde(default)]
    pub remember: bool,
}

/// Resolution emitted to both the desktop HUD and waiting RPC connections.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuthDecisionResult {
    pub prompt_id: String,
    pub origin: String,
    pub approved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// Immediate outcome of checking an HTTP or WebSocket caller against the security boundary.
#[derive(Debug, Clone)]
pub enum AccessDecision {
    Allowed {
        trust: CallerTrust,
        origin: Option<String>,
        token: Option<String>,
    },
    NeedsApproval {
        prompt: AuthPrompt,
    },
    Denied {
        origin: String,
        reason: String,
    },
}

struct PendingPromptEntry {
    prompt: AuthPrompt,
    tx: watch::Sender<Option<AuthDecisionResult>>,
    rx: watch::Receiver<Option<AuthDecisionResult>>,
}

struct AuthStoreState {
    config: AuthConfig,
    approved: HashMap<String, ApprovedOriginRecord>,
    denied: HashSet<String>,
    pending_by_id: HashMap<String, PendingPromptEntry>,
    pending_id_by_origin: HashMap<String, String>,
    resolved_recent: HashMap<String, AuthDecisionResult>,
}

struct AuthStoreInner {
    store_path: Option<PathBuf>,
    state: RwLock<AuthStoreState>,
    prompt_tx: broadcast::Sender<AuthPrompt>,
    decision_tx: broadcast::Sender<AuthDecisionResult>,
}

/// Thread-safe persistent origin security boundary for FloatPlay's local RPC server.
#[derive(Clone)]
pub struct OriginAuthStore {
    inner: Arc<AuthStoreInner>,
}

impl std::fmt::Debug for OriginAuthStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OriginAuthStore")
            .field("store_path", &self.inner.store_path)
            .finish()
    }
}

impl OriginAuthStore {
    /// Creates an ephemeral in-memory [`OriginAuthStore`] (primarily for tests).
    pub fn in_memory(config: AuthConfig) -> Self {
        Self::from_parts(None, PersistedAuthData::default(), config)
    }

    /// Loads an existing `approved_origins.json` store or initializes a new store at `store_path`.
    pub fn load_or_init(
        store_path: impl AsRef<Path>,
        config: AuthConfig,
    ) -> Result<Self, LocalRpcError> {
        let path = store_path.as_ref().to_path_buf();
        let data = if path.exists() {
            let bytes = std::fs::read(&path)?;
            serde_json::from_slice::<PersistedAuthData>(&bytes)?
        } else {
            PersistedAuthData::default()
        };

        Ok(Self::from_parts(Some(path), data, config))
    }

    fn from_parts(
        store_path: Option<PathBuf>,
        data: PersistedAuthData,
        config: AuthConfig,
    ) -> Self {
        let mut approved = HashMap::new();
        for record in data.approved_origins {
            if let Ok(norm) = parse_and_normalize_origin(&record.origin) {
                approved.insert(
                    norm.origin.clone(),
                    ApprovedOriginRecord {
                        origin: norm.origin,
                        domain: norm.domain,
                        token: record.token,
                        client_name: record.client_name,
                        approved_at: record.approved_at,
                        last_used_at: record.last_used_at,
                    },
                );
            }
        }

        let mut denied = HashSet::new();
        for raw in data.denied_origins {
            if let Ok(norm) = parse_and_normalize_origin(&raw) {
                denied.insert(norm.origin);
            }
        }

        let (prompt_tx, _) = broadcast::channel(64);
        let (decision_tx, _) = broadcast::channel(64);

        Self {
            inner: Arc::new(AuthStoreInner {
                store_path,
                state: RwLock::new(AuthStoreState {
                    config,
                    approved,
                    denied,
                    pending_by_id: HashMap::new(),
                    pending_id_by_origin: HashMap::new(),
                    resolved_recent: HashMap::new(),
                }),
                prompt_tx,
                decision_tx,
            }),
        }
    }

    /// Subscribes to new 1-time `"Allow <domain>?"` prompts for the desktop HUD.
    pub fn subscribe_prompts(&self) -> broadcast::Receiver<AuthPrompt> {
        self.inner.prompt_tx.subscribe()
    }

    /// Subscribes to all resolved authorization decisions.
    pub fn subscribe_decisions(&self) -> broadcast::Receiver<AuthDecisionResult> {
        self.inner.decision_tx.subscribe()
    }

    /// Returns the configured prompt timeout.
    pub fn prompt_timeout(&self) -> Duration {
        self.inner
            .state
            .read()
            .expect("auth store rwlock poisoned")
            .config
            .prompt_timeout
    }

    /// Registers an additional paired extension ID at runtime.
    pub fn add_paired_extension_id(&self, ext_id: &str) {
        if let Some(norm) = normalize_extension_id(ext_id) {
            let mut guard = self
                .inner
                .state
                .write()
                .expect("auth store rwlock poisoned");
            guard.config.paired_extension_ids.insert(norm);
        }
    }

    /// Registers an additional paired extension token at runtime.
    pub fn add_paired_extension_token(&self, token: impl Into<String>) {
        let token = token.into();
        if !token.trim().is_empty() {
            let mut guard = self
                .inner
                .state
                .write()
                .expect("auth store rwlock poisoned");
            guard.config.paired_extension_tokens.insert(token);
        }
    }

    /// Lists all currently pending HUD approval prompts.
    pub fn pending_prompts(&self) -> Vec<AuthPrompt> {
        let guard = self.inner.state.read().expect("auth store rwlock poisoned");
        guard
            .pending_by_id
            .values()
            .map(|entry| entry.prompt.clone())
            .collect()
    }

    /// Lists all persisted approved origin records.
    pub fn list_approved_origins(&self) -> Vec<ApprovedOriginRecord> {
        let guard = self.inner.state.read().expect("auth store rwlock poisoned");
        guard.approved.values().cloned().collect()
    }

    /// Fast synchronous check used by `tower-http` CORS layer.
    ///
    /// Permits configured paired extensions, trusted Tauri HUD origins, loopback HTTP (if enabled),
    /// and previously user-approved web origins. Note that `/v1/health` and `/v1/ws` handle
    /// unapproved origins at the route/handshake level so browsers can probe health and trigger
    /// the 1-time approval toast.
    pub fn is_origin_cors_allowed(&self, raw_origin: &str) -> bool {
        if is_trusted_hud_origin(Some(raw_origin)) {
            return true;
        }
        let Ok(norm) = parse_and_normalize_origin(raw_origin) else {
            return false;
        };
        let guard = self.inner.state.read().expect("auth store rwlock poisoned");
        match &norm.kind {
            OriginKind::BrowserExtension { extension_id, .. } => {
                guard.config.trust_any_extension_scheme
                    || guard.config.paired_extension_ids.contains(extension_id)
                    || guard.approved.contains_key(&norm.origin)
            }
            OriginKind::WebHttp | OriginKind::WebHttps => {
                if guard.denied.contains(&norm.origin) {
                    return false;
                }
                if guard.approved.contains_key(&norm.origin) {
                    return true;
                }
                if matches!(norm.kind, OriginKind::WebHttp) && guard.config.trust_loopback_http {
                    return is_loopback_domain(&norm.domain);
                }
                false
            }
        }
    }

    /// Evaluates whether a caller is immediately trusted, permanently denied, or needs
    /// interactive 1-time user approval.
    ///
    /// - `http_origin`: authoritative `Origin` header from HTTP/WS upgrade request (if present).
    /// - `claimed_origin`: optional `hello.origin` or query origin when `http_origin` is absent.
    /// - `presented_token`: optional bearer / `X-FloatPlay-Token` / `hello.token`.
    /// - `client_name`: optional display name from `hello.clientName`.
    /// - `create_prompt_if_unknown`: if `true`, registers & broadcasts an [`AuthPrompt`] for
    ///   unknown `http://`/`https://` (or unconfigured extension) origins.
    pub fn evaluate_access(
        &self,
        http_origin: Option<&str>,
        claimed_origin: Option<&str>,
        presented_token: Option<&str>,
        client_name: Option<&str>,
        create_prompt_if_unknown: bool,
    ) -> Result<AccessDecision, LocalRpcError> {
        let mut guard = self
            .inner
            .state
            .write()
            .expect("auth store rwlock poisoned");

        // 1. Check authoritative HTTP `Origin` header first when provided.
        if let Some(raw_http_origin) = http_origin {
            let norm = parse_and_normalize_origin(raw_http_origin)?;
            if let Some(raw_claimed) = claimed_origin {
                let norm_claimed = parse_and_normalize_origin(raw_claimed)?;
                if norm_claimed.origin != norm.origin {
                    return Ok(AccessDecision::Denied {
                        origin: norm.origin,
                        reason: format!(
                            "claimed origin `{}` does not match HTTP Origin `{}`",
                            norm_claimed.origin, raw_http_origin
                        ),
                    });
                }
            }

            return self.evaluate_normalized_origin(
                &mut guard,
                &norm,
                true,
                presented_token,
                client_name,
                create_prompt_if_unknown,
            );
        }

        // 2. Without an HTTP `Origin` header, a valid paired extension token is auto-trusted.
        if let Some(tok) = presented_token {
            if guard.config.paired_extension_tokens.contains(tok) {
                return Ok(AccessDecision::Allowed {
                    trust: CallerTrust::PairedExtension {
                        extension_id: "paired-token".to_string(),
                    },
                    origin: None,
                    token: Some(tok.to_string()),
                });
            }
        }

        // 3. Otherwise require a valid claimed origin (e.g. from `hello.origin`).
        let Some(raw_claimed) = claimed_origin else {
            return Err(LocalRpcError::OriginRejected {
                origin: "<missing>".to_string(),
                reason: "missing Origin header or paired extension token".to_string(),
            });
        };

        let norm = parse_and_normalize_origin(raw_claimed)?;
        self.evaluate_normalized_origin(
            &mut guard,
            &norm,
            false,
            presented_token,
            client_name,
            create_prompt_if_unknown,
        )
    }

    fn evaluate_normalized_origin(
        &self,
        guard: &mut AuthStoreState,
        norm: &NormalizedOrigin,
        has_http_origin: bool,
        presented_token: Option<&str>,
        client_name: Option<&str>,
        create_prompt_if_unknown: bool,
    ) -> Result<AccessDecision, LocalRpcError> {
        if guard.denied.contains(&norm.origin) {
            return Ok(AccessDecision::Denied {
                origin: norm.origin.clone(),
                reason: "origin has been blocked by user".to_string(),
            });
        }

        match &norm.kind {
            OriginKind::BrowserExtension { extension_id, .. } => {
                let paired_by_id = guard.config.trust_any_extension_scheme
                    || guard.config.paired_extension_ids.contains(extension_id);
                let paired_by_tok = presented_token
                    .map(|t| guard.config.paired_extension_tokens.contains(t))
                    .unwrap_or(false);

                if paired_by_id || paired_by_tok {
                    return Ok(AccessDecision::Allowed {
                        trust: CallerTrust::PairedExtension {
                            extension_id: extension_id.clone(),
                        },
                        origin: Some(norm.origin.clone()),
                        token: presented_token.map(ToOwned::to_owned),
                    });
                }
            }
            OriginKind::WebHttp => {
                if guard.config.trust_loopback_http && is_loopback_domain(&norm.domain) {
                    return Ok(AccessDecision::Allowed {
                        trust: CallerTrust::ApprovedWebOrigin {
                            origin: norm.origin.clone(),
                        },
                        origin: Some(norm.origin.clone()),
                        token: None,
                    });
                }
            }
            OriginKind::WebHttps => {}
        }

        // Check persisted approved origins.
        if let Some(record) = guard.approved.get_mut(&norm.origin) {
            if let Some(tok) = presented_token {
                if tok != record.token {
                    return Ok(AccessDecision::Denied {
                        origin: norm.origin.clone(),
                        reason: "invalid origin authorization token".to_string(),
                    });
                }
                record.last_used_at = Utc::now();
                let token = record.token.clone();
                let _ = self.persist_locked(guard);
                return Ok(AccessDecision::Allowed {
                    trust: CallerTrust::ApprovedWebOrigin {
                        origin: norm.origin.clone(),
                    },
                    origin: Some(norm.origin.clone()),
                    token: Some(token),
                });
            } else if has_http_origin {
                // Browser enforces the HTTP `Origin` header, so previously approved origins
                // are recognized on return without re-prompting.
                record.last_used_at = Utc::now();
                let token = record.token.clone();
                let _ = self.persist_locked(guard);
                return Ok(AccessDecision::Allowed {
                    trust: CallerTrust::ApprovedWebOrigin {
                        origin: norm.origin.clone(),
                    },
                    origin: Some(norm.origin.clone()),
                    token: Some(token),
                });
            } else {
                // Non-browser caller claiming an already-approved origin must supply its token.
                return Ok(AccessDecision::Denied {
                    origin: norm.origin.clone(),
                    reason: "origin token required when HTTP Origin header is absent".to_string(),
                });
            }
        }

        // If caller passed a paired extension token alongside a web origin, still do NOT bypass
        // unknown web origin prompt unless the origin itself is approved.
        if !create_prompt_if_unknown {
            return Err(LocalRpcError::OriginRejected {
                origin: norm.origin.clone(),
                reason: "origin is not yet approved".to_string(),
            });
        }

        let prompt = self.get_or_create_prompt_locked(guard, norm, client_name);
        Ok(AccessDecision::NeedsApproval { prompt })
    }

    fn get_or_create_prompt_locked(
        &self,
        guard: &mut AuthStoreState,
        norm: &NormalizedOrigin,
        client_name: Option<&str>,
    ) -> AuthPrompt {
        if let Some(existing_id) = guard.pending_id_by_origin.get(&norm.origin) {
            if let Some(existing) = guard.pending_by_id.get(existing_id) {
                return existing.prompt.clone();
            }
        }

        let prompt_id = format!("auth_{}", Uuid::new_v4().simple());
        let prompt = AuthPrompt {
            prompt_id: prompt_id.clone(),
            origin: norm.origin.clone(),
            domain: norm.domain.clone(),
            client_name: client_name.map(ToOwned::to_owned),
            message: format!("Allow {}?", norm.domain),
            created_at: Utc::now(),
        };
        let (tx, rx) = watch::channel(None);
        guard
            .pending_id_by_origin
            .insert(norm.origin.clone(), prompt_id.clone());
        guard.pending_by_id.insert(
            prompt_id,
            PendingPromptEntry {
                prompt: prompt.clone(),
                tx,
                rx,
            },
        );

        let _ = self.inner.prompt_tx.send(prompt.clone());
        prompt
    }

    /// Returns a watch receiver for a pending prompt so callers can await approval/denial
    /// without race conditions.
    pub fn watch_prompt(
        &self,
        prompt_id: &str,
    ) -> Option<watch::Receiver<Option<AuthDecisionResult>>> {
        let guard = self.inner.state.read().expect("auth store rwlock poisoned");
        guard
            .pending_by_id
            .get(prompt_id)
            .map(|entry| entry.rx.clone())
    }

    /// Awaits user approval or denial for a pending prompt up to `timeout`.
    pub async fn await_prompt_decision(
        &self,
        prompt_id: &str,
        origin_for_err: &str,
        timeout: Option<Duration>,
    ) -> Result<AuthDecisionResult, LocalRpcError> {
        let mut rx = {
            let guard = self.inner.state.read().expect("auth store rwlock poisoned");
            if let Some(done) = guard.resolved_recent.get(prompt_id) {
                return Ok(done.clone());
            }
            guard
                .pending_by_id
                .get(prompt_id)
                .map(|entry| entry.rx.clone())
                .ok_or_else(|| LocalRpcError::PromptNotFound(prompt_id.to_string()))?
        };

        let wait_duration = timeout.unwrap_or_else(|| self.prompt_timeout());
        let wait_res = tokio::time::timeout(wait_duration, rx.wait_for(|val| val.is_some())).await;

        match wait_res {
            Ok(Ok(guard)) => {
                let result = guard.as_ref().expect("wait_for guarantees Some").clone();
                Ok(result)
            }
            Ok(Err(_)) => {
                let guard = self.inner.state.read().expect("auth store rwlock poisoned");
                guard
                    .resolved_recent
                    .get(prompt_id)
                    .cloned()
                    .ok_or_else(|| LocalRpcError::PromptNotFound(prompt_id.to_string()))
            }
            Err(_) => {
                // Clean up stale prompt on timeout.
                let mut guard = self
                    .inner
                    .state
                    .write()
                    .expect("auth store rwlock poisoned");
                if let Some(removed) = guard.pending_by_id.remove(prompt_id) {
                    guard.pending_id_by_origin.remove(&removed.prompt.origin);
                }
                Err(LocalRpcError::AuthTimeout(origin_for_err.to_string()))
            }
        }
    }

    /// Resolves a pending HUD authorization prompt, persists approval/token on approval, and
    /// notifies all waiting RPC connections.
    pub fn resolve_decision(
        &self,
        decision: AuthDecisionRequest,
    ) -> Result<AuthDecisionResult, LocalRpcError> {
        let mut guard = self
            .inner
            .state
            .write()
            .expect("auth store rwlock poisoned");

        let prompt_id = if let Some(pid) = decision.prompt_id.as_deref() {
            pid.to_string()
        } else if let Some(raw_origin) = decision.origin.as_deref() {
            let norm = parse_and_normalize_origin(raw_origin)?;
            guard
                .pending_id_by_origin
                .get(&norm.origin)
                .cloned()
                .ok_or_else(|| LocalRpcError::PromptNotFound(norm.origin))?
        } else {
            return Err(LocalRpcError::InvalidRequest(
                "auth decision requires promptId or origin".to_string(),
            ));
        };

        let entry = guard
            .pending_by_id
            .remove(&prompt_id)
            .ok_or_else(|| LocalRpcError::PromptNotFound(prompt_id.clone()))?;
        guard.pending_id_by_origin.remove(&entry.prompt.origin);

        let result = if decision.approved {
            let now = Utc::now();
            let token = format!("fp_tok_{}", Uuid::new_v4().simple());
            let record = ApprovedOriginRecord {
                origin: entry.prompt.origin.clone(),
                domain: entry.prompt.domain.clone(),
                token: token.clone(),
                client_name: entry.prompt.client_name.clone(),
                approved_at: now,
                last_used_at: now,
            };
            guard.denied.remove(&entry.prompt.origin);
            guard.approved.insert(entry.prompt.origin.clone(), record);
            self.persist_locked(&guard)?;

            AuthDecisionResult {
                prompt_id,
                origin: entry.prompt.origin,
                approved: true,
                token: Some(token),
            }
        } else {
            if decision.remember {
                guard.denied.insert(entry.prompt.origin.clone());
                self.persist_locked(&guard)?;
            }
            AuthDecisionResult {
                prompt_id,
                origin: entry.prompt.origin,
                approved: false,
                token: None,
            }
        };

        if guard.resolved_recent.len() >= 256 {
            guard.resolved_recent.clear();
        }
        guard
            .resolved_recent
            .insert(result.prompt_id.clone(), result.clone());
        let _ = entry.tx.send(Some(result.clone()));
        let _ = self.inner.decision_tx.send(result.clone());
        Ok(result)
    }

    /// Directly pre-approves an origin (useful for tests or desktop settings UI).
    pub fn approve_origin_directly(
        &self,
        raw_origin: &str,
        client_name: Option<String>,
    ) -> Result<ApprovedOriginRecord, LocalRpcError> {
        let norm = parse_and_normalize_origin(raw_origin)?;
        let mut guard = self
            .inner
            .state
            .write()
            .expect("auth store rwlock poisoned");
        let now = Utc::now();
        let record = ApprovedOriginRecord {
            origin: norm.origin.clone(),
            domain: norm.domain,
            token: format!("fp_tok_{}", Uuid::new_v4().simple()),
            client_name,
            approved_at: now,
            last_used_at: now,
        };
        guard.denied.remove(&norm.origin);
        guard.approved.insert(norm.origin, record.clone());
        self.persist_locked(&guard)?;
        Ok(record)
    }

    /// Revokes a previously approved or blocked origin and persists the change.
    pub fn revoke_origin(&self, raw_origin: &str) -> Result<bool, LocalRpcError> {
        let norm = parse_and_normalize_origin(raw_origin)?;
        let mut guard = self
            .inner
            .state
            .write()
            .expect("auth store rwlock poisoned");
        let removed_approved = guard.approved.remove(&norm.origin).is_some();
        let removed_denied = guard.denied.remove(&norm.origin);
        if removed_approved || removed_denied {
            self.persist_locked(&guard)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn persist_locked(&self, guard: &AuthStoreState) -> Result<(), LocalRpcError> {
        let Some(path) = &self.inner.store_path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let mut approved_origins: Vec<ApprovedOriginRecord> =
            guard.approved.values().cloned().collect();
        approved_origins.sort_by(|a, b| a.origin.cmp(&b.origin));

        let mut denied_origins: Vec<String> = guard.denied.iter().cloned().collect();
        denied_origins.sort();

        let payload = PersistedAuthData {
            version: STORE_SCHEMA_VERSION,
            approved_origins,
            denied_origins,
        };
        let json = serde_json::to_vec_pretty(&payload)?;
        let tmp_path = path.with_extension(format!("tmp.{}", Uuid::new_v4().simple()));
        std::fs::write(&tmp_path, json)?;
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    }
}

fn is_loopback_domain(domain: &str) -> bool {
    let host = domain
        .strip_prefix('[')
        .and_then(|rest| rest.split(']').next())
        .unwrap_or_else(|| domain.split(':').next().unwrap_or(domain));
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "floatplay_auth_test_{}_{}.json",
            name,
            Uuid::new_v4().simple()
        ))
    }

    #[test]
    fn normalizes_web_and_extension_origins_and_rejects_unsafe() {
        let https = parse_and_normalize_origin("HTTPS://Example.COM:443/").unwrap();
        assert_eq!(https.origin, "https://example.com");
        assert_eq!(https.domain, "example.com");

        let custom_port = parse_and_normalize_origin("http://localhost:5173").unwrap();
        assert_eq!(custom_port.origin, "http://localhost:5173");
        assert_eq!(custom_port.domain, "localhost:5173");

        let ext = parse_and_normalize_origin("chrome-extension://AbCdEfGhIjKlMnOp").unwrap();
        assert_eq!(ext.origin, "chrome-extension://abcdefghijklmnop");
        assert_eq!(
            ext.kind,
            OriginKind::BrowserExtension {
                scheme: "chrome-extension".to_string(),
                extension_id: "abcdefghijklmnop".to_string(),
            }
        );

        assert!(parse_and_normalize_origin("null").is_err());
        assert!(parse_and_normalize_origin("file:///C:/Users/test.html").is_err());
        assert!(parse_and_normalize_origin("https://example.com/path").is_err());
        assert!(parse_and_normalize_origin("javascript:alert(1)").is_err());
    }

    #[test]
    fn enforces_file_url_boundary() {
        assert!(validate_media_url(
            "file:///C:/Movies/sample.mkv",
            "url",
            CallerTrust::LocalTrustedCli.allow_file_url()
        )
        .is_ok());

        let err = validate_media_url(
            "file:///C:/Movies/sample.mkv",
            "url",
            CallerTrust::ApprovedWebOrigin {
                origin: "https://example.com".to_string(),
            }
            .allow_file_url(),
        )
        .unwrap_err();
        assert!(matches!(err, LocalRpcError::FileUrlForbidden(_)));

        let ext_err = validate_media_url(
            "file:///etc/passwd",
            "url",
            CallerTrust::PairedExtension {
                extension_id: "ext123".to_string(),
            }
            .allow_file_url(),
        )
        .unwrap_err();
        assert!(matches!(ext_err, LocalRpcError::FileUrlForbidden(_)));

        assert!(validate_media_url("http://127.0.0.1:11470/hash/0", "url", false).is_ok());
        assert!(validate_media_url("javascript:alert(1)", "url", true).is_err());
    }

    #[test]
    fn auto_trusts_configured_paired_extension_ids_and_tokens() {
        let config = AuthConfig::default()
            .with_paired_extension_id("chrome-extension://MyExtId123")
            .with_paired_extension_token("ext-secret-token");
        let store = OriginAuthStore::in_memory(config);

        match store
            .evaluate_access(
                Some("chrome-extension://myextid123"),
                None,
                None,
                Some("FloatPlay Extension"),
                true,
            )
            .unwrap()
        {
            AccessDecision::Allowed { trust, .. } => {
                assert_eq!(
                    trust,
                    CallerTrust::PairedExtension {
                        extension_id: "myextid123".to_string()
                    }
                );
            }
            other => panic!("expected paired extension to be allowed, got {other:?}"),
        }

        match store
            .evaluate_access(None, None, Some("ext-secret-token"), None, false)
            .unwrap()
        {
            AccessDecision::Allowed { trust, .. } => {
                assert!(matches!(trust, CallerTrust::PairedExtension { .. }));
            }
            other => panic!("expected paired token to be allowed, got {other:?}"),
        }

        // Unconfigured extension ID should not be silently trusted.
        match store
            .evaluate_access(
                Some("chrome-extension://unknownext"),
                None,
                None,
                None,
                true,
            )
            .unwrap()
        {
            AccessDecision::NeedsApproval { prompt } => {
                assert_eq!(prompt.origin, "chrome-extension://unknownext");
            }
            other => panic!("expected unknown extension to require approval, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn web_origin_prompt_persists_token_on_approval() {
        let path = temp_store_path("persist");
        let store = OriginAuthStore::load_or_init(&path, AuthConfig::default()).unwrap();
        let mut prompt_rx = store.subscribe_prompts();

        let decision = store
            .evaluate_access(
                Some("https://watch.example.com"),
                None,
                None,
                Some("Example Player"),
                true,
            )
            .unwrap();

        let prompt = match decision {
            AccessDecision::NeedsApproval { prompt } => prompt,
            other => panic!("expected NeedsApproval, got {other:?}"),
        };
        assert_eq!(prompt.domain, "watch.example.com");
        assert_eq!(prompt.message, "Allow watch.example.com?");

        let received = prompt_rx.recv().await.unwrap();
        assert_eq!(received.prompt_id, prompt.prompt_id);

        // Concurrent request for the same origin reuses the pending prompt (1-time toast).
        let second = store
            .evaluate_access(Some("https://watch.example.com"), None, None, None, true)
            .unwrap();
        match second {
            AccessDecision::NeedsApproval { prompt: p2 } => {
                assert_eq!(p2.prompt_id, prompt.prompt_id);
            }
            other => panic!("expected reused prompt, got {other:?}"),
        }

        let waiter_store = store.clone();
        let pid = prompt.prompt_id.clone();
        let wait_handle = tokio::spawn(async move {
            waiter_store
                .await_prompt_decision(&pid, "https://watch.example.com", None)
                .await
        });

        let resolved = store
            .resolve_decision(AuthDecisionRequest {
                prompt_id: Some(prompt.prompt_id.clone()),
                origin: None,
                approved: true,
                remember: false,
            })
            .unwrap();
        assert!(resolved.approved);
        let token = resolved.token.clone().expect("expected persisted token");

        let awaited = wait_handle.await.unwrap().unwrap();
        assert_eq!(awaited.token.as_deref(), Some(token.as_str()));

        // Reload from disk and verify persisted token works even without HTTP Origin header.
        let reloaded = OriginAuthStore::load_or_init(&path, AuthConfig::default()).unwrap();
        match reloaded
            .evaluate_access(
                None,
                Some("https://watch.example.com"),
                Some(&token),
                None,
                false,
            )
            .unwrap()
        {
            AccessDecision::Allowed { trust, .. } => {
                assert_eq!(
                    trust,
                    CallerTrust::ApprovedWebOrigin {
                        origin: "https://watch.example.com".to_string()
                    }
                );
            }
            other => panic!("expected reloaded token to be allowed, got {other:?}"),
        }

        // Wrong token must be denied.
        match reloaded
            .evaluate_access(
                Some("https://watch.example.com"),
                None,
                Some("wrong-token"),
                None,
                false,
            )
            .unwrap()
        {
            AccessDecision::Denied { .. } => {}
            other => panic!("expected wrong token to be denied, got {other:?}"),
        }

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn hud_origin_check_blocks_external_web_origins() {
        assert!(is_trusted_hud_origin(None));
        assert!(is_trusted_hud_origin(Some("tauri://localhost")));
        assert!(is_trusted_hud_origin(Some("http://tauri.localhost")));
        assert!(is_trusted_hud_origin(Some("https://tauri.localhost")));
        assert!(!is_trusted_hud_origin(Some("https://evil.com")));
        assert!(!is_trusted_hud_origin(Some("http://localhost:3000")));
        assert!(!is_trusted_hud_origin(Some("http://tauri.localhost:9999")));
        assert!(!is_trusted_hud_origin(Some(
            "http://user:pass@tauri.localhost"
        )));
        assert!(!is_trusted_hud_origin(Some("http://tauri.localhost/path")));
        assert!(!is_trusted_hud_origin(Some("http://tauri.localhost?x=1")));
        assert!(!is_trusted_hud_origin(Some("http://tauri.localhost#frag")));
    }
}
