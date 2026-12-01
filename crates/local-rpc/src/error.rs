use thiserror::Error;

/// Unified error type for `local-rpc`.
#[derive(Debug, Error)]
pub enum LocalRpcError {
    /// A `floatplay://` URI or CLI media argument could not be parsed.
    #[error("invalid floatplay URI: {0}")]
    InvalidUri(String),

    /// A URI used an unsupported scheme.
    #[error("unsupported URI scheme `{0}`")]
    UnsupportedScheme(String),

    /// A required query parameter was absent from a `floatplay://` URI.
    #[error("missing required query parameter `{0}`")]
    MissingQueryParam(&'static str),

    /// A query parameter in a `floatplay://` URI failed validation.
    #[error("invalid query parameter `{name}`: {reason}")]
    InvalidQueryParam { name: &'static str, reason: String },

    /// A `file://` URL was supplied by a remote or web RPC caller.
    #[error("file:// URLs are forbidden for remote or web callers: {0}")]
    FileUrlForbidden(String),

    /// An incoming `OpenMediaPayload` or `SubtitleInput` failed validation.
    #[error("invalid media payload: {0}")]
    InvalidPayload(String),

    /// An HTTP or WebSocket caller supplied a malformed or forbidden origin.
    #[error("invalid origin `{0}`")]
    InvalidOrigin(String),

    /// An origin was rejected by the security boundary.
    #[error("origin `{origin}` rejected: {reason}")]
    OriginRejected { origin: String, reason: String },

    /// An unknown web origin is awaiting interactive approval on the desktop HUD.
    #[error("origin `{origin}` requires user approval (prompt `{prompt_id}`)")]
    OriginPendingApproval { origin: String, prompt_id: String },

    /// No pending prompt matched the provided ID or origin.
    #[error("authorization prompt `{0}` was not found")]
    PromptNotFound(String),

    /// The user denied authorization for the requesting web origin.
    #[error("authorization for origin `{0}` was denied by user")]
    AuthDenied(String),

    /// Waiting for interactive user approval timed out.
    #[error("authorization request for origin `{0}` timed out")]
    AuthTimeout(String),

    /// `yt-dlp` binary could not be located in `<app_data>/bin`, app dir, or `PATH`.
    #[error("yt-dlp binary not found: {0}")]
    YtDlpNotFound(String),

    /// Executing `yt-dlp` returned a non-zero exit status or failed to spawn.
    #[error("yt-dlp failed (exit code {code:?}): {stderr}")]
    YtDlpExecutionFailed { code: Option<i32>, stderr: String },

    /// Parsing `yt-dlp --dump-single-json` output failed.
    #[error("failed to parse yt-dlp JSON output: {0}")]
    YtDlpParseError(String),

    /// Downloading or installing a `yt-dlp` release from GitHub failed.
    #[error("failed to update yt-dlp: {0}")]
    YtDlpUpdateError(String),

    /// The downstream player engine or desktop host reported an error.
    #[error("player control error: {0}")]
    PlayerControl(String),

    /// Error returned by the `mpv-bridge` media engine.
    #[error("media engine error: {0}")]
    Engine(#[from] mpv_bridge::EngineError),

    /// An incoming HTTP or WebSocket RPC message was invalid.
    #[error("invalid RPC request: {0}")]
    InvalidRequest(String),

    /// Outbound HTTP request error (e.g. GitHub release API).
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    /// Filesystem or socket I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// URL parsing error.
    #[error("URL parse error: {0}")]
    Url(#[from] url::ParseError),
}

impl LocalRpcError {
    /// Machine-readable error code emitted in HTTP JSON responses and WebSocket `error` events.
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidUri(_)
            | Self::UnsupportedScheme(_)
            | Self::MissingQueryParam(_)
            | Self::InvalidQueryParam { .. }
            | Self::Url(_) => "INVALID_URI",
            Self::FileUrlForbidden(_) => "FILE_URL_FORBIDDEN",
            Self::InvalidPayload(_) => "INVALID_PAYLOAD",
            Self::InvalidOrigin(_) | Self::OriginRejected { .. } => "ORIGIN_REJECTED",
            Self::OriginPendingApproval { .. } => "AUTH_REQUIRED",
            Self::PromptNotFound(_) => "PROMPT_NOT_FOUND",
            Self::AuthDenied(_) => "AUTH_DENIED",
            Self::AuthTimeout(_) => "AUTH_TIMEOUT",
            Self::YtDlpNotFound(_) => "YTDLP_NOT_FOUND",
            Self::YtDlpExecutionFailed { .. } | Self::YtDlpUpdateError(_) => "YTDLP_ERROR",
            Self::YtDlpParseError(_) => "YTDLP_PARSE_ERROR",
            Self::PlayerControl(_) | Self::Engine(_) => "PLAYER_ERROR",
            Self::InvalidRequest(_) | Self::Json(_) => "INVALID_REQUEST",
            Self::Http(_) => "HTTP_ERROR",
            Self::Io(_) => "IO_ERROR",
        }
    }
}
