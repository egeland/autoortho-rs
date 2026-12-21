// SPDX-License-Identifier: Apache-2.0 OR GPL-3.0
// Copyright (c) 2026 the AutoOrtho contributors

//! Scenery pack discovery, download, and management.
//!
//! AutoOrtho scenery packs are distributed via GitHub releases from
//! the autoortho-scenery repository. Each pack contains pre-built DSF
//! files that define tile coverage — AutoOrtho materializes the actual
//! DDS textures as real files into installed scenery packs
//! (see docs/adr/plugin-real-files-backend.md).

pub mod discovery;
pub mod download;
pub mod extract;
pub mod installer;
pub mod materialize;
pub mod orchestrator;
pub mod packs_ini;
pub mod paths;
pub mod simheaven;
