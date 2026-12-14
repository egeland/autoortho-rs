// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use autoortho_lib::app_context::AppContext;
use autoortho_lib::config::{AutoOrthoConfig, ConfigSnapshot};
use autoortho_lib::dynamic_zoom::DynamicZoom;
use autoortho_lib::scenery::paths::mount_dir;
use autoortho_lib::tiles::fetcher::TileFetcher;
use autoortho_lib::tiles::provider::ProviderFactory;
use autoortho_lib::tiles::route_prefetch::RoutePrefetchEngine;
use clap::{Parser, Subcommand};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{info, warn};
use tracing_appender::rolling;
use tracing_subscriber::{
    fmt,
    layer::{Layer, SubscriberExt},
};

/// Get platform-appropriate log directory
fn get_log_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("autoortho")
}

/// Initialize logger with file output using tracing
fn init_logger(
    config: &AutoOrthoConfig,
) -> Result<tracing_appender::non_blocking::WorkerGuard, Box<dyn std::error::Error>> {
    // Bridge log macros to tracing
    tracing_log::LogTracer::init().map_err(|e| e.to_string())?;

    let log_dir = get_log_dir();
    std::fs::create_dir_all(&log_dir)?;

    let file_appender: tracing_appender::rolling::RollingFileAppender =
        match config.ui.log_rotation.as_str() {
            "hourly" => rolling::hourly(log_dir, "autoortho"),
            "never" => rolling::never(log_dir, "autoortho"),
            _ => rolling::daily(log_dir, "autoortho"),
        };

    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    let level = if config.ui.debug_mode {
        tracing::Level::DEBUG
    } else {
        tracing::Level::INFO
    };

    let fmt_layer = fmt::layer()
        .with_writer(non_blocking)
        .with_filter(tracing_subscriber::filter::LevelFilter::from_level(level));

    let subscriber = tracing_subscriber::registry().with(fmt_layer);

    tracing::subscriber::set_global_default(subscriber)?;

    tracing::info!(
        "Logger initialized, log_rotation={}",
        config.ui.log_rotation
    );
    Ok(guard)
}

#[derive(Parser)]
#[command(name = "autoortho")]
#[command(version = env!("CARGO_PKG_VERSION"))]
#[command(about = "AutoOrtho - X-Plane satellite scenery manager", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Reset the window position to centered
    ResetWindow,
    /// Launch the desktop UI
    Gui,
    /// Test tile generation for a provider
    TestTile {
        /// Tile provider name (default: ARC)
        provider: Option<String>,
    },
    /// Mount the filesystem at the specified path
    #[cfg(feature = "fuse")]
    Mount {
        /// Mount point path (default: from config)
        mountpoint: Option<String>,
    },
    /// Run the server (default if no subcommand given)
    Run,
    /// Pre-flight: materialize real DDS tiles into an installed pack so
    /// X-Plane loads scenery from real files with no mount running
    /// (plugin-gated backend, docs/adr/plugin-real-files-backend.md).
    Prepare {
        /// Path to an installed scenery pack root (contains terrain/)
        #[arg(long)]
        pack: PathBuf,
        /// Center latitude of the flight area (degrees)
        #[arg(long)]
        lat: f64,
        /// Center longitude of the flight area (degrees)
        #[arg(long)]
        lon: f64,
        /// Radius of the flight area in kilometers
        #[arg(long, default_value_t = 50.0)]
        radius_km: f64,
        /// Tile provider name (e.g. ARC, BI, GOOGLE)
        #[arg(long, default_value = "ARC")]
        provider: String,
    },
}

fn main() -> Result<(), Box<dyn Error>> {
    // Initialize logger: RUST_LOG env var overrides config setting
    let config = AutoOrthoConfig::load();
    let _log_guard = init_logger(&config)?;

    let cli = Cli::parse();

    match cli.command.unwrap_or(Commands::Run) {
        Commands::ResetWindow => {
            let mut config = AutoOrthoConfig::load();
            config.reset_window_position();
            config.save().map_err(|e| e.to_string())?;
            println!(
                "Window position reset to centered. Launch with autoortho gui to see the change."
            );
        }
        Commands::Gui => {
            info!("Launching desktop UI");
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("autoortho-worker")
                .build()
                .expect("Failed to create Tokio runtime");
            autoortho_lib::ui::run(runtime).map_err(|e| format!("GUI error: {}", e))?;
        }
        Commands::TestTile { provider } => {
            let provider_name = provider.as_deref().unwrap_or("ARC");
            let rt = tokio::runtime::Runtime::new()?;
            return rt.block_on(test_tile_generation(provider_name));
        }
        #[cfg(feature = "fuse")]
        Commands::Mount { mountpoint } => {
            let config = AutoOrthoConfig::load();
            let config_mount_dir = mount_dir(&config.xplane_path)
                .to_string_lossy()
                .into_owned();
            let mount = mountpoint.unwrap_or(config_mount_dir);
            let rt = tokio::runtime::Runtime::new()?;
            return rt.block_on(run_with_mount(&mount));
        }
        Commands::Prepare {
            pack,
            lat,
            lon,
            radius_km,
            provider,
        } => {
            let rt = tokio::runtime::Runtime::new()?;
            return rt.block_on(run_prepare(&pack, lat, lon, radius_km, &provider));
        }
        Commands::Run => {
            info!("No subcommand provided, launching GUI mode by default.");
            // Default to GUI when no command specified
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("autoortho-worker")
                .build()
                .expect("Failed to create Tokio runtime");
            autoortho_lib::ui::run(runtime).map_err(|e| format!("GUI error: {}", e))?;
        }
    }

    Ok(())
}

/// Fetch a real satellite tile and write it as a DDS file for inspection.
async fn test_tile_generation(provider_name: &str) -> Result<(), Box<dyn Error>> {
    use autoortho_lib::config::RateLimitConfig;
    use autoortho_lib::pipeline::dds::DdsFormat;
    use autoortho_lib::pipeline::decode::ImageBuffer;
    use autoortho_lib::pipeline::image::Image;
    use autoortho_lib::tiles::assembler::{AssemblyConfig, assemble_tile};

    println!("=== AutoOrtho Tile Generation Test ===");
    println!();

    let provider = ProviderFactory::create(provider_name).expect("Unknown tile provider");
    println!("Provider: {} ({})", provider.name(), provider_name);

    let rate_limit = RateLimitConfig::default();
    let fetcher = Arc::new(TileFetcher::with_rate_limit(
        provider,
        provider_name,
        rate_limit.requests_per_second,
    ));

    // Sydney Opera House area
    let zoom = 14u32;
    let lat = -33.86_f64;
    let lon = 151.21_f64;

    // Convert to fractional tile coordinates, center the 2x2 grid
    let n = 2_f64.powi(zoom as i32);
    let tile_x = (lon + 180.0) / 360.0 * n;
    let lat_rad = lat.to_radians();
    let tile_y =
        (1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / std::f64::consts::PI) / 2.0 * n;
    let base_col = (tile_x - 1.0).floor().max(0.0) as u32;
    let base_row = (tile_y - 1.0).floor().max(0.0) as u32;

    println!("Target: Sydney, Australia (lat {}, lon {})", lat, lon);
    println!(
        "Tile coords: col={}, row={}, zoom={}",
        base_col, base_row, zoom
    );
    println!();

    // Fetch a small grid (2x2 = 4 chunks) centered on target
    let chunks_per_side = 2u32;
    let total = (chunks_per_side * chunks_per_side) as usize;

    println!(
        "Fetching {}x{} = {} chunks...",
        chunks_per_side, chunks_per_side, total
    );

    let mut jpeg_chunks: Vec<Option<Vec<u8>>> = Vec::with_capacity(total);
    let mut fetched = 0u32;
    let mut failed = 0u32;

    for dy in 0..chunks_per_side {
        for dx in 0..chunks_per_side {
            let c = base_col + dx;
            let r = base_row + dy;
            print!("  Chunk ({}, {})...", c, r);

            match fetcher.get_chunk_data(r, c, provider_name, zoom).await {
                Ok(Some(data)) => {
                    println!(" {} bytes", data.len());
                    fetched += 1;
                    jpeg_chunks.push(Some(data.to_vec()));
                }
                Ok(None) => {
                    println!(" no data");
                    failed += 1;
                    jpeg_chunks.push(None);
                }
                Err(e) => {
                    println!(" error: {}", e);
                    failed += 1;
                    jpeg_chunks.push(None);
                }
            }
        }
    }

    println!();
    println!("Fetched: {}/{}, Failed: {}", fetched, total, failed);

    // Save individual JPEG chunks for inspection
    for (i, chunk) in jpeg_chunks.iter().enumerate() {
        if let Some(data) = chunk {
            let path = format!("test_chunk_{}.jpg", i);
            std::fs::write(&path, data)?;
            println!("  Saved {}", path);
        }
    }

    // Compose chunks into a single RGBA image and save as PNG
    println!();
    println!("Composing preview PNG...");
    let tile_px = chunks_per_side * 256;
    let mut tile_image = Image::new(tile_px, tile_px);
    let fallback = Image::new_filled(256, 256, [66, 77, 55, 255]);

    for (i, chunk) in jpeg_chunks.iter().enumerate() {
        let cx = (i as u32 % chunks_per_side) * 256;
        let cy = (i as u32 / chunks_per_side) * 256;

        match chunk {
            Some(data) => {
                if let Ok(buf) = ImageBuffer::from_jpeg(data)
                    && let Ok(img) = Image::from_raw(buf.width, buf.height, buf.data)
                {
                    tile_image.paste(cx, cy, &img).ok();
                    continue;
                }
                tile_image.paste(cx, cy, &fallback).ok();
            }
            None => {
                tile_image.paste(cx, cy, &fallback).ok();
            }
        }
    }

    // Convert our Image to the `image` crate format and save as PNG
    let png_img =
        image::RgbaImage::from_raw(tile_image.width, tile_image.height, tile_image.data.clone())
            .expect("image dimensions match data length");
    png_img.save("test_output.png")?;
    println!("  Saved test_output.png ({}x{} pixels)", tile_px, tile_px);

    // Assemble into DDS
    println!();
    println!("Assembling DDS tile...");
    let assembly_config = AssemblyConfig {
        chunks_per_side,
        chunk_size: 256,
        format: DdsFormat::BC3,
        missing_color: [66, 77, 55],
        seasonal_saturation: 1.0,
    };

    let start = std::time::Instant::now();
    let result = assemble_tile(&jpeg_chunks, &assembly_config)?;
    let elapsed = start.elapsed();

    println!(
        "  DDS size: {} bytes ({:.1} MB)",
        result.dds_data.len(),
        result.dds_data.len() as f64 / 1_048_576.0
    );
    println!("  Chunks decoded: {}/{}", result.chunks_decoded, total);
    println!("  Chunks fallback: {}", result.chunks_failed);
    println!("  Mipmap levels: {}", result.mipmap_count);
    println!("  Assembly time: {:?}", elapsed);

    // Verify DDS header
    assert_eq!(&result.dds_data[0..4], b"DDS ", "Invalid DDS magic");
    assert_eq!(&result.dds_data[84..88], b"DXT5", "Expected BC3/DXT5");
    println!("  Header: valid DDS/DXT5");

    // Write to file for inspection
    let output_path = "test_output.dds";
    std::fs::write(output_path, &result.dds_data)?;
    println!();
    println!("Written to: {}", output_path);
    println!("You can inspect this with a DDS viewer or load it in X-Plane.");
    println!();
    println!("=== Test complete ===");

    Ok(())
}

/// Start night exclusion monitor that updates the filesystem's night flag
/// based on sun pitch from the dataref tracker.
fn start_night_exclusion_monitor(
    night_flag: Arc<std::sync::atomic::AtomicBool>,
    tracker: Arc<dyn autoortho_lib::xplane::FlightDataTracker>,
    night_threshold: f32,
    day_threshold: f32,
) {
    use autoortho_lib::time_exclusion::TimeExclusion;

    info!(
        "Night exclusion enabled (night <= {}°, day >= {}°)",
        night_threshold, day_threshold
    );

    tokio::spawn(async move {
        let te = TimeExclusion::new(night_threshold, day_threshold);
        loop {
            let data = tracker.get_flight_data();
            if data.data_valid {
                let is_night = te.is_night(data.sun_pitch);
                night_flag.store(is_night, std::sync::atomic::Ordering::Relaxed);
            }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    });
}

/// Run with FUSE mount — serves DDS tiles at the mount point.
async fn run_with_mount(mountpoint: &str) -> Result<(), Box<dyn Error>> {
    #[cfg(feature = "fuse")]
    use std::path::Path;

    info!(
        "AutoOrtho Rust v{} starting with FUSE mount",
        env!("CARGO_PKG_VERSION")
    );

    let config = AutoOrthoConfig::default();
    let context = AppContext::init(config).await?;

    let config_snapshot: ConfigSnapshot = (&*context.config.read()).into();

    let dynamic_zoom = DynamicZoom::new(
        config_snapshot.tile.zoom_rules.clone(),
        &config_snapshot.tile.provider,
    );
    if config_snapshot.tile.enable_dynamic_zoom {
        info!(
            "Dynamic zoom enabled with {} rules",
            dynamic_zoom.zoom_rules().len()
        );
    }

    info!(
        "Custom map: {} cells defined",
        context.custom_map.get_cells().len()
    );

    let chunk_cache_entries = config_snapshot.chunk_memory_cache_entries();
    let dds_cache_entries = config_snapshot.dds_memory_cache_entries();
    info!(
        "Memory cache: {} chunk entries, {} DDS tile entries",
        chunk_cache_entries, dds_cache_entries
    );

    let provider_name = config_snapshot.tile.provider.clone();
    info!("Provider: {} ({})", provider_name, provider_name);

    // Start web server
    let stats = context.stats.clone();
    let tracker = context.tracker.clone();
    let web_config = context.config.clone();

    // Shutdown channel for graceful termination of background tasks
    let (shutdown_tx, _) = broadcast::channel(1);

    // Web UI shutdown: the sender MUST stay alive for the process lifetime —
    // dropping it closes the watch channel and axum's graceful shutdown
    // tears the server down immediately (web UI dead on arrival).
    let (_web_shutdown_tx, web_shutdown_rx) = tokio::sync::watch::channel(false);
    let addr = autoortho_lib::webui::start_server_with_shutdown(
        autoortho_lib::webui::WEB_UI_PORT,
        stats.clone(),
        tracker.clone(),
        web_config.clone(),
        web_shutdown_rx,
    )
    .await
    .map_err(|e| format!("Web server error: {}", e))?;
    info!("Web UI at http://{}", addr);

    // Background tile healer: re-generates disk-cached tiles that contain
    // fallback-color chunks from failed fetches (dark-green patches).
    autoortho_lib::tiles::healer::spawn_healer(
        context.fs.resolution_arc(),
        shutdown_tx.subscribe(),
        autoortho_lib::tiles::healer::INITIAL_DELAY,
        autoortho_lib::tiles::healer::PASS_INTERVAL,
    );

    // Live X-Plane telemetry: feed the dataref tracker from X-Plane's UDP
    // datarefs so night exclusion, position-aware prefetch and dynamic zoom
    // work in headless mount mode too (GUI mode starts this via Start services).
    let (xplane_host, xplane_port) = {
        let cfg = context.config.read();
        (cfg.network.xplane_host.clone(), cfg.network.xplane_port)
    };
    match format!("{}:{}", xplane_host, xplane_port).parse::<std::net::SocketAddr>() {
        Ok(xplane_addr) => {
            autoortho_lib::xplane::udp_loop::spawn_tracker(
                context.tracker.clone(),
                xplane_addr,
                shutdown_tx.subscribe(),
            );
            info!("X-Plane telemetry tracking {}", xplane_addr);
        }
        Err(e) => warn!(
            "Invalid X-Plane address {}:{}: {}",
            xplane_host, xplane_port, e
        ),
    }

    // Night exclusion: poll sun_pitch from the dataref tracker and update the
    // filesystem's night exclusion flag accordingly.
    let fs = context.fs.clone();
    if config_snapshot.night.enable_night_exclusion {
        let night_flag = fs.night_exclusion_flag();
        let tracker_for_night = tracker.clone();
        start_night_exclusion_monitor(
            night_flag,
            tracker_for_night,
            config_snapshot.night.night_threshold,
            config_snapshot.night.day_threshold,
        );
    } else {
        info!("Night exclusion disabled");
    }

    // SimBrief route prefetch: if user_id is configured, fetch flight plan and start prefetch
    let simbrief_user_id = config_snapshot.flight.simbrief_user_id.clone();
    if !simbrief_user_id.is_empty() {
        let config = context.config.clone();
        let fetcher = context.fetcher.clone();
        let tracker = context.tracker.clone();
        let shutdown_rx = shutdown_tx.subscribe();
        tokio::spawn(async move {
            let engine = RoutePrefetchEngine::new(simbrief_user_id, config, fetcher, tracker);
            if let Err(e) = engine.run(shutdown_rx).await {
                warn!("SimBrief prefetch error: {}", e);
            }
        });
    }

    // Create mount point if it doesn't exist (also clears a leftover
    // mount point junction from a previous run).
    let mount_path = Path::new(mountpoint);
    autoortho_lib::fuse::platform::prepare_mount_dir(mount_path)?;

    info!("Mounting FUSE at: {}", mountpoint);
    info!("Press Ctrl+C to unmount and shut down.");
    info!(
        "Or stat {}/.poison to trigger graceful shutdown.",
        mountpoint
    );

    // Listen for Ctrl+C to trigger graceful shutdown
    let shutdown_tx_clone = shutdown_tx.clone();
    tokio::spawn(async move {
        match tokio::signal::ctrl_c().await {
            Ok(()) => {
                info!("Ctrl+C received, initiating shutdown...");
                let _ = shutdown_tx_clone.send(());
            }
            Err(e) => {
                warn!("Failed to listen for Ctrl+C: {}", e);
            }
        }
    });

    // Mount blocks until unmounted
    let runtime_handle = tokio::runtime::Handle::current();
    let fs_clone = fs.clone();
    let mount_path = mount_path.to_path_buf();

    // Run FUSE mount in a blocking thread (it blocks until unmounted)
    tokio::task::spawn_blocking::<_, Result<(), String>>(move || {
        #[cfg(not(windows))]
        use autoortho_lib::fuse::mount::mount as generic_mount;
        #[cfg(windows)]
        use autoortho_lib::fuse::mount_win::mount;
        #[cfg(not(windows))]
        let result = generic_mount(fs_clone, &mount_path, runtime_handle);
        #[cfg(windows)]
        let result = mount(
            fs_clone,
            &mount_path,
            runtime_handle,
            Arc::new(context.clone()),
        );

        result.map_err(|e| e.to_string())
    })
    .await?
    .map_err(|e| format!("FUSE mount error: {}", e))?;

    info!("FUSE unmounted. Shutting down.");
    Ok(())
}

/// Pre-flight materialization: fill a pack's `textures/` with real DDS for
/// a flight area so X-Plane reads real files with no mount running.
async fn run_prepare(
    pack: &Path,
    lat: f64,
    lon: f64,
    radius_km: f64,
    provider: &str,
) -> Result<(), Box<dyn Error>> {
    use autoortho_lib::scenery::materialize::{
        LatLonBox, PackTile, pack_tiles, prepare_region, production_source, validate_dds,
    };

    if radius_km <= 0.0 {
        return Err("radius_km must be positive".into());
    }
    let tiles: Vec<PackTile> = pack_tiles(pack)?;
    if tiles.is_empty() {
        return Err(format!(
            "no terrain/*.ter tiles found in {} — is this an installed AutoOrtho pack?",
            pack.display()
        )
        .into());
    }

    // Bounding box around (lat, lon) with the requested radius.
    let dlat = radius_km / 111.32;
    let dlon = radius_km / (111.32 * lat.to_radians().cos().max(0.01));
    let bbox: LatLonBox = (lat - dlat, lon - dlon, lat + dlat, lon + dlon);

    let selected = tiles
        .iter()
        .filter(|t| {
            use autoortho_lib::scenery::materialize::tile_overlaps_box;
            tile_overlaps_box(t, &bbox)
        })
        .count();
    println!(
        "Preparing {} of {} pack tiles within {} km of ({:.4}, {:.4}) via provider {provider}...",
        selected,
        tiles.len(),
        radius_km,
        lat,
        lon
    );
    if selected == 0 {
        println!("No pack tiles overlap the area — nothing to do.");
        return Ok(());
    }

    let source = production_source(provider)?;
    let started = std::time::Instant::now();
    let mut last_report = 0usize;
    let summary = prepare_region(&source, pack, &tiles, &bbox, |tick| {
        if tick.done % 25 == 0 || tick.done == tick.total {
            println!("  {}/{} tiles done", tick.done, tick.total);
            last_report = tick.done;
        }
        let _ = last_report;
    })
    .await;

    println!(
        "Done in {:.0?}: {} materialized, {} skipped (already present), {} failed (of {} total)",
        started.elapsed(),
        summary.materialized,
        summary.skipped_existing,
        summary.failed.len(),
        summary.total
    );
    for (tile, err) in summary.failed.iter().take(5) {
        println!(
            "  FAILED {}_{}_BI{}: {}",
            tile.row, tile.col, tile.zoom, err
        );
    }
    if summary.failed.len() > 5 {
        println!("  ... and {} more failures", summary.failed.len() - 5);
    }

    // Self-check: validate the first materialized DDS header.
    use autoortho_lib::scenery::materialize::{materialize_path, tile_overlaps_box};
    let first_materialized = if summary.failed.is_empty() {
        tiles.iter().find(|t| {
            tile_overlaps_box(t, &bbox)
                && materialize_path(pack, t.row, t.col, "BI", t.zoom)
                    .map(|p| p.exists())
                    .unwrap_or(false)
        })
    } else {
        None
    };
    if let Some(t) = first_materialized {
        let p = autoortho_lib::scenery::materialize::materialize_path(
            pack, t.row, t.col, "BI", t.zoom,
        )?;
        let bytes = std::fs::read(&p)?;
        match validate_dds(&bytes) {
            Ok(info) => println!(
                "Self-check OK: {} ({}x{}, {} bytes)",
                p.display(),
                info.width,
                info.height,
                bytes.len()
            ),
            Err(e) => return Err(format!("self-check FAILED for {}: {e}", p.display()).into()),
        }
    }
    if !summary.failed.is_empty() {
        return Err(format!("{} tiles failed to materialize", summary.failed.len()).into());
    }
    println!("Pack ready — launch X-Plane without mounting AutoOrtho.");
    Ok(())
}
