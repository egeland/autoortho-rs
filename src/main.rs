// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use autoortho_lib::config::AutoOrthoConfig;
use autoortho_lib::tiles::fetcher::TileFetcher;
use autoortho_lib::tiles::provider::ProviderFactory;
use clap::{Parser, Subcommand};
use std::error::Error;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;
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
    /// Run preflight diagnostics: config, gate plugin, packs, disk, cache, gate
    Doctor,
    /// Launch the desktop UI
    Gui,
    /// Test tile generation for a provider
    TestTile {
        /// Tile provider name (default: ARC)
        provider: Option<String>,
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
        /// Center latitude of the flight area (degrees).
        /// Optional when --airport is given (code resolves to coordinates).
        #[arg(long)]
        lat: Option<f64>,
        /// Center longitude of the flight area (degrees).
        /// Optional when --airport is given (code resolves to coordinates).
        #[arg(long)]
        lon: Option<f64>,
        /// Departure airport ICAO code (e.g. YSSY); resolves to center
        /// coordinates via the bundled offline table (bead-ih9).
        #[arg(long)]
        airport: Option<String>,
        /// Radius of the flight area in kilometers
        #[arg(long, default_value_t = 5.0)]
        radius_km: f64,
        /// Tile provider name (e.g. ARC, BI, GOOGLE)
        #[arg(long, default_value = "ARC")]
        provider: String,
        /// Write 1024px solid-color placeholders for uncovered tiles instead
        /// of fetching (offline, instant; real fetches replace them later)
        #[arg(long, default_value_t = false)]
        placeholder_fill: bool,
        /// Hardlink one master placeholder to EVERY tile in the pack
        /// (whole-pack coverage, near-zero disk; real fetches replace links
        /// individually as the aircraft visits them)
        #[arg(long, default_value_t = false)]
        cover_pack: bool,
    },
    /// Download + install a scenery region (or selected packages) from the
    /// autoortho-scenery catalog, and link it into X-Plane for the
    /// real-files backend
    SceneryInstall {
        /// Region id (na, eur, sa, ...)
        #[arg(long, default_value = "na")]
        region: String,
        /// Specific package filenames to install (e.g. z_na_08.zip).
        /// Repeatable; omit to install the whole region.
        #[arg(long = "package")]
        packages: Vec<String>,
        /// X-Plane root directory (for Custom Scenery linking)
        #[arg(long)]
        xplane: PathBuf,
    },
    /// Stream real DDS around the aircraft while X-Plane flies: answers the
    /// gate plugin's readiness queries and materializes tiles in flight
    /// (replaces the old streamer.exe daemon).
    Stream {
        /// Pack root to materialize from (repeatable).
        /// Default: every installed z_ao_* region.
        #[arg(long = "pack")]
        packs: Vec<PathBuf>,
        /// X-Plane RREF dataref endpoint (default: [network] xplane_host:xplane_port)
        #[arg(long)]
        xplane: Option<SocketAddr>,
        /// Gate query server bind address (default: [streaming] gate_bind)
        #[arg(long)]
        gate_bind: Option<SocketAddr>,
        /// Tile provider name (default: [streaming] provider)
        #[arg(long)]
        provider: Option<String>,
        /// Primary area latitude, used until the first position arrives
        /// (default: [streaming] fallback_lat)
        #[arg(long)]
        lat: Option<f64>,
        /// Primary area longitude, used until the first position arrives
        /// (default: [streaming] fallback_lon)
        #[arg(long)]
        lon: Option<f64>,
        /// Candidates this far from the path ahead (km)
        /// (default: [streaming] ahead_km)
        #[arg(long)]
        ahead_km: Option<f64>,
        /// Readiness radius (km) (default: [streaming] ready_km)
        #[arg(long)]
        ready_km: Option<f64>,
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
        Commands::Doctor => {
            let report = autoortho_lib::doctor::run(&config);
            println!("{report}");
            if report.has_failures() {
                std::process::exit(1);
            }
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
        Commands::SceneryInstall {
            region,
            packages,
            xplane,
        } => {
            let rt = tokio::runtime::Runtime::new()?;
            return rt.block_on(run_scenery_install(&region, &packages, &xplane, &config));
        }
        Commands::Stream {
            packs,
            xplane,
            gate_bind,
            provider,
            lat,
            lon,
            ahead_km,
            ready_km,
        } => {
            let rt = tokio::runtime::Runtime::new()?;
            return rt.block_on(run_stream(
                packs, xplane, gate_bind, provider, lat, lon, ahead_km, ready_km, &config,
            ));
        }
        Commands::Prepare {
            pack,
            lat,
            lon,
            airport,
            radius_km,
            provider,
            placeholder_fill,
            cover_pack,
        } => {
            // bead-ih9: --airport resolves to center coords; explicit
            // --lat/--lon still work and take precedence.
            let (lat, lon) = match (lat, lon, airport) {
                (Some(lat), Some(lon), _) => (lat, lon),
                (None, None, Some(code)) => autoortho_lib::airports::lookup(&code)
                    .ok_or_else(|| format!("Unknown airport code: {code}"))?,
                _ => {
                    return Err("provide --lat and --lon, or --airport <ICAO>".into());
                }
            };
            let rt = tokio::runtime::Runtime::new()?;
            return rt.block_on(run_prepare(
                &pack,
                lat,
                lon,
                radius_km,
                &provider,
                placeholder_fill,
                cover_pack,
                autoortho_lib::app_context::AppContext::new_cache(&config),
            ));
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

    let provider = ProviderFactory::create_failover(provider_name).expect("Unknown tile provider");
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

/// Download + install scenery packages and link them into X-Plane for the
/// real-files backend (replaces the mount-era install flow).
async fn run_scenery_install(
    region: &str,
    packages: &[String],
    xplane: &Path,
    config: &AutoOrthoConfig,
) -> Result<(), Box<dyn Error>> {
    use autoortho_lib::scenery::orchestrator::{
        DownloadProgress, download_and_install_packages, link_region_into_xplane,
    };
    use autoortho_lib::scenery::paths::scenery_data_dir;

    let download_dir = std::path::Path::new(&config.cache_dir)
        .join("downloads")
        .to_string_lossy()
        .into_owned();
    let data_dir = scenery_data_dir(&config.cache_dir)
        .to_string_lossy()
        .into_owned();
    std::fs::create_dir_all(&download_dir)?;

    let progress = DownloadProgress::new();
    let progress_task = {
        let cancel = progress.cancel.clone();
        let bytes = progress.bytes_downloaded.clone();
        let current = progress.current_file.clone();
        tokio::spawn(async move {
            let mut last = 0u64;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                if cancel.is_cancelled() {
                    break;
                }
                let b = bytes.load(std::sync::atomic::Ordering::Relaxed);
                if b > last {
                    println!(
                        "  downloading {} ({} MB)",
                        current.lock(),
                        b / (1024 * 1024)
                    );
                    last = b;
                }
            }
        })
    };

    println!(
        "Installing region '{region}' ({} package filter) ...",
        if packages.is_empty() { "no" } else { "with" }
    );
    let msg = download_and_install_packages(region, packages, &download_dir, &data_dir, &progress)
        .await?;
    progress_task.abort();
    println!("{msg}");

    let data_scenery = scenery_data_dir(&config.cache_dir);
    let link_msg = link_region_into_xplane(region, &data_scenery, xplane)?;
    println!("{link_msg}");
    println!(
        "Installed packs are in {} — run 'autoortho prepare --pack <pack> --cover-pack' for total coverage.",
        data_scenery.join("scenery").display()
    );
    Ok(())
}

/// Stream service (bead-osh): the old streamer.exe daemon as a subcommand.
/// With no `--pack`, every installed z_ao_* region is used (the same
/// `<data>/scenery/z_ao_<id>` roots the installer extracts to).
#[allow(clippy::too_many_arguments)]
async fn run_stream(
    mut packs: Vec<PathBuf>,
    xplane: Option<SocketAddr>,
    gate_bind: Option<SocketAddr>,
    provider: Option<String>,
    lat: Option<f64>,
    lon: Option<f64>,
    ahead_km: Option<f64>,
    ready_km: Option<f64>,
    config: &AutoOrthoConfig,
) -> Result<(), Box<dyn Error>> {
    // CLI flags override the [streaming] config section; unset flags fall
    // back to config values (themselves defaulted).
    let stream = &config.streaming;
    let xplane = match xplane {
        Some(addr) => addr,
        None => format!(
            "{}:{}",
            config.network.xplane_host, config.network.xplane_port
        )
        .parse()
        .map_err(|e| format!("network xplane_host:xplane_port: {e}"))?,
    };
    let gate_bind = match gate_bind {
        Some(addr) => addr,
        None => stream
            .gate_bind
            .parse()
            .map_err(|e| format!("streaming.gate_bind \"{}\": {e}", stream.gate_bind))?,
    };
    let provider = provider.unwrap_or_else(|| config.tile.provider.clone());
    let fallback = match (lat, lon) {
        (Some(la), Some(lo)) => Some((la, lo)),
        (None, None) => stream.fallback_lat.zip(stream.fallback_lon),
        _ => return Err(
            "--lat and --lon must be given together (or set streaming.fallback_lat/fallback_lon)"
                .into(),
        ),
    };

    if packs.is_empty() {
        packs = autoortho_lib::streamer::installed_pack_roots(&config.cache_dir);
        if packs.is_empty() {
            let data_dir = autoortho_lib::scenery::paths::scenery_data_dir(&config.cache_dir);
            return Err(format!(
                "no installed packs under {} — install one first: \
                 autoortho scenery-install --region <id> --xplane <path>",
                data_dir.join("scenery").display()
            )
            .into());
        }
        println!("stream: using {} installed pack(s)", packs.len());
    }

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let svc = autoortho_lib::streamer::start_service(
        autoortho_lib::streamer::StreamConfig {
            packs,
            xplane,
            gate_bind,
            provider,
            fallback,
            ahead_km: ahead_km.unwrap_or(stream.ahead_km),
            ready_km: ready_km.unwrap_or(stream.ready_km),
            move_threshold_km: stream.move_threshold_km,
            ahead_lateral_km: stream.ahead_lateral_km,
            simbrief_user_id: config.flight.simbrief_user_id.clone(),
            // bead-ntj: persist streamer tiles to the shared disk cache.
            dds_cache: autoortho_lib::app_context::AppContext::new_cache(config),
            // bead-0x4: configurable fill rate from [streaming].tile_rate_per_second.
            tile_rate: Some(stream.tile_rate_per_second),
        },
        shutdown_rx,
        None, // CLI stream: no shared GUI/webui tracker to bridge into
    )
    .await?;
    println!("stream: running on {} — Ctrl+C to stop", svc.gate_addr);
    tokio::signal::ctrl_c().await.ok();
    println!("stream: shutting down");
    shutdown_tx.send(true).ok();
    svc.join().await;
    Ok(())
}

/// Pre-flight materialization: fill a pack's `textures/` with real DDS for
/// a flight area so X-Plane reads real files with no mount running.
#[allow(clippy::too_many_arguments)]
async fn run_prepare(
    pack: &Path,
    lat: f64,
    lon: f64,
    radius_km: f64,
    provider: &str,
    placeholder_fill: bool,
    cover_pack: bool,
    dds_cache: Option<std::sync::Arc<parking_lot::Mutex<autoortho_lib::pipeline::cache::DdsCache>>>,
) -> Result<(), Box<dyn Error>> {
    use autoortho_lib::scenery::materialize::{
        LatLonBox, PackTile, pack_tiles, prepare_region, production_source, validate_dds,
    };

    if radius_km <= 0.0 {
        return Err("radius_km must be positive".into());
    }

    if cover_pack {
        use autoortho_lib::scenery::materialize::cover_pack_from_ter_files;
        let started = std::time::Instant::now();
        let (linked, unparsed) = cover_pack_from_ter_files(pack)?;
        println!(
            "Linked {linked} placeholder tiles from .ter references ({unparsed} unparseable .ter files) in {:.1?} — real fetches replace links as the aircraft visits them.",
            started.elapsed()
        );
        println!("Pack loadable anywhere — launch X-Plane without mounting AutoOrtho.");
        return Ok(());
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

    if placeholder_fill {
        use autoortho_lib::scenery::materialize::write_placeholders;
        let started = std::time::Instant::now();
        let n = write_placeholders(pack, &tiles, &bbox)?;
        println!(
            "Wrote {n} placeholder DDS (1024px solid) in {:.1?} — real fetches replace them on later 'prepare' runs.",
            started.elapsed()
        );
        println!("Pack loadable — launch X-Plane without mounting AutoOrtho.");
        return Ok(());
    }

    let source = production_source(provider, dds_cache, None)?;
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
