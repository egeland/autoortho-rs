# Installation Guide

This guide covers installation of AutoOrtho on macOS, Linux, and Windows.

## System Requirements

- **Operating System**: macOS 12+, Linux (Ubuntu 20.04+, Fedora 35+), Windows 10/11
- **X-Plane**: Version 11 or 12
- **Disk Space**: 2GB minimum for base installation, more for tile cache
- **RAM**: 4GB minimum, 8GB recommended
- **Network**: Broadband connection for tile downloading

## Install a Release Binary (recommended)

Download the archive for your platform from the GitHub Releases page:

<https://github.com/egeland/autoortho-rs/releases>

Unpack it and run `autoortho` (add `--gui` on platforms where the binary
defaults to CLI mode). No Rust toolchain needed.

### X-Plane Gate Plugin

The gate plugin holds X-Plane flight load until AutoOrtho has real imagery
on disk around your aircraft. Recent release archives ship it per platform
as `ao_gate-mac_x64.xpl` / `ao_gate-win_x64.xpl` / `ao_gate-linux_x64.xpl`
— copy the one for your OS into `X-Plane 12/Resources/plugins/<platform>/`.
The AutoOrtho GUI can do this for you: Dashboard → Gate plugin →
"Install plugin…".

Older releases (and source builds) need the plugin built once:

```bash
cargo build --release -p xplane-plugin
```

Then copy the output, renamed to `.xpl`, into your X-Plane installation:

| Platform | Plugin file | Destination |
|----------|-------------|-------------|
| Windows  | `target/release/ao_gate.dll` → rename `ao_gate.xpl` | `X-Plane 12/Resources/plugins/win_x64/` |
| macOS    | `target/release/libao_gate.dylib` → rename `ao_gate.xpl` | `X-Plane 12/Resources/plugins/mac_x64/` |
| Linux    | `target/release/libao_gate.so` → rename `ao_gate.xpl` | `X-Plane 12/Resources/plugins/linux_x64/` |

macOS note: X-Plane is x86_64-only (Rosetta on Apple Silicon) — build the
plugin with `--target x86_64-apple-darwin`.

Restart X-Plane afterwards. Without the plugin everything still works —
X-Plane just may load scenery before imagery is materialized (fail-safe:
no hanging). Legacy spike-era `ao_spike.xpl` deploys still work but should
be replaced.

## Build from Source

### Pre-requisites

AutoOrtho is built with Rust. Install the Rust toolchain:

```bash
# Install Rust (if not already installed)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# Verify installation
rustc --version
cargo --version
```

## macOS Installation

### 1. Build AutoOrtho

```bash
# Clone the repository
git clone https://github.com/egeland/autoortho-rs.git
cd autoortho-rs

# Build release version
cargo build --release

# The binary will be at target/release/autoortho
```

### 3. First Run

```bash
# Launch with GUI
./target/release/autoortho --gui

# Or configure via command line
./target/release/autoortho --xplane "/Applications/X-Plane 12"
```

### 4. X-Plane Configuration

1. Open AutoOrtho GUI
2. Browse to your X-Plane folder (e.g., `/Applications/X-Plane 12`)
3. Configure tile provider (default: ArcGIS)
4. Install a scenery region on the Scenery screen (Download)
5. Before flying: Start Services + toggle Streamer on the Dashboard

AutoOrtho no longer mounts a filesystem: DDS tiles are materialized as real
files into your scenery packs (pre-flight via `autoortho prepare`, en-route
via `autoortho stream` or the Dashboard streamer toggle) and the X-Plane
gate plugin holds flight load until ground imagery is ready. See
`docs/adr/plugin-real-files-backend.md`.

## Linux Installation

### 1. Build AutoOrtho

```bash
# Clone the repository
git clone https://github.com/egeland/autoortho-rs.git
cd autoortho-rs

# Install build dependencies (Ubuntu/Debian example)
sudo apt install build-essential pkg-config

# Build release version
cargo build --release

# The binary will be at target/release/autoortho
```

### 3. First Run

```bash
# Launch with GUI
./target/release/autoortho --gui

# Or configure via command line
./target/release/autoortho --xplane ~/X-Plane
```


## Windows Installation

### 1. Build AutoOrtho

```powershell
# Clone the repository
git clone https://github.com/egeland/autoortho-rs.git
cd autoortho-rs

# Build release version (use MSVC toolchain for best compatibility)
rustup default stable-msvc
cargo build --release

# The binary will be at target/release/autoortho.exe
```

### 3. First Run

```powershell
# Launch with GUI
.\target\release\autoortho.exe --gui

# Or configure via command line
.\target\release\autoortho.exe --xplane "C:\Program Files\xplane 12"
```

## Post-Installation

### Verify Installation

Run with verbose logging to verify everything works:

```bash
RUST_LOG=debug ./target/release/autoortho --gui
```

Look for these success messages:
- `Web UI server listening on http://...`
- `X-Plane tracker initialized`

### Configure AutoOrtho

1. **Tile Provider**: Choose from ArcGIS (default), Google Maps, Bing Maps, USGS, etc.
2. **Zoom Range**: Set min/max zoom levels (default: 10-18)
3. **Cache Location**: Configure where tiles are stored
4. **Night Exclusion**: Enable automatic night mode based on sun position

### X-Plane Settings

1. Scenery packs are linked automatically when you install a region in
   the AutoOrtho GUI (`autoortho scenery-install` on CLI). The pack entry
   is appended at the **end** of `scenery_packs.ini` — leave it there.
   X-Plane renders scenery in list order (first = on top); ortho above
   airport packs suppresses airports.

2. Configure X-Plane graphics settings:
   - Higher texture resolution = more detailed satellite imagery
   - AutoOrtho provides up to 4K textures

## Troubleshooting

### macOS: "Developer cannot be verified"

Right-click the binary and select "Open" to bypass Gatekeeper warnings.

### All Platforms: "Port already in use"

Another application is using the web UI port (default 5847). Either:
1. Stop the other application
2. Configure AutoOrtho to use a different port in settings

## Uninstallation

### macOS/Linux

```bash
# Stop any running instances
pkill autoortho

# Remove the binary
rm /path/to/autoortho

# Remove configuration (optional)
rm -rf ~/.config/autoortho
rm -rf ~/Library/Application\ Support/autoortho  # macOS only
```

### Windows

```powershell
# Stop any running instances
taskkill /F /IM autoortho.exe

# Remove the binary
del C:\path\to\autoortho.exe

# Remove configuration (optional)
rmdir /s %APPDATA%\autoortho
```

## Updating

**Release binary:** download the newer archive from GitHub Releases and
replace the binary.

**From source:**

```bash
# Pull latest changes
git pull

# Rebuild
cargo build --release
```

## Getting Help

- **Issues**: https://github.com/egeland/autoortho-rs/issues
- **Discussions**: https://github.com/egeland/autoortho-rs/discussions
