use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::OnceLock;
use thiserror::Error;

use crate::tiles::coords::TileCoords;

use crate::tiles::apple_token::AppleTokenService;

include!(concat!(env!("OUT_DIR"), "/user_agent.rs"));

/// Shared HTTP client for tile providers.
/// Uses OnceLock for lazy initialization with connection pooling.
static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// Shared HTTP client for Google Maps (requires browser User-Agent).
static GOOGLE_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// Get the shared HTTP client for most providers.
/// Uses default settings with connection pooling.
pub fn http_client() -> &'static reqwest::Client {
    HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .tcp_keepalive(std::time::Duration::from_secs(60))
            .timeout(FETCH_TIMEOUT)
            .build()
            .expect("failed to build HTTP client")
    })
}

/// Get the shared HTTP client for Google Maps.
/// Includes browser User-Agent to avoid blocking.
pub fn google_http_client() -> &'static reqwest::Client {
    GOOGLE_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(CHROME_USER_AGENT)
            .tcp_keepalive(std::time::Duration::from_secs(60))
            .timeout(FETCH_TIMEOUT)
            .build()
            .expect("failed to build Google HTTP client")
    })
}

/// Metadata about a tile provider's capabilities.
#[derive(Debug, Clone)]
pub struct ProviderInfo {
    /// Short identifier (e.g., "GO2", "BI", "ARC")
    pub id: &'static str,
    /// Display name (e.g., "Google Maps", "Bing Maps")
    pub display_name: &'static str,
    /// Minimum supported zoom level
    pub min_zoom: u32,
    /// Maximum supported zoom level
    pub max_zoom: u32,
    /// Whether this provider requires authentication/cookies
    pub requires_auth: bool,
}

/// All known providers with their metadata.
pub const PROVIDER_INFO: &[ProviderInfo] = &[
    ProviderInfo {
        id: "GO2",
        display_name: "Google Maps",
        min_zoom: 0,
        max_zoom: 21,
        requires_auth: true,
    },
    ProviderInfo {
        id: "BI",
        display_name: "Bing Maps",
        min_zoom: 1,
        max_zoom: 19,
        requires_auth: false,
    },
    ProviderInfo {
        id: "ARC",
        display_name: "ArcGIS",
        min_zoom: 0,
        max_zoom: 19,
        requires_auth: false,
    },
    ProviderInfo {
        id: "NAIP",
        display_name: "USGS NAIP",
        min_zoom: 0,
        max_zoom: 19,
        requires_auth: false,
    },
    ProviderInfo {
        id: "USGS",
        display_name: "USGS Topo",
        min_zoom: 0,
        max_zoom: 16,
        requires_auth: false,
    },
    ProviderInfo {
        id: "EOX",
        display_name: "EOX Maps",
        min_zoom: 0,
        max_zoom: 18,
        requires_auth: false,
    },
    ProviderInfo {
        id: "FIREFLY",
        display_name: "Firefly",
        min_zoom: 0,
        max_zoom: 17,
        requires_auth: false,
    },
    ProviderInfo {
        id: "YNDX",
        display_name: "Yandex Maps",
        min_zoom: 0,
        max_zoom: 17,
        requires_auth: false,
    },
    ProviderInfo {
        id: "APPLE",
        display_name: "Apple Maps",
        min_zoom: 0,
        max_zoom: 19,
        requires_auth: true,
    },
];

/// Provider IDs for UI pick lists (mirrors order in PROVIDER_INFO)
pub const PROVIDER_IDS: &[&str] = &[
    "GO2", "BI", "ARC", "NAIP", "USGS", "EOX", "FIREFLY", "YNDX", "APPLE",
];

/// Get provider info by ID. Returns None for unknown providers.
pub fn provider_info(id: &str) -> Option<&'static ProviderInfo> {
    PROVIDER_INFO.iter().find(|p| p.id.eq_ignore_ascii_case(id))
}

/// Non-blocking ToS notice for providers whose bulk-tile use is restricted.
/// Google Maps (GO2) bulk downloads violate Google Maps ToS 3.2.3; users may
/// still select it (bead-gy8), but the GUI surfaces the risk. Returns
/// Some(warning) for Google, None for everything else.
pub fn provider_tos_warning(provider_id: &str) -> Option<&'static str> {
    if provider_id.eq_ignore_ascii_case("GO2") || provider_id.eq_ignore_ascii_case("GOOGLE") {
        Some(
            "Google bulk tile downloads may violate Google Maps ToS (3.2.3) — use at your own risk.",
        )
    } else {
        None
    }
}

/// Tile provider trait — object-safe via boxed futures.
/// All providers must be Send + Sync for use behind Arc<dyn TileProvider>.
pub trait TileProvider: Send + Sync {
    /// Fetch a single 256x256 tile at the given coordinates.
    /// Returns the tile data (JPEG) or an error.
    fn fetch(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TileProviderError>> + Send + '_>>;

    /// Get the name of this provider for logging
    fn name(&self) -> &str;

    /// Health snapshot for UI display; None for providers without failover
    /// (bead-1wm). Overridden by [`FailoverProvider`].
    fn provider_health(&self) -> Option<ProviderHealth> {
        None
    }
}

#[derive(Debug, Clone, Error)]
pub enum TileProviderError {
    #[error("Network error: {0}")]
    NetworkError(String),
    #[error("Invalid tile coordinates")]
    InvalidCoordinates,
    #[error("Tile not found")]
    NotFound,
    #[error("Rate limited")]
    RateLimited,
}

/// Validate that a response looks like image data (JPEG or PNG), not an HTML error page.
fn validate_image_response(data: &[u8]) -> Result<(), TileProviderError> {
    if data.len() < 4 {
        return Err(TileProviderError::NotFound);
    }
    // JPEG starts with FF D8
    if data[0] == 0xFF && data[1] == 0xD8 {
        return Ok(());
    }
    // PNG starts with 89 50 4E 47
    if data[0] == 0x89 && data[1] == 0x50 && data[2] == 0x4E && data[3] == 0x47 {
        return Ok(());
    }
    // If it starts with '<' it's probably an HTML error page
    if data[0] == b'<' {
        return Err(TileProviderError::NetworkError(
            "Received HTML instead of image data (possible rate limit or auth error)".to_string(),
        ));
    }
    // Unknown format but not obviously wrong — allow it
    Ok(())
}

/// Fetch URL and validate that the response is image data.
/// Per-request fetch timeout. Tiles are small; a well-behaved provider
/// responds in a few seconds. This bounds how long a black-holing server
/// (e.g. Google throttling bulk downloads, bead-u8u) can stall the
/// materialization worker: on expiry the fetch returns `Err`, which
/// FailoverProvider counts as a failure and routes to the backup chain.
const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

async fn fetch_image(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, TileProviderError> {
    fetch_image_with_timeout(client, url, FETCH_TIMEOUT).await
}

/// `fetch_image` with an explicit timeout. The seam tests use to exercise the
/// hang path without waiting for the production constant.
async fn fetch_image_with_timeout(
    client: &reqwest::Client,
    url: &str,
    timeout: std::time::Duration,
) -> Result<Vec<u8>, TileProviderError> {
    let fetch = async {
        let response = client
            .get(url)
            .send()
            .await
            .map_err(|e| TileProviderError::NetworkError(e.to_string()))?;

        let status = response.status();
        if !status.is_success() {
            Err(TileProviderError::NetworkError(format!("HTTP {}", status)))
        } else {
            let bytes = response
                .bytes()
                .await
                .map(|b| b.to_vec())
                .map_err(|e| TileProviderError::NetworkError(e.to_string()))?;
            validate_image_response(&bytes)?;
            Ok(bytes)
        }
    };

    match tokio::time::timeout(timeout, fetch).await {
        Ok(result) => result,
        Err(_elapsed) => Err(TileProviderError::NetworkError(format!(
            "fetch timeout after {}s",
            timeout.as_secs()
        ))),
    }
}

/// Test if a provider has coverage at the given coordinates.
/// Returns Ok(()) if successful, Err(message) if failed.
/// If successful, the tile data is returned for optional caching.
pub async fn test_provider_coverage(
    provider_id: &str,
    lat: f64,
    lon: f64,
    zoom: u32,
) -> Result<Vec<u8>, String> {
    let provider = ProviderFactory::create(provider_id)
        .ok_or_else(|| format!("Unknown provider: {}", provider_id))?;

    let (row, col) = TileCoords::latlng_to_tile(lat, lon, zoom)
        .map_err(|e| format!("Invalid coordinates: {}", e))?;

    provider
        .fetch(row, col, zoom)
        .await
        .map_err(|e| format!("Coverage test failed: {}", e))
}
pub struct GoogleMapsProvider {
    client: &'static reqwest::Client,
}

impl GoogleMapsProvider {
    pub fn new() -> Self {
        Self {
            client: google_http_client(),
        }
    }
}

impl Default for GoogleMapsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TileProvider for GoogleMapsProvider {
    fn fetch(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TileProviderError>> + Send + '_>> {
        Box::pin(async move {
            let url = format!(
                "https://mt0.google.com/vt/lyrs=s&x={}&y={}&z={}",
                col, row, zoom
            );
            fetch_image(self.client, &url).await
        })
    }

    fn name(&self) -> &str {
        "Google Maps"
    }
}

/// Bing Maps provider (BI)
pub struct BingMapsProvider {
    client: &'static reqwest::Client,
}

impl BingMapsProvider {
    pub fn new() -> Self {
        Self {
            client: http_client(),
        }
    }
}

impl Default for BingMapsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TileProvider for BingMapsProvider {
    fn fetch(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TileProviderError>> + Send + '_>> {
        Box::pin(async move {
            let quadkey = TileCoords::tile_to_quadkey(col, row, zoom);
            let url = format!(
                "https://ecn.t3.tiles.virtualearth.net/tiles/a{}.jpeg?g=1",
                quadkey
            );
            fetch_image(self.client, &url).await
        })
    }

    fn name(&self) -> &str {
        "Bing Maps"
    }
}

/// ArcGIS provider (ARC)
pub struct ArcGisProvider {
    client: &'static reqwest::Client,
}

impl ArcGisProvider {
    pub fn new() -> Self {
        Self {
            client: http_client(),
        }
    }
}

impl Default for ArcGisProvider {
    fn default() -> Self {
        Self::new()
    }
}

/// Provider factory
pub struct ProviderFactory;

impl ProviderFactory {
    /// Create a provider by name
    pub fn create(name: &str) -> Option<Arc<dyn TileProvider>> {
        match name.to_uppercase().as_str() {
            "GO2" | "GOOGLE" => Some(Arc::new(GoogleMapsProvider::new())),
            "BI" | "BING" => Some(Arc::new(BingMapsProvider::new())),
            "ARC" | "ARCGIS" => Some(Arc::new(ArcGisProvider::new())),
            "NAIP" => Some(Arc::new(UsgsNaipProvider::new())),
            "USGS" => Some(Arc::new(UsgsTopoProvider::new())),
            "EOX" => Some(Arc::new(EoxProvider::new())),
            "FIREFLY" => Some(Arc::new(FireflyProvider::new())),
            "YNDX" | "YANDEX" => Some(Arc::new(YandexMapsProvider::new())),
            "APPLE" => Some(Arc::new(AppleMapsProvider::new())),
            _ => None,
        }
    }

    /// List available provider names
    pub fn available_providers() -> Vec<&'static str> {
        vec![
            "GO2", "BI", "ARC", "NAIP", "USGS", "EOX", "FIREFLY", "YNDX", "APPLE",
        ]
    }

    /// Create a provider wrapped in source-level failover (bead-p8y): the named
    /// primary plus an evidence-backed backup chain. When the primary exhausts
    /// its error budget it is demoted and requests route to the chain; the
    /// primary is probed periodically and restored on first success. See
    /// docs/provider-failover-research.md for the coverage/ToS evidence.
    pub fn create_failover(name: &str) -> Option<Arc<dyn TileProvider>> {
        let primary = Self::create(name)?;
        let chain: Vec<Arc<dyn TileProvider>> = failover_chain_ids(name)
            .into_iter()
            .filter_map(|id| Self::create(id))
            .collect();
        Some(Arc::new(FailoverProvider::new(
            name.to_string(),
            primary,
            chain,
            FailoverBudget::default(),
        )))
    }
}

impl TileProvider for ArcGisProvider {
    fn fetch(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TileProviderError>> + Send + '_>> {
        Box::pin(async move {
            let url = format!(
                "https://server.arcgisonline.com/ArcGIS/rest/services/World_Imagery/MapServer/tile/{}/{}/{}",
                zoom, row, col
            );
            fetch_image(self.client, &url).await
        })
    }

    fn name(&self) -> &str {
        "ArcGIS"
    }
}

/// USGS NAIP provider (NAIP)
pub struct UsgsNaipProvider {
    client: &'static reqwest::Client,
}

impl UsgsNaipProvider {
    pub fn new() -> Self {
        Self {
            client: http_client(),
        }
    }
}

impl Default for UsgsNaipProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TileProvider for UsgsNaipProvider {
    fn fetch(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TileProviderError>> + Send + '_>> {
        Box::pin(async move {
            let url = format!(
                "https://naip.maptiles.arcgis.com/arcgis/rest/services/NAIP/MapServer/tile/{}/{}/{}",
                zoom, row, col
            );
            fetch_image(self.client, &url).await
        })
    }

    fn name(&self) -> &str {
        "USGS NAIP"
    }
}

/// USGS Topo provider (USGS)
pub struct UsgsTopoProvider {
    client: &'static reqwest::Client,
}

impl UsgsTopoProvider {
    pub fn new() -> Self {
        Self {
            client: http_client(),
        }
    }
}

impl Default for UsgsTopoProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TileProvider for UsgsTopoProvider {
    fn fetch(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TileProviderError>> + Send + '_>> {
        Box::pin(async move {
            let url = format!(
                "https://basemap.nationalmap.gov/arcgis/rest/services/USGSImageryOnly/MapServer/tile/{}/{}/{}",
                zoom, row, col
            );
            fetch_image(self.client, &url).await
        })
    }

    fn name(&self) -> &str {
        "USGS Topo"
    }
}

/// EOX provider (EOX)
pub struct EoxProvider {
    client: &'static reqwest::Client,
}

impl EoxProvider {
    pub fn new() -> Self {
        Self {
            client: http_client(),
        }
    }
}

impl Default for EoxProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TileProvider for EoxProvider {
    fn fetch(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TileProviderError>> + Send + '_>> {
        Box::pin(async move {
            let url = format!(
                "https://s2maps-tiles.eu/wmts?layer=s2cloudless-2024_3857&style=default&tilematrixset=g&Service=WMTS&Request=GetTile&Version=1.0.0&Format=image%2Fjpeg&TileMatrix={}&TileCol={}&TileRow={}",
                zoom, col, row
            );
            fetch_image(self.client, &url).await
        })
    }

    fn name(&self) -> &str {
        "EOX Maps"
    }
}

/// Firefly provider (FIREFLY)
pub struct FireflyProvider {
    client: &'static reqwest::Client,
}

impl FireflyProvider {
    pub fn new() -> Self {
        Self {
            client: http_client(),
        }
    }
}

impl Default for FireflyProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TileProvider for FireflyProvider {
    fn fetch(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TileProviderError>> + Send + '_>> {
        Box::pin(async move {
            let url = format!(
                "https://fly.maptiles.arcgis.com/arcgis/rest/services/World_Imagery_Firefly/MapServer/tile/{}/{}/{}",
                zoom, row, col
            );
            fetch_image(self.client, &url).await
        })
    }

    fn name(&self) -> &str {
        "Firefly"
    }
}

/// Yandex Maps provider (YNDX)
/// Uses round-robin server selection like Google Maps.
pub struct YandexMapsProvider {
    client: &'static reqwest::Client,
    server: std::sync::atomic::AtomicU32,
}

impl YandexMapsProvider {
    pub fn new() -> Self {
        Self {
            client: http_client(),
            server: std::sync::atomic::AtomicU32::new(1),
        }
    }

    fn next_server(&self) -> u32 {
        // Cycle through servers 1-4
        self.server
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            % 4
            + 1
    }
}

impl Default for YandexMapsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TileProvider for YandexMapsProvider {
    fn fetch(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TileProviderError>> + Send + '_>> {
        let server = self.next_server();
        Box::pin(async move {
            let url = format!(
                "https://sat{:02}.maps.yandex.net/tiles?l=sat&v=3.1814.0&x={}&y={}&z={}",
                server, col, row, zoom
            );
            fetch_image(self.client, &url).await
        })
    }

    fn name(&self) -> &str {
        "Yandex Maps"
    }
}

/// Apple Maps provider (APPLE)
/// Requires dynamic authentication tokens that must be refreshed on 403/410 errors.
pub struct AppleMapsProvider {
    client: reqwest::Client,
    token_service: AppleTokenService,
}

impl AppleMapsProvider {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)")
                .build()
                .expect("failed to build Apple HTTP client"),
            token_service: AppleTokenService::new(),
        }
    }
}

impl Default for AppleMapsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TileProvider for AppleMapsProvider {
    fn fetch(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TileProviderError>> + Send + '_>> {
        Box::pin(async move {
            // Fetch token (with retry on auth failures) - max 3 attempts
            let mut token_attempts = 0;
            let token = loop {
                token_attempts += 1;
                match self.token_service.get_token().await {
                    Ok(t) => break t,
                    Err(e) => {
                        if token_attempts >= 3 {
                            return Err(TileProviderError::NetworkError(format!(
                                "Failed to get Apple token after {} attempts: {}",
                                token_attempts, e
                            )));
                        }
                        // Token fetch failed, try again after reset
                        self.token_service.reset_token();
                        // Small delay to avoid hammering
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        continue;
                    }
                }
            };

            let url = self.token_service.make_tile_url(col, row, zoom, &token);

            // Make request with retry on auth failures
            let mut attempts = 0;
            loop {
                attempts += 1;
                let response = self
                    .client
                    .get(&url)
                    .send()
                    .await
                    .map_err(|e| TileProviderError::NetworkError(e.to_string()))?;

                let status = response.status();
                if status == 200 {
                    let bytes = response
                        .bytes()
                        .await
                        .map(|b| b.to_vec())
                        .map_err(|e| TileProviderError::NetworkError(e.to_string()))?;
                    return validate_image_response(&bytes).map(|_| bytes);
                } else if status == 403 || status == 410 {
                    // Token expired, reset and retry (once)
                    if attempts < 2 {
                        self.token_service.reset_token();
                        continue;
                    }
                    return Err(TileProviderError::RateLimited);
                } else {
                    return Err(TileProviderError::NetworkError(format!(
                        "HTTP {} after {} attempts",
                        status, attempts
                    )));
                }
            }
        })
    }

    fn name(&self) -> &str {
        "Apple Maps"
    }
}

// --- Source-level failover (bead-p8y) ---

/// Error budget governing when a primary source is demoted and how often the
/// demoted primary is probed for recovery. Defaults per bead-p8y design:
/// 10 consecutive failures or 3 rate-limit hits -> 10 min demote, 60 s probe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FailoverBudget {
    /// Consecutive non-coverage failures before demoting the source.
    pub max_consecutive_failures: u32,
    /// Rate-limited (429) responses before demoting the source.
    pub max_rate_limit_hits: u32,
    /// How long a demoted source stays out of rotation.
    pub demote_duration: std::time::Duration,
    /// How often a demoted source is probed for recovery.
    pub probe_interval: std::time::Duration,
}

impl Default for FailoverBudget {
    fn default() -> Self {
        Self {
            max_consecutive_failures: 10,
            max_rate_limit_hits: 3,
            demote_duration: std::time::Duration::from_secs(600),
            probe_interval: std::time::Duration::from_secs(60),
        }
    }
}

/// Snapshot of failover state for UI display (bead-1wm). Read by the GUI
/// dashboard through the streamer gate protocol; cheap to clone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderHealth {
    /// Configured primary provider id (e.g. "ARC").
    pub primary_id: String,
    /// True while the primary is demoted (tiles served from the chain).
    pub demoted: bool,
    /// Seconds until the demote window expires; None when not demoted.
    pub demote_remaining_secs: Option<u64>,
    /// Consecutive non-coverage failures counted against the budget.
    pub consecutive_failures: u32,
    /// Rate-limit (429) hits counted against the budget.
    pub rate_limit_hits: u32,
}

/// Backup chain for a primary provider id. Skips the primary itself and never
/// includes GO2 (Google ToS forbids bulk tile download). Esri (ARC) is the
/// evidence-backed global safety net; Bing (BI) leads when the primary is not
/// Bing/Esri (OrthoStudio precedent); Yandex fills regionally as a last resort.
pub fn failover_chain_ids(primary_id: &str) -> Vec<&'static str> {
    match primary_id.to_uppercase().as_str() {
        "BI" | "BING" => vec!["ARC", "YNDX"],
        "ARC" | "ARCGIS" => vec!["BI", "YNDX"],
        _ => vec!["BI", "ARC"],
    }
}

/// Per-source health: failure counters, demote window, last probe time.
#[derive(Debug)]
struct SourceHealth {
    consecutive_failures: u32,
    rate_limit_hits: u32,
    demoted_until: Option<std::time::Instant>,
    last_probe: std::time::Instant,
}

impl SourceHealth {
    fn new() -> Self {
        Self {
            consecutive_failures: 0,
            rate_limit_hits: 0,
            demoted_until: None,
            last_probe: std::time::Instant::now(),
        }
    }

    /// Clear the demote (and counters) once the demote window has elapsed, so
    /// the primary gets a fresh trial.
    fn expire_if_window_passed(&mut self, now: std::time::Instant) {
        if self.demoted_until.is_some_and(|t| now >= t) {
            self.demoted_until = None;
            self.consecutive_failures = 0;
            self.rate_limit_hits = 0;
        }
    }

    fn is_demoted(&self, now: std::time::Instant) -> bool {
        self.demoted_until.is_some_and(|t| now < t)
    }

    /// Record a failed fetch. Returns true if this failure demoted the source.
    /// `NotFound` is a coverage gap, not a source failure — it never counts.
    fn record_failure(
        &mut self,
        err: &TileProviderError,
        budget: &FailoverBudget,
        now: std::time::Instant,
    ) -> bool {
        match err {
            TileProviderError::NotFound => false,
            TileProviderError::RateLimited => {
                self.rate_limit_hits += 1;
                if self.rate_limit_hits >= budget.max_rate_limit_hits {
                    self.demoted_until = Some(now + budget.demote_duration);
                    true
                } else {
                    false
                }
            }
            _ => {
                self.consecutive_failures += 1;
                if self.consecutive_failures >= budget.max_consecutive_failures {
                    self.demoted_until = Some(now + budget.demote_duration);
                    true
                } else {
                    false
                }
            }
        }
    }

    fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.rate_limit_hits = 0;
        self.demoted_until = None;
    }
}

/// Wraps a primary [`TileProvider`] with an ordered backup chain. When the
/// primary exhausts its error budget it is demoted and requests route to the
/// chain; the primary is probed periodically and restored on first success.
/// `NotFound` (coverage gap) routes to the chain for that tile without
/// demoting the primary. Transparent on the happy path (primary serves).
pub struct FailoverProvider {
    primary_id: String,
    primary: Arc<dyn TileProvider>,
    chain: Vec<Arc<dyn TileProvider>>,
    budget: FailoverBudget,
    health: std::sync::Mutex<SourceHealth>,
    name: String,
}

impl FailoverProvider {
    pub fn new(
        primary_id: String,
        primary: Arc<dyn TileProvider>,
        chain: Vec<Arc<dyn TileProvider>>,
        budget: FailoverBudget,
    ) -> Self {
        let name = format!("{}+failover", primary.name());
        Self {
            primary_id,
            primary,
            chain,
            budget,
            health: std::sync::Mutex::new(SourceHealth::new()),
            name,
        }
    }

    /// Snapshot of current failover state for UI display (bead-1wm).
    /// Counters reset when the demote window expires on the next fetch or on
    /// the next primary success, so a snapshot may show stale counters until
    /// the next fetch touches the provider.
    pub fn health(&self) -> ProviderHealth {
        let now = std::time::Instant::now();
        let h = self.health.lock().unwrap();
        let remaining = h
            .demoted_until
            .map(|t| t.saturating_duration_since(now).as_secs());
        ProviderHealth {
            primary_id: self.primary_id.clone(),
            demoted: remaining.is_some_and(|s| s > 0),
            demote_remaining_secs: remaining,
            consecutive_failures: h.consecutive_failures,
            rate_limit_hits: h.rate_limit_hits,
        }
    }

    /// Try the backup chain in order; first success wins.
    async fn fetch_chain(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Result<Vec<u8>, TileProviderError> {
        let mut last = TileProviderError::NetworkError("failover chain exhausted".into());
        for provider in &self.chain {
            match provider.fetch(row, col, zoom).await {
                Ok(data) => return Ok(data),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

impl TileProvider for FailoverProvider {
    fn fetch(
        &self,
        row: u32,
        col: u32,
        zoom: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, TileProviderError>> + Send + '_>> {
        Box::pin(async move {
            // Routing decision under the lock (never held across an await).
            enum Route {
                Primary,
                ProbePrimary,
                Chain,
            }
            let route = {
                let mut health = self.health.lock().unwrap();
                let now = std::time::Instant::now();
                health.expire_if_window_passed(now);
                if !health.is_demoted(now) {
                    Route::Primary
                } else if now.duration_since(health.last_probe) >= self.budget.probe_interval {
                    health.last_probe = now;
                    Route::ProbePrimary
                } else {
                    Route::Chain
                }
            };

            match route {
                Route::Chain => self.fetch_chain(row, col, zoom).await,
                Route::Primary | Route::ProbePrimary => {
                    let probing = matches!(route, Route::ProbePrimary);
                    match self.primary.fetch(row, col, zoom).await {
                        Ok(data) => {
                            self.health.lock().unwrap().record_success();
                            Ok(data)
                        }
                        Err(e) => {
                            if probing {
                                // Probe failed: stay demoted, leave counters alone.
                                return self.fetch_chain(row, col, zoom).await;
                            }
                            let now = std::time::Instant::now();
                            let demoted = {
                                let mut health = self.health.lock().unwrap();
                                health.record_failure(&e, &self.budget, now)
                            };
                            if demoted || matches!(e, TileProviderError::NotFound) {
                                // Demoted, or a coverage gap: serve this tile from the chain.
                                return self.fetch_chain(row, col, zoom).await;
                            }
                            Err(e)
                        }
                    }
                }
            }
        })
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn provider_health(&self) -> Option<ProviderHealth> {
        Some(self.health())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_google_provider_name() {
        let provider = GoogleMapsProvider::new();
        assert_eq!(provider.name(), "Google Maps");
    }

    #[test]
    fn test_bing_provider_name() {
        let provider = BingMapsProvider::new();
        assert_eq!(provider.name(), "Bing Maps");
    }

    #[test]
    fn test_bing_provider_creation() {
        let provider = BingMapsProvider::new();
        assert_eq!(provider.name(), "Bing Maps");
    }

    #[test]
    fn test_provider_error_display() {
        let err = TileProviderError::NetworkError("Connection refused".to_string());
        assert!(err.to_string().contains("Network error"));

        let err = TileProviderError::InvalidCoordinates;
        assert!(err.to_string().contains("Invalid"));

        let err = TileProviderError::NotFound;
        assert!(err.to_string().contains("not found"));
    }

    #[test]
    fn test_arcgis_provider_creation() {
        let provider = ArcGisProvider::new();
        assert_eq!(provider.name(), "ArcGIS");
    }

    #[test]
    fn test_arcgis_provider_default() {
        let provider = ArcGisProvider::default();
        assert_eq!(provider.name(), "ArcGIS");
    }

    #[test]
    fn test_provider_factory_google() {
        let provider = ProviderFactory::create("GO2").unwrap();
        assert_eq!(provider.name(), "Google Maps");
    }

    #[test]
    fn test_provider_factory_bing() {
        let provider = ProviderFactory::create("BI").unwrap();
        assert_eq!(provider.name(), "Bing Maps");
    }

    #[test]
    fn test_provider_factory_arcgis() {
        let provider = ProviderFactory::create("ARC").unwrap();
        assert_eq!(provider.name(), "ArcGIS");
    }

    #[test]
    fn test_provider_factory_invalid() {
        let provider = ProviderFactory::create("INVALID");
        assert!(provider.is_none());
    }

    #[test]
    fn test_provider_factory_available() {
        let providers = ProviderFactory::available_providers();
        assert!(providers.contains(&"GO2"));
        assert!(providers.contains(&"BI"));
        assert!(providers.contains(&"ARC"));
    }

    // --- validate_image_response tests ---

    #[test]
    fn test_validate_jpeg() {
        // JPEG magic: FF D8 FF E0
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46];
        assert!(validate_image_response(&jpeg).is_ok());
    }

    #[test]
    fn test_validate_png() {
        // PNG magic: 89 50 4E 47
        let png = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        assert!(validate_image_response(&png).is_ok());
    }

    #[test]
    fn test_validate_html_error() {
        let html = b"<html><body>Error</body></html>";
        let err = validate_image_response(html).unwrap_err();
        match err {
            TileProviderError::NetworkError(msg) => {
                assert!(msg.contains("HTML instead of image"));
            }
            _ => panic!("Expected NetworkError for HTML response"),
        }
    }

    #[test]
    fn test_validate_too_short() {
        let short = [0xFF];
        assert!(validate_image_response(&short).is_err());
    }

    #[test]
    fn test_validate_empty() {
        let empty: [u8; 0] = [];
        assert!(validate_image_response(&empty).is_err());
    }

    #[test]
    fn test_validate_unknown_format_allowed() {
        // Not JPEG, PNG, or HTML — allowed
        let data = [0x00, 0x00, 0x00, 0x00];
        assert!(validate_image_response(&data).is_ok());
    }

    // --- provider_info tests ---

    #[test]
    fn test_provider_info_found() {
        let info = provider_info("GO2").unwrap();
        assert_eq!(info.id, "GO2");
        assert_eq!(info.display_name, "Google Maps");
        assert!(info.requires_auth);
    }

    #[test]
    fn test_provider_info_case_insensitive() {
        let info = provider_info("go2").unwrap();
        assert_eq!(info.id, "GO2");
    }

    /// bead-gy8: Google is the only provider with a bulk-download ToS notice;
    /// every other provider returns None (no warning clutter).
    #[test]
    fn test_provider_tos_warning_only_for_google() {
        assert!(provider_tos_warning("GO2").is_some());
        assert!(provider_tos_warning("GOOGLE").is_some());
        assert!(provider_tos_warning("google").is_some());
        assert!(provider_tos_warning("ARC").is_none());
        assert!(provider_tos_warning("BI").is_none());
        assert!(provider_tos_warning("").is_none());
    }

    /// bead-u8u: a provider that accepts the connection but never responds
    /// (black-holing, e.g. Google throttling bulk download) must not stall the
    /// fetch forever. fetch_image_with_timeout returns Err(timeout) within the
    /// bound so FailoverProvider can route to the backup chain.
    #[tokio::test]
    async fn test_fetch_image_times_out_on_hanging_server() {
        // Server that accepts and holds the connection open without ever
        // writing a response.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                if let Ok((socket, _peer)) = listener.accept().await {
                    held.push(socket); // hold open, never respond
                }
            }
        });

        let client = reqwest::Client::builder().build().unwrap();
        let url = format!("http://{}/tile.jpg", addr);

        // Outer 5s bound proves fetch_image_with_timeout RETURNED rather than
        // hanging; the inner 300ms timeout must produce the Err.
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            fetch_image_with_timeout(&client, &url, std::time::Duration::from_millis(300)),
        )
        .await;

        match result {
            Ok(Err(TileProviderError::NetworkError(msg))) => {
                assert!(
                    msg.contains("timeout"),
                    "expected timeout error, got: {msg}"
                );
            }
            other => panic!("expected Err(timeout), got: {other:?}"),
        }
    }

    #[test]
    fn test_provider_info_not_found() {
        assert!(provider_info("UNKNOWN").is_none());
    }

    #[test]
    fn test_provider_info_all_providers() {
        for id in PROVIDER_IDS {
            let info = provider_info(id).unwrap();
            assert_eq!(info.id, *id);
        }
    }

    // --- ProviderFactory::create — all providers ---

    #[test]
    fn test_factory_create_naip() {
        let p = ProviderFactory::create("NAIP").unwrap();
        assert_eq!(p.name(), "USGS NAIP");
    }

    #[test]
    fn test_factory_create_usgs() {
        let p = ProviderFactory::create("USGS").unwrap();
        assert_eq!(p.name(), "USGS Topo");
    }

    #[test]
    fn test_factory_create_eox() {
        let p = ProviderFactory::create("EOX").unwrap();
        assert_eq!(p.name(), "EOX Maps");
    }

    #[test]
    fn test_factory_create_firefly() {
        let p = ProviderFactory::create("FIREFLY").unwrap();
        assert_eq!(p.name(), "Firefly");
    }

    #[test]
    fn test_factory_create_yndx() {
        let p = ProviderFactory::create("YNDX").unwrap();
        assert_eq!(p.name(), "Yandex Maps");
    }

    #[test]
    fn test_factory_create_apple() {
        let p = ProviderFactory::create("APPLE").unwrap();
        assert_eq!(p.name(), "Apple Maps");
    }

    #[test]
    fn test_factory_create_aliases() {
        // Alternate names
        assert!(ProviderFactory::create("GOOGLE").is_some());
        assert!(ProviderFactory::create("BING").is_some());
        assert!(ProviderFactory::create("ARCGIS").is_some());
        assert!(ProviderFactory::create("YANDEX").is_some());
    }

    #[test]
    fn test_factory_available_providers_full() {
        let providers = ProviderFactory::available_providers();
        assert_eq!(providers.len(), 9);
        let expected = [
            "GO2", "BI", "ARC", "NAIP", "USGS", "EOX", "FIREFLY", "YNDX", "APPLE",
        ];
        for id in &expected {
            assert!(providers.contains(id), "missing provider {}", id);
        }
    }

    // --- Provider name tests for uncovered providers ---

    #[test]
    fn test_naip_provider_name() {
        assert_eq!(UsgsNaipProvider::new().name(), "USGS NAIP");
    }

    #[test]
    fn test_usgs_topo_provider_name() {
        assert_eq!(UsgsTopoProvider::new().name(), "USGS Topo");
    }

    #[test]
    fn test_eox_provider_name() {
        assert_eq!(EoxProvider::new().name(), "EOX Maps");
    }

    #[test]
    fn test_firefly_provider_name() {
        assert_eq!(FireflyProvider::new().name(), "Firefly");
    }

    #[test]
    fn test_yandex_provider_name() {
        assert_eq!(YandexMapsProvider::new().name(), "Yandex Maps");
    }

    #[test]
    fn test_yandex_next_server() {
        let provider = YandexMapsProvider::new();
        // Should cycle 1-4
        let s1 = provider.next_server();
        assert!((1..=4).contains(&s1));
        let s2 = provider.next_server();
        assert!((1..=4).contains(&s2));
    }

    #[test]
    fn test_apple_provider_name() {
        assert_eq!(AppleMapsProvider::new().name(), "Apple Maps");
    }

    #[test]
    fn test_tile_provider_error_rate_limited() {
        let err = TileProviderError::RateLimited;
        assert!(err.to_string().contains("Rate limited"));
    }

    // --- Default impl coverage ---

    #[test]
    fn test_google_provider_default() {
        let p = GoogleMapsProvider::default();
        assert_eq!(p.name(), "Google Maps");
    }

    #[test]
    fn test_bing_provider_default() {
        let p = BingMapsProvider::default();
        assert_eq!(p.name(), "Bing Maps");
    }

    #[test]
    fn test_naip_provider_default() {
        let p = UsgsNaipProvider::default();
        assert_eq!(p.name(), "USGS NAIP");
    }

    #[test]
    fn test_usgs_topo_provider_default() {
        let p = UsgsTopoProvider::default();
        assert_eq!(p.name(), "USGS Topo");
    }

    #[test]
    fn test_eox_provider_default() {
        let p = EoxProvider::default();
        assert_eq!(p.name(), "EOX Maps");
    }

    #[test]
    fn test_firefly_provider_default() {
        let p = FireflyProvider::default();
        assert_eq!(p.name(), "Firefly");
    }

    #[test]
    fn test_yandex_provider_default() {
        let p = YandexMapsProvider::default();
        assert_eq!(p.name(), "Yandex Maps");
    }

    #[test]
    fn test_apple_provider_default() {
        let p = AppleMapsProvider::default();
        assert_eq!(p.name(), "Apple Maps");
    }

    // --- fetch_image / test_provider_coverage ---

    #[tokio::test]
    async fn test_provider_coverage_unknown_provider() {
        let result = test_provider_coverage("NONEXISTENT", 0.0, 0.0, 10).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Unknown provider"));
    }

    #[tokio::test]
    async fn test_provider_coverage_invalid_coords() {
        // Use lat/lng that tile_to_tile rejects
        let result = test_provider_coverage("GO2", f64::NAN, 0.0, 10).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.contains("Invalid coordinates") || err.contains("Coverage test failed"));
    }

    // fetch() methods are network-dependent, skip per plan

    // --- PROVIDER_INFO properties ---

    #[test]
    fn test_provider_info_zoom_ranges() {
        let info = provider_info("GO2").unwrap();
        assert_eq!(info.min_zoom, 0);
        assert_eq!(info.max_zoom, 21);
        assert!(info.requires_auth);

        let info = provider_info("BI").unwrap();
        assert_eq!(info.min_zoom, 1);
        assert_eq!(info.max_zoom, 19);
        assert!(!info.requires_auth);

        let info = provider_info("APPLE").unwrap();
        assert!(info.requires_auth);
    }

    #[test]
    fn test_provider_info_all_have_names() {
        for info in PROVIDER_INFO {
            assert!(
                !info.display_name.is_empty(),
                "{} has empty display_name",
                info.id
            );
            assert!(!info.id.is_empty(), "provider has empty id");
        }
    }
}

// --- Source-level failover tests (bead-p8y) ---

#[cfg(test)]
mod failover_tests {
    use super::*;
    use crate::test_utils::{MINIMAL_JPEG, Scripted, ScriptedProvider};
    use std::time::Duration;

    fn tiny_budget() -> FailoverBudget {
        FailoverBudget {
            max_consecutive_failures: 2,
            max_rate_limit_hits: 2,
            demote_duration: Duration::from_secs(10),
            probe_interval: Duration::from_millis(1),
        }
    }

    #[test]
    fn test_failover_chain_ids() {
        assert_eq!(failover_chain_ids("GO2"), vec!["BI", "ARC"]);
        assert_eq!(failover_chain_ids("EOX"), vec!["BI", "ARC"]);
        assert_eq!(failover_chain_ids("NAIP"), vec!["BI", "ARC"]);
        assert_eq!(failover_chain_ids("BI"), vec!["ARC", "YNDX"]);
        assert_eq!(failover_chain_ids("bing"), vec!["ARC", "YNDX"]);
        assert_eq!(failover_chain_ids("ARC"), vec!["BI", "YNDX"]);
        // Never the primary itself, never GO2 (ToS: no bulk tile download).
        for id in PROVIDER_IDS {
            let chain = failover_chain_ids(id);
            assert!(
                !chain.contains(&"GO2"),
                "GO2 must never be a failover target"
            );
            assert!(
                !chain.iter().any(|c| c.eq_ignore_ascii_case(id)),
                "chain must skip the primary"
            );
        }
    }

    /// bead-1wm: dashboard observability reads this snapshot — it must
    /// reflect the demote window and the error-budget counters.
    #[tokio::test]
    async fn test_failover_health_reflects_demote_state() {
        let primary = Arc::new(ScriptedProvider::new(vec![Scripted::Fail]));
        let backup = Arc::new(ScriptedProvider::new(vec![Scripted::Ok]));
        let fp = FailoverProvider::new("ARC".into(), primary, vec![backup], tiny_budget());

        // Fresh: primary healthy, counters zero.
        let h = fp.health();
        assert_eq!(h.primary_id, "ARC");
        assert!(!h.demoted);
        assert_eq!(h.demote_remaining_secs, None);
        assert_eq!(h.consecutive_failures, 0);
        assert_eq!(h.rate_limit_hits, 0);

        // Under-budget failure: counter climbs, still not demoted.
        assert!(fp.fetch(1, 2, 10).await.is_err());
        assert_eq!(fp.health().consecutive_failures, 1);
        assert!(!fp.health().demoted);

        // Budget exhausted: demoted with a live window (served from chain).
        assert!(fp.fetch(1, 2, 10).await.is_ok());
        let h = fp.health();
        assert!(h.demoted);
        let remaining = h.demote_remaining_secs.expect("demoted");
        assert!((1..=10).contains(&remaining));

        // NotFound is a coverage gap, not a failure: a fresh provider stays healthy.
        let primary2 = Arc::new(ScriptedProvider::new(vec![Scripted::NotFound]));
        let fp2 = FailoverProvider::new("BI".into(), primary2, vec![], tiny_budget());
        let _ = fp2.fetch(1, 2, 10).await; // empty chain -> error, but no demote
        let h = fp2.health();
        assert!(!h.demoted);
        assert_eq!(h.consecutive_failures, 0);
    }

    #[tokio::test]
    async fn test_failover_healthy_primary_serves() {
        let primary = Arc::new(ScriptedProvider::new(vec![Scripted::Ok]));
        let backup = Arc::new(ScriptedProvider::new(vec![Scripted::Ok]));
        let fp = FailoverProvider::new(
            "ARC".into(),
            primary.clone(),
            vec![backup.clone()],
            tiny_budget(),
        );
        let data = fp.fetch(1, 2, 10).await.unwrap();
        assert_eq!(data, MINIMAL_JPEG.to_vec());
        assert_eq!(primary.calls(), 1);
        assert_eq!(backup.calls(), 0, "chain untouched while primary healthy");
    }

    #[tokio::test]
    async fn test_failover_demotes_after_consecutive_failures() {
        let primary = Arc::new(ScriptedProvider::new(vec![Scripted::Fail]));
        let backup = Arc::new(ScriptedProvider::new(vec![Scripted::Ok]));
        let fp = FailoverProvider::new(
            "ARC".into(),
            primary.clone(),
            vec![backup.clone()],
            tiny_budget(),
        );
        // Under budget: error surfaces (per-tile fallback handles it).
        assert!(fp.fetch(1, 2, 10).await.is_err());
        // Budget exceeded: demote + route to backup.
        let data = fp.fetch(1, 2, 10).await.unwrap();
        assert_eq!(data, MINIMAL_JPEG.to_vec());
        assert_eq!(backup.calls(), 1);
        // Demoted: backup keeps serving, primary not retried in window.
        let _ = fp.fetch(1, 2, 10).await.unwrap();
        assert_eq!(backup.calls(), 2);
        assert_eq!(
            primary.calls(),
            2,
            "demoted primary not retried within window"
        );
    }

    #[tokio::test]
    async fn test_failover_demotes_after_rate_limits() {
        let primary = Arc::new(ScriptedProvider::new(vec![Scripted::RateLimited]));
        let backup = Arc::new(ScriptedProvider::new(vec![Scripted::Ok]));
        let fp = FailoverProvider::new(
            "BI".into(),
            primary.clone(),
            vec![backup.clone()],
            tiny_budget(),
        );
        assert!(fp.fetch(1, 2, 10).await.is_err()); // 429 #1
        let data = fp.fetch(1, 2, 10).await.unwrap(); // 429 #2 -> demote -> backup
        assert_eq!(data, MINIMAL_JPEG.to_vec());
        assert_eq!(backup.calls(), 1);
    }

    #[tokio::test]
    async fn test_failover_not_found_routes_to_chain_without_demoting() {
        // NotFound = coverage gap, not a source failure: serve from chain, keep primary healthy.
        let primary = Arc::new(ScriptedProvider::new(vec![
            Scripted::NotFound,
            Scripted::Ok,
        ]));
        let backup = Arc::new(ScriptedProvider::new(vec![Scripted::Ok]));
        let fp = FailoverProvider::new(
            "ARC".into(),
            primary.clone(),
            vec![backup.clone()],
            tiny_budget(),
        );
        let data = fp.fetch(1, 2, 10).await.unwrap();
        assert_eq!(data, MINIMAL_JPEG.to_vec());
        assert_eq!(backup.calls(), 1);
        // Primary still healthy: next fetch served by primary, backup idle.
        let data = fp.fetch(1, 2, 10).await.unwrap();
        assert_eq!(data, MINIMAL_JPEG.to_vec());
        assert_eq!(primary.calls(), 2);
        assert_eq!(backup.calls(), 1, "NotFound must not demote the primary");
    }

    #[tokio::test]
    async fn test_failover_probe_restores_primary() {
        // primary: Fail, Fail (demote), Fail (probe#1), Ok (probe#2 -> restore)
        let primary = Arc::new(ScriptedProvider::new(vec![
            Scripted::Fail,
            Scripted::Fail,
            Scripted::Fail,
            Scripted::Ok,
        ]));
        let backup = Arc::new(ScriptedProvider::new(vec![Scripted::Ok]));
        let fp = FailoverProvider::new(
            "ARC".into(),
            primary.clone(),
            vec![backup.clone()],
            tiny_budget(),
        );
        assert!(fp.fetch(1, 2, 10).await.is_err()); // fail #1, under budget
        let d = fp.fetch(1, 2, 10).await.unwrap(); // fail #2 -> demote -> backup
        assert_eq!(d, MINIMAL_JPEG.to_vec());
        assert_eq!(backup.calls(), 1);
        // Demoted; probe interval elapsed -> probe primary (still failing) -> stay demoted.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let d = fp.fetch(1, 2, 10).await.unwrap();
        assert_eq!(d, MINIMAL_JPEG.to_vec());
        assert_eq!(backup.calls(), 2);
        assert_eq!(primary.calls(), 3, "probe must retry the demoted primary");
        // Probe primary now succeeds -> restore.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let d = fp.fetch(1, 2, 10).await.unwrap();
        assert_eq!(d, MINIMAL_JPEG.to_vec());
        assert_eq!(primary.calls(), 4);
        // Restored: primary serves again, backup idle.
        let d = fp.fetch(1, 2, 10).await.unwrap();
        assert_eq!(d, MINIMAL_JPEG.to_vec());
        assert_eq!(primary.calls(), 5);
        assert_eq!(backup.calls(), 2, "backup idle after restore");
    }

    #[tokio::test]
    async fn test_failover_all_fail_returns_err() {
        let primary = Arc::new(ScriptedProvider::new(vec![Scripted::Fail]));
        let backup = Arc::new(ScriptedProvider::new(vec![Scripted::RateLimited]));
        let fp = FailoverProvider::new(
            "BI".into(),
            primary.clone(),
            vec![backup.clone()],
            tiny_budget(),
        );
        assert!(fp.fetch(1, 2, 10).await.is_err()); // primary fail #1
        // fail #2 -> demote -> chain also fails -> error propagates.
        assert!(fp.fetch(1, 2, 10).await.is_err());
        assert_eq!(backup.calls(), 1);
    }

    #[test]
    fn test_failover_name() {
        let primary = Arc::new(ScriptedProvider::new(vec![Scripted::Ok]));
        let fp = FailoverProvider::new("GO2".into(), primary, vec![], tiny_budget());
        assert!(fp.name().contains("Scripted"));
        assert!(fp.name().contains("failover"));
    }

    #[test]
    fn test_create_failover() {
        let p = ProviderFactory::create_failover("GO2").unwrap();
        assert!(p.name().contains("failover"));
        assert!(ProviderFactory::create_failover("NONEXISTENT").is_none());
    }

    #[test]
    fn test_failover_budget_default() {
        let b = FailoverBudget::default();
        assert_eq!(b.max_consecutive_failures, 10);
        assert_eq!(b.max_rate_limit_hits, 3);
        assert_eq!(b.demote_duration, Duration::from_secs(600));
        assert_eq!(b.probe_interval, Duration::from_secs(60));
    }
}
