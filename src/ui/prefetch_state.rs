// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! Route prefetch state.
//!
//! This module encapsulates the UI state for route prefetching —
//! materializing pack tiles along a flight route (or around a departure
//! airport) before they're needed.

/// Rough per-tile cost assumptions for the prefetch estimate (bead-5pr).
/// Static until a measured fetch-rate store exists (the bead allows "static
/// assumption otherwise"; per-tile elapsed is currently only debug-logged).
/// Tune as real-world data arrives.
pub const ESTIMATE_DOWNLOAD_BYTES_PER_TILE: f64 = 3.0 * 1024.0 * 1024.0; // ~256 JPEG chunks
pub const ESTIMATE_DISK_BYTES_PER_TILE: f64 = 4096.0 * 4096.0; // 4096² BC3/DXT5 DDS (1 byte/px)
pub const ESTIMATE_SECONDS_PER_TILE: f64 = 4.0; // ~ao-pc E2E uncached; throttling is slower

/// Cost estimate for a route prefetch, shown before committing (bead-5pr).
#[derive(Debug, Clone, PartialEq)]
pub struct CostEstimate {
    pub tiles: u32,
    pub download_gb: f64,
    pub disk_gb: f64,
    pub eta_seconds: f64,
}

/// Estimate the cost of prefetching `tiles` tiles from static per-tile
/// assumptions. Pure — the testable seam for bead-5pr.
pub fn estimate_route_cost(tiles: u32) -> CostEstimate {
    let n = tiles as f64;
    CostEstimate {
        tiles,
        download_gb: n * ESTIMATE_DOWNLOAD_BYTES_PER_TILE / 1e9,
        disk_gb: n * ESTIMATE_DISK_BYTES_PER_TILE / 1e9,
        eta_seconds: n * ESTIMATE_SECONDS_PER_TILE,
    }
}

/// Compare an estimate's disk footprint against available space (bead-v76).
/// Returns `Some(warning)` when the footprint would exceed the free space,
/// `None` when it fits or free space is unknown (a probe failure must not
/// block a prefetch). Pure — testable seam.
pub fn space_warning(disk_gb: f64, available_bytes: Option<u64>) -> Option<String> {
    let free = available_bytes?;
    let needed_bytes = disk_gb * 1e9;
    if needed_bytes > free as f64 {
        Some(format!(
            "Estimated {:.1} GB footprint exceeds {:.1} GB of free disk space",
            disk_gb,
            free as f64 / 1e9
        ))
    } else {
        None
    }
}

/// Route prefetch state.
#[derive(Debug, Clone)]
pub struct PrefetchState {
    /// Whether a prefetch operation is currently running
    pub running: bool,
    /// When the running prefetch started — drives the observed-rate ETA
    /// (bead-p5y live feedback).
    pub started: Option<std::time::Instant>,
    /// Current status message
    pub status: Option<String>,
    /// Number of waypoints completed
    pub completed: u32,
    /// Total waypoints to prefetch
    pub total: u32,
    /// Cancellation token for the running prefetch
    pub cancel: Option<tokio_util::sync::CancellationToken>,
    /// Cost estimate awaiting confirmation (bead-5pr). Some = show the confirm
    /// dialog before starting; None = no pending confirmation.
    pub pending_estimate: Option<CostEstimate>,
    /// Disk-space warning for the pending estimate (bead-v76). Some = the
    /// estimate would exceed free space; shown alongside the confirm dialog.
    pub pending_estimate_warning: Option<String>,
    /// User-entered departure airport code for airport-area prefetch
    /// (bead-ih9). Empty = not entered.
    pub airport_code: String,
    /// Boxes staged for the pending estimate (bead-p5y). Confirm runs
    /// THESE boxes — route corridor or airport area — and never re-derives
    /// anything from state.
    pub pending_boxes: Option<Vec<crate::scenery::materialize::LatLonBox>>,
    /// Shared (done, total) tile counters written by the background
    /// prefetch task, synced into completed/total by Tick.
    pub pack_progress:
        Option<std::sync::Arc<(std::sync::atomic::AtomicU64, std::sync::atomic::AtomicU64)>>,
}

impl Default for PrefetchState {
    fn default() -> Self {
        Self::new()
    }
}

impl PrefetchState {
    pub fn new() -> Self {
        Self {
            running: false,
            started: None,
            status: None,
            completed: 0,
            total: 0,
            cancel: None,
            pending_estimate: None,
            pending_estimate_warning: None,
            airport_code: String::new(),
            pending_boxes: None,
            pack_progress: None,
        }
    }

    /// Start a prefetch operation.
    pub fn start(&mut self, total: u32, cancel: tokio_util::sync::CancellationToken) {
        self.running = true;
        self.status = Some("Prefetching...".to_string());
        self.completed = 0;
        self.total = total;
        self.cancel = Some(cancel);
        self.started = Some(std::time::Instant::now());
    }

    /// Update prefetch progress.
    pub fn update_progress(&mut self, completed: u32, status: Option<String>) {
        self.completed = completed;
        if let Some(s) = status {
            self.status = Some(s);
        }
    }

    /// Complete the prefetch operation.
    pub fn complete(&mut self) {
        self.running = false;
        self.status = Some("Prefetch complete".to_string());
        self.cancel = None;
    }

    /// Fail the prefetch operation.
    pub fn fail(&mut self, error: String) {
        self.running = false;
        self.status = Some(format!("Error: {}", error));
        self.cancel = None;
    }

    /// Cancel the prefetch operation.
    pub fn cancel(&mut self) {
        if let Some(token) = self.cancel.take() {
            token.cancel();
        }
        self.running = false;
        self.status = Some("Cancelled".to_string());
    }

    /// Progress as a fraction (0.0–1.0).
    pub fn progress(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        self.completed as f32 / self.total as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_prefetch_state_creation() {
        let state = PrefetchState::new();
        assert!(!state.running);
        assert!(state.status.is_none());
        assert_eq!(state.completed, 0);
        assert_eq!(state.total, 0);
        assert!(state.cancel.is_none());
    }

    #[test]
    fn test_prefetch_start() {
        let mut state = PrefetchState::new();
        let token = tokio_util::sync::CancellationToken::new();

        state.start(10, token);
        assert!(state.running);
        assert_eq!(state.total, 10);
        assert_eq!(state.completed, 0);
        assert!(state.cancel.is_some());
    }

    #[test]
    fn test_prefetch_update_progress() {
        let mut state = PrefetchState::new();
        let token = tokio_util::sync::CancellationToken::new();
        state.start(10, token);

        state.update_progress(5, Some("5/10".to_string()));
        assert_eq!(state.completed, 5);
        assert_eq!(state.status.as_deref(), Some("5/10"));
    }

    #[test]
    fn test_prefetch_complete() {
        let mut state = PrefetchState::new();
        let token = tokio_util::sync::CancellationToken::new();
        state.start(10, token);

        state.complete();
        assert!(!state.running);
        assert_eq!(state.status.as_deref(), Some("Prefetch complete"));
        assert!(state.cancel.is_none());
    }

    #[test]
    fn test_prefetch_fail() {
        let mut state = PrefetchState::new();
        let token = tokio_util::sync::CancellationToken::new();
        state.start(10, token);

        state.fail("Network error".to_string());
        assert!(!state.running);
        assert_eq!(state.status.as_deref(), Some("Error: Network error"));
    }

    #[test]
    fn test_prefetch_cancel() {
        let mut state = PrefetchState::new();
        let token = tokio_util::sync::CancellationToken::new();
        state.start(10, token);

        state.cancel();
        assert!(!state.running);
        assert_eq!(state.status.as_deref(), Some("Cancelled"));
        assert!(state.cancel.is_none());
    }

    #[test]
    fn test_prefetch_progress() {
        let mut state = PrefetchState::new();
        assert_eq!(state.progress(), 0.0); // total = 0

        let token = tokio_util::sync::CancellationToken::new();
        state.start(10, token);
        assert_eq!(state.progress(), 0.0);

        state.update_progress(5, None);
        assert!((state.progress() - 0.5).abs() < f32::EPSILON);

        state.update_progress(10, None);
        assert!((state.progress() - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_estimate_route_cost_zero() {
        let e = estimate_route_cost(0);
        assert_eq!(e.tiles, 0);
        assert_eq!(e.download_gb, 0.0);
        assert_eq!(e.disk_gb, 0.0);
        assert_eq!(e.eta_seconds, 0.0);
    }

    #[test]
    fn test_estimate_route_cost_scales_per_tile() {
        let e = estimate_route_cost(100);
        assert_eq!(e.tiles, 100);
        // 100 * 3 MiB / 1e9 ≈ 0.3146 GB
        assert!(
            (e.download_gb - 0.3146).abs() < 0.001,
            "download_gb={}",
            e.download_gb
        );
        // 100 * 4096² / 1e9 ≈ 1.6777 GB
        assert!((e.disk_gb - 1.6777).abs() < 0.001, "disk_gb={}", e.disk_gb);
        // 100 * 4 s = 400 s
        assert!(
            (e.eta_seconds - 400.0).abs() < 0.001,
            "eta={}",
            e.eta_seconds
        );
    }

    #[test]
    fn test_prefetch_state_pending_estimate_default_none() {
        let state = PrefetchState::new();
        assert!(state.pending_estimate.is_none());
    }

    #[test]
    fn test_space_warning_none_when_fits() {
        // 1 GB needed, 2 GB free -> fits, no warning.
        assert!(space_warning(1.0, Some(2_000_000_000)).is_none());
    }

    #[test]
    fn test_space_warning_when_exceeds() {
        // 3 GB needed, 2 GB free -> warning mentioning GB.
        let w = space_warning(3.0, Some(2_000_000_000));
        assert!(w.is_some(), "must warn when footprint exceeds free space");
        assert!(w.unwrap().contains("GB"));
    }

    #[test]
    fn test_space_warning_none_when_space_unknown() {
        // Unknown free space -> no warning (a probe failure must not block).
        assert!(space_warning(100.0, None).is_none());
    }

    #[test]
    fn test_prefetch_state_pending_estimate_warning_default_none() {
        let state = PrefetchState::new();
        assert!(state.pending_estimate_warning.is_none());
    }
}
