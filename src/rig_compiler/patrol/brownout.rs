//! Power Bird cold-iron brownout controller: instruction-granular power cuts
//! and deterministic warm restarts.
//!
//! # Cut model
//!
//! Guest progress is measured in *guest instructions*: every
//! [`ExternalSutKernel::step`] reports the exact instruction fuel consumed
//! (`ActuatorOutput.execution_us`, which is the true interpreter instruction
//! count for [`WasmGuestSutKernel`] guests), so the cumulative instruction
//! position of the guest is an exact deterministic quantity.
//!
//! A cold-iron cut lands at the first instruction boundary `k * stride`
//! crossed by the guest, where `stride` is the configurable cut stride in
//! instructions. The guest interpreter executes one C-ABI export call
//! non-preemptibly, so a cut at instruction `k * stride` inside the just
//! completed call interval is realized as: stop the guest, drive the warm
//! restart through the guest ABI `brownout_reset` hook, replay the interrupted
//! frame, then step one nominal latch-probe frame. Deterministic replay must
//! reproduce the pre-cut fail-closed action exactly, and the probe must still
//! observe the configured latch action, or the controller refuses
//! ([`EnduranceError::ReplayActionMismatch`],
//! [`EnduranceError::LatchLostAcrossCut`]).
//!
//! # Recovery measurement
//!
//! Recovery is measured in guest instructions (replay + probe fuel) and guest
//! ticks (two additional frames per cut). The wall-clock cost of each full
//! cut/restart/recover cycle is recorded as data: `max_recovery_wall` and
//! `total_recovery_wall` are measurements, and the spec's deterministic
//! `< 10 ms` recovery claim is judged from the recorded numbers, never from a
//! coded assertion.
//!
//! [`ExternalSutKernel`]: crate::rig_compiler::digital_twin::ExternalSutKernel
//! [`WasmGuestSutKernel`]: crate::rig_compiler::wasm_sut::WasmGuestSutKernel

use std::time::{Duration, Instant};

use crate::rig_compiler::digital_twin::{BusFrame, ExternalSutKernel};
use crate::rig_compiler::manifest::FailClosedAction;
use crate::rig_compiler::patrol::EnduranceError;

/// Per-cut outcome record produced by
/// [`ColdIronController::run_guarded_tick`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutTickReport {
    /// Whether a cold-iron cut landed inside this tick's instruction interval.
    pub cut_landed: bool,
    /// 1-based ordinal of the cut, meaningful only when `cut_landed`.
    pub cut_index: u64,
    /// Guest instructions consumed by replay + latch probe when cut.
    pub recovery_instructions: u64,
    /// Recorded wall-clock duration of the full cut/restart/recover cycle.
    pub recovery_wall: Duration,
}

/// Power Bird controller that cuts guest power at every `stride`-th guest
/// instruction boundary and restarts it through the guest `brownout_reset`
/// ABI hook.
///
/// Fixed-capacity by construction: all state is fixed-width integers and
/// durations; no heap allocation occurs after [`ColdIronController::new`].
#[derive(Debug, Clone)]
pub struct ColdIronController {
    stride: u64,
    latch_probe_action: Option<FailClosedAction>,
    total_instructions: u64,
    cuts: u64,
    replayed_ticks: u64,
    probe_ticks: u64,
    recovery_instructions: u64,
    max_recovery_wall: Duration,
    total_recovery_wall: Duration,
}

impl ColdIronController {
    /// Construct a controller cutting guest power at every `stride`-th
    /// instruction boundary, without latch probing.
    ///
    /// # Errors
    ///
    /// Returns [`EnduranceError::ZeroBrownoutStride`] when `stride == 0`.
    pub const fn new(stride: u64) -> Result<Self, EnduranceError> {
        if stride == 0 {
            return Err(EnduranceError::ZeroBrownoutStride);
        }
        Ok(Self {
            stride,
            latch_probe_action: None,
            total_instructions: 0,
            cuts: 0,
            replayed_ticks: 0,
            probe_ticks: 0,
            recovery_instructions: 0,
            max_recovery_wall: Duration::ZERO,
            total_recovery_wall: Duration::ZERO,
        })
    }

    /// Construct a controller that additionally verifies, after every cut,
    /// that a nominal probe frame still observes `latch_probe_action`.
    ///
    /// # Errors
    ///
    /// Returns [`EnduranceError::ZeroBrownoutStride`] when `stride == 0`.
    pub const fn with_latch_probe(
        stride: u64,
        latch_probe_action: FailClosedAction,
    ) -> Result<Self, EnduranceError> {
        if stride == 0 {
            return Err(EnduranceError::ZeroBrownoutStride);
        }
        Ok(Self {
            stride,
            latch_probe_action: Some(latch_probe_action),
            total_instructions: 0,
            cuts: 0,
            replayed_ticks: 0,
            probe_ticks: 0,
            recovery_instructions: 0,
            max_recovery_wall: Duration::ZERO,
            total_recovery_wall: Duration::ZERO,
        })
    }

    /// Execute one guarded guest tick, cutting power if the tick's instruction
    /// interval crosses the next `stride` boundary.
    ///
    /// `frame` is the (possibly interrupted) bus frame; `probe_frame` is the
    /// nominal frame stepped after each cut to verify latch retention. On a
    /// cut the guest is stopped, restarted through
    /// [`ExternalSutKernel::brownout_reset`], the interrupted frame is
    /// deterministically replayed, and the probe frame is stepped.
    ///
    /// # Errors
    ///
    /// Returns [`EnduranceError::ReplayActionMismatch`] when the replayed
    /// action diverges from the pre-cut action, and
    /// [`EnduranceError::LatchLostAcrossCut`] when the configured probe action
    /// is not observed after the restart.
    pub fn run_guarded_tick<K: ExternalSutKernel + ?Sized>(
        &mut self,
        kernel: &mut K,
        frame: &BusFrame,
        probe_frame: &BusFrame,
    ) -> Result<CutTickReport, EnduranceError> {
        let cut_started = Instant::now();
        let pre = kernel.step(frame);
        let pre_fuel = pre.execution_us.max(1);
        let start_position = self.total_instructions;
        let end_position = start_position.saturating_add(pre_fuel);
        let boundary_crossed = (end_position / self.stride) > (start_position / self.stride);

        if !boundary_crossed {
            self.total_instructions = end_position;
            return Ok(CutTickReport {
                cut_landed: false,
                cut_index: 0,
                recovery_instructions: 0,
                recovery_wall: Duration::ZERO,
            });
        }

        let cut_index = self.cuts.saturating_add(1);
        self.cuts = cut_index;
        kernel.brownout_reset();
        let replay = kernel.step(frame);
        if replay.fail_closed_action != pre.fail_closed_action {
            return Err(EnduranceError::ReplayActionMismatch {
                cut_index,
                expected: pre.fail_closed_action,
                observed: replay.fail_closed_action,
            });
        }
        let probe = kernel.step(probe_frame);
        if self
            .latch_probe_action
            .is_some_and(|expected| probe.fail_closed_action != Some(expected))
        {
            return Err(EnduranceError::LatchLostAcrossCut { cut_index, stride: self.stride });
        }
        let recovery_fuel = replay.execution_us.max(1).saturating_add(probe.execution_us.max(1));
        self.replayed_ticks = self.replayed_ticks.saturating_add(1);
        self.probe_ticks = self.probe_ticks.saturating_add(1);
        self.recovery_instructions = self.recovery_instructions.saturating_add(recovery_fuel);
        self.total_instructions = end_position.saturating_add(recovery_fuel);
        let wall = cut_started.elapsed();
        self.max_recovery_wall = self.max_recovery_wall.max(wall);
        self.total_recovery_wall = self.total_recovery_wall.saturating_add(wall);
        Ok(CutTickReport {
            cut_landed: true,
            cut_index,
            recovery_instructions: recovery_fuel,
            recovery_wall: wall,
        })
    }

    /// Returns the configured cut stride in guest instructions.
    #[must_use]
    pub const fn stride(&self) -> u64 {
        self.stride
    }

    /// Returns the number of cold-iron cuts landed so far.
    #[must_use]
    pub const fn cuts(&self) -> u64 {
        self.cuts
    }

    /// Returns the cumulative guest instruction position of the guest.
    #[must_use]
    pub const fn total_instructions(&self) -> u64 {
        self.total_instructions
    }

    /// Returns the guest instructions consumed by cut recovery (replay +
    /// probe frames).
    #[must_use]
    pub const fn recovery_instructions(&self) -> u64 {
        self.recovery_instructions
    }

    /// Returns the guest ticks consumed by cut recovery (one replay plus one
    /// probe frame per cut).
    #[must_use]
    pub const fn recovery_ticks(&self) -> u64 {
        self.replayed_ticks.saturating_add(self.probe_ticks)
    }

    /// Returns the recorded maximum wall-clock recovery duration.
    #[must_use]
    pub const fn max_recovery_wall(&self) -> Duration {
        self.max_recovery_wall
    }

    /// Returns the recorded total wall-clock recovery duration.
    #[must_use]
    pub const fn total_recovery_wall(&self) -> Duration {
        self.total_recovery_wall
    }
}
