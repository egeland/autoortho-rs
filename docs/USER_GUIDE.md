# User Guide

This guide covers how to use AutoOrtho after installation. For installation instructions, see [INSTALLATION.md](INSTALLATION.md).

## Getting Started

### First-Time Setup

1. **Launch AutoOrtho:**
   ```bash
   ./autoortho --gui
   ```

2. **Setup Wizard** will appear if no configuration exists:
   - Browse to your X-Plane folder
   - Select a tile provider (default: ArcGIS)
   - Configure zoom range (default: 10-18)
   - Click "Save & Continue"

3. **Install the gate plugin** (one time):
   AutoOrtho serves imagery as real DDS files; an X-Plane plugin holds
   flight load until the tiles around your aircraft are ready. Copy the
   plugin for your platform into X-Plane (see
   [Installation](INSTALLATION.md#x-plane-gate-plugin)). Without it X-Plane
   still works — it just may load before imagery is on disk.

4. **Install a scenery region:**
   - Open the **Scenery** screen and click **Refresh**
   - Find the region covering your departure area (e.g. `z_na_08` for the
     western US) and click **Download**
   - Unsure which region? Set your SimBrief User ID (Settings), fetch your
     flight plan, then click **Suggest for route** on the Scenery screen —
     it maps your departure airport to the exact package and offers a
     one-click download.
   - AutoOrtho extracts the pack and links it into X-Plane's
     `Custom Scenery` automatically. The pack entry is appended at the
     **end** of `scenery_packs.ini` — leave it there. X-Plane renders
     scenery in list order (first = on top); ortho above airport packs
     would hide airports.
   - **Required for catalog packs** (e.g. `z_ao_aus_pac`): click **Cover pack**
     before your first X-Plane launch. Catalog zips are streaming skeletons —
     valid terrain descriptors whose textures are not bundled — so without
     placeholder coverage every texture reference is missing and X-Plane
     renders void/magenta terrain. The cover pass takes 10-20 minutes on
     large packs, and the first load afterwards can take several minutes on
     big regions; X-Plane may look hung (it is working).
   - Packs that ship real imagery (e.g. `z_na_08`) don't need the cover
     pack; real imagery streams in over time.

5. **Before a flight:**
   - On the **Dashboard**, click **Start Services** (flight tracker + web UI)
   - Toggle **Streamer** on. The streamer answers the gate plugin and
     materializes real imagery around the aircraft as you fly.
   - Optional: enter your SimBrief user ID in Settings, then click
     **Prefetch Route** to pre-build tiles along your filed route
     (a cost-estimate dialog shows the real tile count/GB/ETA first;
     tiles are materialized into your scenery packs, so the streamer
     and X-Plane use them without re-downloading).
   - Starting from a specific airport without a route? On the Dashboard's
     **Flight readiness** section, enter the ICAO code (e.g. `YSSY`) and
     click **Prefetch airport area** to pre-build imagery around it
     (offline code lookup, ~5 km default radius configurable in
     `airport_prefetch_radius_km`; same cost-estimate dialog first).

6. **Fly.** Load a flight in X-Plane. If the gate plugin is installed and
   the streamer is running, X-Plane waits until the ground around the
   aircraft is ready, then loads with satellite imagery. If anything is
   missing, X-Plane proceeds immediately (fail-safe) — you may see
   placeholder or missing textures until tiles arrive.

## User Interface

### Dashboard Screen

The main screen showing:
- **Connection Status**: Shows X-Plane connection state
- **Flight Info**: Current position, altitude, speed
- **Tile Progress**: Download progress and statistics
- **Streaming**: Streamer Start/Stop toggle with live
  "tiles filled / ready / position" detail and provider failover state
- **Flight readiness**: checklist (packs / plugin / services / streamer /
  gate-ready / position) + "Prepare for flight" button
- **Health**: X-Plane / provider / gate status lines + "Run health check"
  (same checks as `autoortho doctor`)
- **Route Prefetch**: Cost-estimate confirm dialog, then progress
- **Web UI Link**: Quick access to web dashboard

### Settings Screen

Access via the gear icon or menu.

**X-Plane Settings:**
- X-Plane folder path
- UDP host and port
- SimBrief integration

**Scenery Settings:**
- Tile provider selection
- Zoom range (min/max)
- Cache directory
- Disk cache size

**Display Settings:**
- Night exclusion toggle
- Night threshold slider
- Season selection
- Season saturation sliders

**Fallback Settings:**
- Fallback level (Cache/Downserve/Network/Solid)
- Max zoom gap slider
- Cache fallback toggle

**Advanced Settings:**
- DDS memory cache size
- Chunk memory cache size
- Log level

### Developer Screen

For testing and diagnostics:
- Tile fetch tester (enter lat/lon/zoom)
- Fallback system tester
- Provider presets
- Cache management

### Web UI

Access at http://localhost:5847 (or configured port):

- **Flight Map** (`/map`): Live flight tracking on OpenStreetMap
- **Cache Viewer** (`/cache`): Browse downloaded tiles
- **Custom Map** (`/custommap`): Override providers per tile
- **Stats** (`/stats`): Performance metrics

## Common Tasks

### Changing Tile Provider

1. Go to Settings > Scenery
2. Select provider from dropdown
3. Settings save automatically
4. New tiles will use the new provider

### Adjusting Zoom Range

Lower zoom = less detail, faster loading
Higher zoom = more detail, more data

1. Settings > Scenery
2. Adjust min/max zoom sliders
3. Existing cache is preserved
4. New tiles will use new zoom range

### Enabling Night Mode

1. Settings > Display
2. Toggle "Night Exclusion" ON
3. Adjust "Night Threshold" if needed
   - Lower values = darker before switching
   - Default: -4.0 degrees

### Using Seasonal Adjustments

1. Settings > Display
2. Select season from dropdown
3. Adjust saturation per season (optional)
4. New tiles will have seasonal colors

### Prefetching a Route

1. Settings > Flight: enter your SimBrief User ID
2. Go to Dashboard
3. Click "Prefetch Route"
4. Review the cost estimate (tiles / GB / ETA), click Confirm
5. Tiles materialize in the background into your installed scenery
   packs — X-Plane and the streamer read them directly, no re-downloads

> Prefetching is optional when streaming: the streamer already follows
> your SimBrief route and materializes tiles ahead of the aircraft.
> Prefetch is most useful for pre-flight builds or slow connections.

### Clearing Cache

**Via GUI:**
1. Settings > Cache
2. Click "Clear DDS Cache" and confirm the dialog

**Via Web UI:**
1. Navigate to /cache
2. Use clear buttons

### Custom Map Overrides

Override the tile provider for specific regions:

1. Open Web UI at http://localhost:5847/custommap
2. Navigate to the area you want to override
3. Select a different provider
4. Save changes

## Advanced Features

### Dynamic Zoom

Automatically adjusts zoom based on altitude:
- Low altitude → Higher zoom (more detail)
- High altitude → Lower zoom (wider area)

Enable in Settings > Scenery > Dynamic Zoom

### Fallback System

Configure behavior for missing tiles:

| Level | Behavior |
|-------|----------|
| Cache | Use lower-zoom cached tiles |
| Downserve | Scale from cached lower-res tiles |
| Network | Download on-demand |
| Solid | Show solid color |

### Prefetch Routes

Pre-download tiles for SimBrief flight plans:

1. Enter SimBrief User ID in Settings
2. Click "Prefetch Route" on the Dashboard
3. Confirm the cost estimate
4. Tiles download in the background into the shared disk cache (the
   streamer reuses them)

## Tips and Best Practices

### Performance

- **Start with lower zoom** (10-14) for faster initial loading
- **Use SSD** for cache storage
- **Close other bandwidth-heavy apps** during initial prefetch

### Storage

- **Monitor cache size** in Settings > Scenery
- **Use disk cache size limit** to prevent unbounded growth
- **Clear cache periodically** to free space

### Network

- **Stable connection required** for live tile fetching
- **Pre-fetch routes** before flights
- **Regional providers** may be faster (e.g., NAIP for US)

### X-Plane

- **Leave AutoOrtho packs at the end** of `scenery_packs.ini` (AutoOrtho
  manages this automatically). Ortho above airport packs hides airports —
  this is X-Plane's rendering order, not configurable.
- **Reload scenery** after changing providers
- **Graphics settings** affect texture quality

## Troubleshooting

### X-Plane Not Connecting

**Symptom:** Dashboard shows "X-Plane not connected"

**Solutions:**
1. **Ensure X-Plane is running an active flight** — The RREF UDP protocol only works when a flight is loaded (not at the main menu, aircraft selection, or "Reading new scenery files" screen). Start a flight first.
2. **Check UDP port matches** (default: 49000) — Verify `xplane_port` in Settings matches X-Plane's UDP port.
3. **Verify firewall allows UDP** — On Windows, allow `autoortho.exe` through Windows Defender Firewall for both Private and Public networks. On macOS/Linux, ensure UDP port 49000 is not blocked.
4. **Restart AutoOrtho after X-Plane starts** — If AutoOrtho started before X-Plane, click "Restart" in the Dashboard or restart the app.
5. **Check `xplane_host` config** — If X-Plane is on a different machine, set `xplane_host` to that machine's IP (not `127.0.0.1`).
6. **Enable debug logging** — Run with `RUST_LOG=debug` to see connection attempts and timeout messages in the logs.

### No Imagery Showing

**Symptom:** Terrain without satellite overlay

**Solutions:**
1. Verify AutoOrtho is running and the **Streamer** is toggled on (Dashboard)
2. Verify a scenery region is installed (Scenery screen)
3. Verify the gate plugin is installed in `X-Plane/Resources/plugins`
   (X-Plane's Log.txt shows gate plugin lines when it loads)
4. Check X-Plane scenery settings — the `z_ao_*` pack must be present and
   near the **end** of the list
5. Try different tile provider
6. Enable debug logging for errors

### Slow Tile Loading

**Symptom:** Blurry textures, tiles loading slowly

**Solutions:**
1. Check internet connection
2. Lower zoom range
3. Use nearby provider (NAIP for US)
4. Increase memory cache size
5. Clear cache if corrupted

### Memory Issues

**Symptom:** High RAM usage, crashes

**Solutions:**
1. Reduce memory cache settings
2. Lower zoom range
3. Close other memory-heavy apps

### Permission Denied (macOS/Linux/Windows)

**Symptom:** "Permission denied" errors

**Solutions:**
1. Check write permissions on the tile cache and scenery data directories
2. On Windows: check permissions on X-Plane's `Custom Scenery` folder (installed packs are junctioned there)
3. Run as standard user (not root)

## Keyboard Shortcuts

| Key | Action |
|-----|--------|
| `Ctrl+,` | Open Settings |
| `Ctrl+R` | Reload Config |
| `Ctrl+Q` | Quit |

## Command-Line Options

```bash
./autoortho [COMMAND]

Commands:
  (none)            Launch the desktop UI (default)
  gui               Launch the desktop UI
  run               Run the app (desktop UI; same as the default)
  doctor            Run preflight diagnostics: X-Plane path, gate plugin,
                    scenery packs, scenery_packs.ini order, disk space,
                    DDS cache health, streamer gate ping. Exit code 1 if
                    any check FAILs. Same checks as the Developer screen's
                    "Run Doctor" button.
  prepare           Pre-flight: materialize real DDS tiles into an installed
                    pack so X-Plane loads real scenery from files on disk
                    (--pack <ROOT> --lat <DEG> --lon <DEG> [--radius_km 5]
                     [--provider ARC] [--placeholder-fill] [--cover-pack])
                    or --airport <ICAO> (e.g. YSSY) instead of --lat/--lon;
                    the code resolves via a bundled offline table
  scenery-install   Download + install a scenery region (or selected packages)
                    and link it into X-Plane for the real-files backend
                    (--region na [--package z_na_08.zip]... --xplane <PATH>)
  stream            Stream real DDS while X-Plane flies: answers the gate
                    plugin's readiness queries and materializes around the
                    aircraft position (replaces the old streamer.exe daemon)
                    [--pack <ROOT>]... [--xplane 127.0.0.1:49000]
                    [--gate-bind 127.0.0.1:4390] [--provider ARC]
                    [--lat <DEG> --lon <DEG>] [--ahead-km 3] [--ready-km 1]
                    With no --pack, every installed z_ao_* region is used.
  test-tile         Fetch a sample tile from a provider (diagnostics)
  reset-window      Reset the saved window position to centered
```

## Getting Help

- **Preflight check**: run `autoortho doctor` (or Developer > Run Doctor in
  the GUI) for a one-shot health report before flying
- **Issues**: https://github.com/egeland/autoortho-rs/issues
- **Discussions**: https://github.com/egeland/autoortho-rs/discussions
- **Logs**: Check console output or `~/.cache/autoortho/logs/`
