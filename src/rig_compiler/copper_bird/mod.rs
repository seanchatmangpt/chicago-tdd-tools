//! Virtual Copper Bird: bus, harness, and C-ABI torturer.
//!
//! Spec Plane 3 §3, court `N11`: total wire codecs (`codec`), deterministic encoders, CRC/parity checks, and a
//! bounded bus controller (`bus`) that injects torn slices, CRC bit errors,
//! babbling-idiot floods, unaligned DMA descriptors, poisoned scratch buffers
//! pre-filled with stale prior `Admit` payloads, and mid-frame fuel exhaustion.
//! Every input yields a typed outcome; no path panics.

/// Bounded bus controller, scratch bank, and the `N11` torture battery.
pub mod bus;
/// Wire codecs for the seven emulated bus protocols.
pub mod codec;

pub use bus::{
    BusConfig, BusController, IngestOutcome, N11TortureReport, Rejection, ScratchBank,
    ScratchFault, TickReport, TortureProbeOutcome, POISON_SENTINEL, SCRATCH_SLOT_LEN,
};
pub use codec::{
    decode_dma, decode_frame, decode_tagged, encode_arinc429, encode_arinc653, encode_arinc664,
    encode_can_fd, encode_mil1553, encode_reactor_trip, encode_space_wire, inject_crc_bit_error,
    Arinc429Word, Arinc653Message, Arinc664Frame, BusFrameKind, CanFdFrame, DecodeFault,
    DmaDescriptor, FuelMeter, Mil1553Message, Mil1553Word, ReactorTripFrame, SpaceWirePacket,
    WireKind,
};
