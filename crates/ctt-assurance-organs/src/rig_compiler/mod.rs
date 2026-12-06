//! Pure assurance organ families included via `#[path]` from `src/rig_compiler`.

#[path = "../../../../src/rig_compiler/error.rs"]
pub mod error;

#[path = "../../../../src/rig_compiler/manifest.rs"]
pub mod manifest;

#[path = "../../../../src/rig_compiler/cartographer.rs"]
pub mod cartographer;

#[path = "../../../../src/rig_compiler/graphlaw.rs"]
pub mod graphlaw;

#[path = "../../../../src/rig_compiler/telemetry.rs"]
pub mod telemetry;

#[path = "../../../../src/rig_compiler/digital_twin.rs"]
pub mod digital_twin;

#[path = "../../../../src/rig_compiler/historian/mod.rs"]
pub mod historian;

pub mod voter;

#[path = "../../../../src/rig_compiler/copper_bird/mod.rs"]
pub mod copper_bird;
