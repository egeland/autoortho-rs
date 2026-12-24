//! Tile generation pipeline.
//!
//! Owns the fetch → decode → compose → compress → DDS pipeline.
//! Independently testable without a live filesystem or network.

use crate::pipeline::dds::DdsFormat;
use crate::tiles::assembler::{AssemblyConfig, AssemblyResult, assemble_tile};
use crate::tiles::fetcher::TileFetcher;
use crate::tiles::zoom::ChunkGrid;
use crate::ui::state::TileProgress;
use crate::webui::custommap::CustomMapStore;
use std::sync::Arc;
use std::time::Instant;
use thiserror::Error;
use tracing::{debug, warn};

/// Chunks fetched in flight at once (bead-0x4). Bounded so a provider can't
/// be swamped; the rate limiter still gates the actual request rate.
const CHUNK_CONCURRENCY: usize = 8;

/// Fetch `coords.len()` chunks with at most `limit` in flight, via
/// `fetch(index)`. Results come back in INDEX order (futures_util
/// `buffered` yields in stream order while polling up to `limit` at once —
/// `buffer_unordered` would yield completion order and paste imagery into
/// the wrong quadrant). `None` slots are holes the assembler fills with
/// the fallback colour.
async fn fetch_chunks_concurrent<F, Fut>(
    coords: &[(u32, u32)],
    limit: usize,
    fetch: F,
) -> Vec<Option<Vec<u8>>>
where
    F: Fn(usize) -> Fut,
    Fut: std::future::Future<Output = Option<Vec<u8>>>,
{
    use futures_util::stream::StreamExt;
    futures_util::stream::iter(0..coords.len())
        .map(fetch)
        .buffered(limit.max(1))
        .collect::<Vec<_>>()
        .await
}

/// Errors that can occur during tile generation.
#[derive(Debug, Error)]
pub enum TileGeneratorError {
    #[error("IO error: {0}")]
    Io(String),
}

/// Generates DDS tiles from coordinates, independent of filesystem concerns.
pub struct TileGenerator {
    fetcher: Arc<TileFetcher>,
    format: DdsFormat,
    custom_map: Option<Arc<CustomMapStore>>,
    default_provider: String,
    tile_progress: Option<Arc<TileProgress>>,
}

impl TileGenerator {
    /// Health snapshot of the fetcher's provider when it has failover
    /// (bead-1wm pass-through for the streamer gate).
    pub fn provider_health(&self) -> Option<crate::tiles::provider::ProviderHealth> {
        self.fetcher.provider_health()
    }

    pub fn new(fetcher: Arc<TileFetcher>, default_provider: &str) -> Self {
        Self {
            fetcher,
            format: DdsFormat::BC3,
            custom_map: None,
            default_provider: default_provider.to_string(),
            tile_progress: None,
        }
    }

    pub fn format(mut self, format: DdsFormat) -> Self {
        self.format = format;
        self
    }

    /// Get the current DDS format.
    pub fn dds_format(&self) -> DdsFormat {
        self.format
    }

    pub fn custom_map(mut self, custom_map: Arc<CustomMapStore>) -> Self {
        self.custom_map = Some(custom_map);
        self
    }

    pub fn tile_progress(mut self, progress: Arc<TileProgress>) -> Self {
        self.tile_progress = Some(progress);
        self
    }

    /// Get the provider for a tile based on custom map overrides.
    fn get_provider_for_tile(&self, row: u32, col: u32, zoom: u32) -> String {
        let (center_lat, center_lon) =
            match crate::tiles::coords::TileCoords::tile_to_latlng(col, row, zoom) {
                Ok(coords) => coords,
                Err(_) => return self.default_provider.clone(),
            };

        let cell_key = format!(
            "{},{}",
            center_lat.floor() as i32,
            center_lon.floor() as i32
        );

        if let Some(ref custom_map) = self.custom_map {
            let cells = custom_map.get_cells();
            if let Some(provider) = cells.get(&cell_key) {
                return provider.clone();
            }
        }

        self.default_provider.clone()
    }

    /// Generate a complete DDS tile by fetching and assembling chunks.
    pub async fn generate_tile(
        &self,
        row: u32,
        col: u32,
        maptype: &str,
        zoom: u32,
    ) -> Result<AssemblyResult, TileGeneratorError> {
        let start = Instant::now();
        let config = AssemblyConfig {
            chunks_per_side: 16,
            chunk_size: 256,
            format: self.format,
            missing_color: [66, 77, 55],
            seasonal_saturation: 1.0,
        };

        let grid = ChunkGrid {
            col,
            row,
            width: 16,
            height: 16,
            zoom,
            pixel_width: 4096,
            pixel_height: 4096,
        };

        if let Some(ref tp) = self.tile_progress {
            tp.start(row, col, zoom, maptype);
        }

        let coords: Vec<(u32, u32)> = grid.iter_chunks().collect();
        let fetcher = self.fetcher.clone();
        let tile_progress = self.tile_progress.clone();
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let jpeg_chunks = fetch_chunks_concurrent(&coords, CHUNK_CONCURRENCY, |i| {
            let (chunk_col, chunk_row) = coords[i];
            // Custom-map per-chunk provider override (bead: same lookup as
            // the old sequential loop).
            let provider_id = self.get_provider_for_tile(chunk_row, chunk_col, zoom);
            let fetcher = fetcher.clone();
            let maptype = maptype.to_string();
            let counter = counter.clone();
            let tile_progress = tile_progress.clone();
            async move {
                let result = fetcher
                    .get_chunk_data_with_provider(
                        chunk_row,
                        chunk_col,
                        &maptype,
                        zoom,
                        &provider_id,
                    )
                    .await;
                let slot = match result {
                    Ok(Some(data)) => Some(data.to_vec()),
                    _ => None,
                };
                let done = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if let Some(ref tp) = tile_progress {
                    tp.update_progress(done);
                }
                slot
            }
        })
        .await;

        let result = assemble_tile(&jpeg_chunks, &config)
            .map_err(|e| TileGeneratorError::Io(e.to_string()))?;

        let elapsed = start.elapsed();
        debug!(
            "Generated DDS tile {}_{}_{}_{}: {}×{}, {}/{} chunks decoded, {:?}",
            row,
            col,
            maptype,
            zoom,
            config.tile_size(),
            config.tile_size(),
            result.chunks_decoded,
            config.total_chunks(),
            elapsed,
        );

        if result.chunks_failed > 0 {
            warn!(
                "Tile {}_{}_{}_{}: {} chunks used fallback color",
                row, col, maptype, zoom, result.chunks_failed
            );
        }

        if let Some(ref tp) = self.tile_progress {
            tp.finish();
        }

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::MockProvider;

    fn make_generator() -> TileGenerator {
        let provider = Arc::new(MockProvider);
        let fetcher = TileFetcher::new(provider, "ARC");
        TileGenerator::new(Arc::new(fetcher), "ARC")
    }

    #[tokio::test]
    async fn test_generate_tile_returns_valid_dds() {
        let tile_gen = make_generator();
        let result = tile_gen.generate_tile(100, 200, "BI", 16).await.unwrap();
        // Mock returns minimal JPEGs that can't decode to 256x256,
        // so chunks use fallback color — but pipeline runs and DDS is produced
        assert!(!result.dds_data.is_empty());
        // DDS magic number
        assert_eq!(&result.dds_data[0..4], b"DDS ");
    }

    #[tokio::test]
    async fn fetch_chunks_concurrent_preserves_order() {
        // bead-0x4: bounded-concurrent fetch must place each chunk at its
        // row-major index — a reordering bug would paste imagery in the
        // wrong quadrant (geographic corruption, invisible in tests that
        // only check "a DDS came out"). Completion order here is the
        // REVERSE of request order.
        struct RevDelay;
        impl RevDelay {
            async fn fetch(&self, i: usize) -> Option<Vec<u8>> {
                // Later indices finish first.
                tokio::time::sleep(std::time::Duration::from_millis((32 - i as u64) * 2)).await;
                Some(vec![i as u8; 4])
            }
        }
        let d = RevDelay;
        let coords: Vec<(u32, u32)> = (0..16).map(|i| (i as u32, 7)).collect();
        let got = fetch_chunks_concurrent(&coords, 4, |i| d.fetch(i)).await;
        assert_eq!(got.len(), 16);
        for (i, slot) in got.iter().enumerate() {
            assert_eq!(
                slot.as_ref().map(|v| v[0]),
                Some(i as u8),
                "slot {i} holds the wrong chunk"
            );
        }
    }

    #[tokio::test]
    async fn fetch_chunks_concurrent_respects_limit() {
        // Never more than `limit` fetches in flight (provider load bound).
        use std::sync::atomic::{AtomicUsize, Ordering};
        static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
        static MAX_SEEN: AtomicUsize = AtomicUsize::new(0);
        let coords: Vec<(u32, u32)> = (0..64).map(|i| (i, 0)).collect();
        let got = fetch_chunks_concurrent(&coords, 4, |_i| {
            let n = IN_FLIGHT.fetch_add(1, Ordering::SeqCst) + 1;
            MAX_SEEN.fetch_max(n, Ordering::SeqCst);
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
                Some(vec![])
            }
        })
        .await;
        assert_eq!(got.len(), 64);
        assert!(
            MAX_SEEN.load(Ordering::SeqCst) <= 4,
            "in-flight exceeded the bound: {}",
            MAX_SEEN.load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn fetch_chunks_concurrent_keeps_hole_positions() {
        // Failed fetches stay None at their index (fallback colour lands in
        // the right quadrant).
        let coords: Vec<(u32, u32)> = (0..8).map(|i| (i, 0)).collect();
        let got = fetch_chunks_concurrent(&coords, 4, |i| async move {
            if i == 3 { None } else { Some(vec![i as u8]) }
        })
        .await;
        assert_eq!(got[3], None);
        assert_eq!(got[7].as_ref().unwrap()[0], 7);
    }

    #[tokio::test]
    async fn test_generate_tile_all_chunks_fail_with_mock() {
        // Mock JPEGs are too small for the assembler, so all use fallback color
        let tile_gen = make_generator();
        let result = tile_gen.generate_tile(0, 0, "GO2", 12).await.unwrap();
        assert_eq!(result.chunks_failed, 256);
    }

    #[tokio::test]
    async fn test_get_provider_default() {
        let tile_gen = make_generator();
        let provider = tile_gen.get_provider_for_tile(100, 200, 16);
        assert_eq!(provider, "ARC");
    }

    #[test]
    fn test_tile_generator_builder() {
        let provider = Arc::new(MockProvider);
        let fetcher = Arc::new(TileFetcher::new(provider, "ARC"));
        let tile_gen = TileGenerator::new(fetcher.clone(), "GO2").format(DdsFormat::BC1);
        assert_eq!(tile_gen.default_provider, "GO2");
    }
}
