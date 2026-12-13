//! PROTOTYPE (bead-ayx, phase 2) — live materialization proof:
//! real network imagery → production TileResolution → real DDS file in a
//! pack tree. Run:
//!   cargo run -p pack-materializer --bin materialize -- --lat -33.86 --lon 151.21 --zoom 16

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;

use autoortho_lib::config::RateLimitConfig;
use autoortho_lib::tiles::coords::TileCoord;
use autoortho_lib::tiles::fetcher::TileFetcher;
use autoortho_lib::tiles::provider::ProviderFactory;
use autoortho_lib::tiles::tile_cache::TileCache;
use autoortho_lib::tiles::tile_resolution::TileResolution;
use pack_materializer::{materialize_tile, validate_dds};

fn boxed(e: impl std::fmt::Display) -> Box<dyn Error> {
    e.to_string().into()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let mut lat = -33.86_f64; // Sydney Opera House default
    let mut lon = 151.21_f64;
    let mut zoom = 16u32;
    let mut provider = "arcgis".to_string();
    let mut pack = PathBuf::from("~/tmp/ao_pack");
    while let Some(a) = args.next() {
        match a.as_str() {
            "--lat" => lat = args.next().unwrap().parse()?,
            "--lon" => lon = args.next().unwrap().parse()?,
            "--zoom" => zoom = args.next().unwrap().parse()?,
            "--provider" => provider = args.next().unwrap(),
            "--pack" => pack = PathBuf::from(args.next().unwrap()),
            other => return Err(format!("unknown arg {other}").into()),
        }
    }

    let coord = TileCoord::from_latlng(lat, lon, zoom).map_err(boxed)?;
    println!(
        "tile: lat {lat} lon {lon} zoom {zoom} -> row {} col {}",
        coord.row, coord.col
    );

    let prov = ProviderFactory::create(&provider)
        .ok_or_else(|| format!("unknown provider: {provider}"))
        .map_err(boxed)?;
    let fetcher = Arc::new(TileFetcher::with_rate_limit(
        prov,
        &provider,
        RateLimitConfig::default().requests_per_second,
    ));
    let resolution = TileResolution::new(
        Arc::new(TileCache::new(64)),
        Arc::new(autoortho_lib::tiles::tile_generator::TileGenerator::new(
            fetcher, &provider,
        )),
    );

    let start = std::time::Instant::now();
    let path = materialize_tile(&resolution, &pack, coord.row, coord.col, "BI", zoom)
        .await
        .map_err(boxed)?;
    let bytes = std::fs::read(&path).map_err(boxed)?;
    let elapsed = start.elapsed();

    let info = validate_dds(&bytes).map_err(boxed)?;
    println!(
        "materialized: {} ({} bytes, {:.1?})",
        path.display(),
        bytes.len(),
        elapsed
    );
    println!(
        "dds valid: {}x{} fourCC={} linear_size={}",
        info.width, info.height, info.fourcc, info.linear_size
    );
    println!("OK (bead-ayx req 2: real imagery -> valid DDS at real pack path)");
    Ok(())
}
