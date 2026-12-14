// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

use parking_lot::{Mutex as ParkMutex, RwLock};
use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;

use crate::config::AutoOrthoConfig;
use crate::pipeline::cache::DdsCache;
use crate::stats::StatsStore;
use crate::tiles::fetcher::TileFetcher;
use crate::tiles::provider::ProviderFactory;
use crate::webui::custommap::CustomMapStore;
use crate::xplane::FlightDataTracker;
use crate::xplane::dataref::DatarefTracker;

#[derive(Clone)]
pub struct AppContext {
    pub config: Arc<RwLock<AutoOrthoConfig>>,
    pub stats: Arc<StatsStore>,
    pub tracker: Arc<dyn FlightDataTracker>,
    pub fetcher: Arc<TileFetcher>,
    pub dds_cache: Option<Arc<ParkMutex<DdsCache>>>,
    pub custom_map: Arc<CustomMapStore>,
    pub tile_progress: Arc<crate::ui::state::TileProgress>,
}

impl AppContext {
    /// Create a TileFetcher from config.
    pub fn new_fetcher(config: &AutoOrthoConfig) -> TileFetcher {
        let chunk_cache_entries = config.chunk_memory_cache_entries();
        TileFetcher::with_cache_size(chunk_cache_entries, &config.tile.provider)
    }

    /// Create an optional DDS cache from config.
    pub fn new_cache(config: &AutoOrthoConfig) -> Option<Arc<ParkMutex<DdsCache>>> {
        if !config.cache.enable_dds_cache {
            return None;
        }
        let cache_dir = PathBuf::from(&config.cache_dir).join("dds");
        DdsCache::open(cache_dir, config.cache.dds_cache_size_mb * 1024 * 1024)
            .ok()
            .map(|cache| Arc::new(ParkMutex::new(cache)))
    }

    pub async fn init(config: AutoOrthoConfig) -> Result<Self, Box<dyn Error>> {
        let _provider = ProviderFactory::create(&config.tile.provider)
            .ok_or_else(|| format!("Unknown tile provider: {}", config.tile.provider))?;

        let custom_map_path = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("autoortho")
            .join("custom_map.json");
        let custom_map = CustomMapStore::load(custom_map_path);

        let fetcher = Arc::new(Self::new_fetcher(&config));
        let dds_cache = Self::new_cache(&config);

        let tile_progress = Arc::new(crate::ui::state::TileProgress::new());
        let stats = Arc::new(StatsStore::new());

        let tracker = Arc::new(DatarefTracker::new());

        Ok(Self {
            config: Arc::new(RwLock::new(config)),
            stats,
            tracker,
            fetcher,
            dds_cache,
            custom_map,
            tile_progress,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_app_context_init_default() {
        let tmp = TempDir::new().unwrap();
        let mut config = AutoOrthoConfig::default();
        config.cache_dir = tmp.path().to_string_lossy().to_string();

        let context = AppContext::init(config)
            .await
            .expect("Failed to init context");
        assert_eq!(context.config.read().tile.provider, "ARC");
    }

    #[test]
    fn test_new_fetcher_returns_correct_provider() {
        let mut config = AutoOrthoConfig::default();
        config.tile.provider = "GO2".to_string();
        let fetcher = AppContext::new_fetcher(&config);
        // Verify fetcher works by checking it starts with empty cache
        // (provider name is tested indirectly via fetch behavior)
        assert_eq!(fetcher.default_provider_id(), "GO2");
    }

    #[test]
    fn test_new_fetcher_default_provider() {
        let config = AutoOrthoConfig::default();
        let fetcher = AppContext::new_fetcher(&config);
        assert_eq!(fetcher.default_provider_id(), "ARC");
    }

    #[test]
    fn test_new_cache_disabled() {
        let mut config = AutoOrthoConfig::default();
        config.cache.enable_dds_cache = false;
        assert!(AppContext::new_cache(&config).is_none());
    }

    #[test]
    fn test_new_cache_enabled() {
        let tmp = TempDir::new().unwrap();
        let mut config = AutoOrthoConfig::default();
        config.cache_dir = tmp.path().to_string_lossy().to_string();
        config.cache.enable_dds_cache = true;
        assert!(AppContext::new_cache(&config).is_some());
    }
}
