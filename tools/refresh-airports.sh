#!/usr/bin/env bash
# Refresh the bundled ICAO airport table (data/airports_icao.csv) from
# OurAirports (public domain). Run occasionally, review the diff, commit.
# The binary embeds the CSV via include_str! at compile time — it does NOT
# auto-refresh (see src/airports.rs).
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$REPO_ROOT/data/airports_icao.csv"
TMP="$(mktemp)"
trap 'rm -f "$TMP"' EXIT

echo "Downloading OurAirports airports.csv ..."
curl -sfL --max-time 300 "https://ourairports.com/data/airports.csv" -o "$TMP"

# Filter: keep rows with an ICAO code and valid coordinates -> icao,lat,lon
python3 - "$TMP" "$OUT" <<'EOF'
import csv, sys

src, dst = sys.argv[1], sys.argv[2]
n = 0
with open(src, newline="") as f, open(dst, "w", newline="") as out:
    out.write("icao,lat,lon\n")
    for row in csv.DictReader(f):
        icao = row["icao_code"].strip().upper()
        lat, lon = row["latitude_deg"].strip(), row["longitude_deg"].strip()
        try:
            lat_f, lon_f = float(lat), float(lon)
        except ValueError:
            continue
        # Skip upstream junk/sentinel rows (e.g. "North Pole Santa
        # Airport" XXXX,90,0 and NZSP,-90,-1 pole fakes).
        if icao == "XXXX" or abs(lat_f) >= 90.0:
            continue
        if icao and lat and lon:
            out.write(f"{icao},{lat},{lon}\n")
            n += 1
print(f"{n} airports written")
EOF

echo "Wrote $OUT"
echo "Review the diff (git/jj status) and commit if sane."