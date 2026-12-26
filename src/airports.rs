// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! Offline ICAO airport-code → lat/lon lookup (bead-ih9).
//!
//! Data: OurAirports airports.csv (public domain), filtered to the 10,808
//! entries carrying an ICAO code, bundled as `data/airports_icao.csv`
//! (`icao,lat,lon`). Offline by design: the code→coords resolution must not
//! need the network at input time.

/// Look up an airport by ICAO code (case-insensitive).
/// Returns (lat, lon) in degrees.
pub fn lookup(code: &str) -> Option<(f64, f64)> {
    let code = code.trim().to_ascii_uppercase();
    if code.is_empty() {
        return None;
    }
    for line in include_str!("../data/airports_icao.csv").lines().skip(1) {
        let mut parts = line.split(',');
        if let (Some(c), Some(lat), Some(lon)) = (parts.next(), parts.next(), parts.next())
            && c == code
            && let (Ok(lat), Ok(lon)) = (lat.parse::<f64>(), lon.parse::<f64>())
        {
            return Some((lat, lon));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::lookup;

    #[test]
    fn lookup_resolves_known_airports() {
        // Values from the bundled OurAirports snapshot — a resolver that
        // returns garbage coordinates would prefetch the wrong place on
        // disk, so pin exact known values.
        let (lat, lon) = lookup("YSSY").expect("YSSY must resolve");
        assert!((lat - -33.946098).abs() < 1e-6, "YSSY lat wrong: {lat}");
        assert!((lon - 151.177002).abs() < 1e-6, "YSSY lon wrong: {lon}");
        assert!(lookup("KLAX").is_some(), "KLAX must resolve");
        assert!(lookup("EGLL").is_some(), "EGLL must resolve");
    }

    #[test]
    fn lookup_is_case_insensitive_and_trims() {
        let upper = lookup("YSSY").expect("upper");
        let lower = lookup("yssy").expect("lower");
        assert_eq!(upper, lower);
        assert_eq!(upper, lookup(" YSSY ").expect("padded"));
    }

    #[test]
    fn lookup_rejects_unknown_and_empty() {
        assert!(lookup("NOTANAIRPORT").is_none());
        assert!(lookup("").is_none());
        assert!(lookup("   ").is_none());
    }
}
