//! Total wire codecs for the seven Copper Bird bus protocols.
//!
//! Every decoder is total: any byte slice yields a decoded [`BusFrameKind`] or a
//! typed [`DecodeFault`]; no input panics or loops unboundedly. Every encoder is
//! deterministic. Fuel is metered byte-by-byte; when fuel and bounds both fail,
//! fuel exhaustion is reported first (fail-closed precedence, documented below).

use crate::rig_compiler::error::RigError;

/// Tag identifying one of the seven emulated bus protocols.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WireKind {
    /// ARINC 429 32-bit word bus.
    Arinc429,
    /// ARINC 653 partition message bus.
    Arinc653,
    /// ARINC 664 / AFDX deterministic Ethernet.
    Arinc664,
    /// MIL-STD-1553B command/status/response bus.
    MilStd1553B,
    /// `CAN-FD` flexible-data-rate bus.
    CanFd,
    /// `SpaceWire` high-speed serial link.
    SpaceWire,
    /// Reactor trip bus (fixed-width naval trip frame).
    ReactorTripBus,
}

impl WireKind {
    /// Total mapping from a one-byte protocol tag to a [`WireKind`].
    #[must_use]
    pub const fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0x29 => Some(Self::Arinc429),
            0xA6 => Some(Self::Arinc653),
            0x66 => Some(Self::Arinc664),
            0x53 => Some(Self::MilStd1553B),
            0xFD => Some(Self::CanFd),
            0x5C => Some(Self::SpaceWire),
            0x52 => Some(Self::ReactorTripBus),
            _ => None,
        }
    }

    /// Canonical one-byte wire tag for this protocol.
    #[must_use]
    pub const fn tag(self) -> u8 {
        match self {
            Self::Arinc429 => 0x29,
            Self::Arinc653 => 0xA6,
            Self::Arinc664 => 0x66,
            Self::MilStd1553B => 0x53,
            Self::CanFd => 0xFD,
            Self::SpaceWire => 0x5C,
            Self::ReactorTripBus => 0x52,
        }
    }
}

/// Typed refusal for any malformed, tampered, starved, or unaligned frame.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeFault {
    /// Frame shorter than the protocol minimum (includes empty slices).
    Truncated {
        /// Bytes the protocol requires at this position.
        needed: usize,
        /// Bytes actually available.
        got: usize,
    },
    /// Stored CRC does not match the computed CRC.
    CrcMismatch {
        /// CRC recovered from the wire.
        expected: u32,
        /// CRC recomputed over the received bytes.
        computed: u32,
    },
    /// Odd-parity fault (ARINC 429 word parity, 1553B word parity).
    ParityFault,
    /// Malformed 1553B word framing: illegal sync pattern or dirty pad nibble.
    SyncFault,
    /// Payload exceeds the protocol maximum.
    PayloadTooLong {
        /// Maximum bytes the protocol admits.
        max: usize,
        /// Bytes offered on the wire.
        got: usize,
    },
    /// Non-finite analog signal (NaN or infinity) in a trip frame: fail closed.
    NonFiniteSignal,
    /// Instruction fuel exhausted mid-frame.
    FuelExhausted {
        /// Total fuel units attempted (consumed plus the failing request).
        consumed: u64,
        /// Budget the meter was constructed with.
        budget: u64,
    },
    /// DMA descriptor offset violates the declared alignment.
    UnalignedDescriptor {
        /// Descriptor byte offset into the DMA pool.
        offset: usize,
        /// Required alignment in bytes.
        alignment: usize,
    },
    /// Reserved/poison sentinel bytes observed where data is expected.
    PoisonSentinel,
    /// `EtherType` is not the admitted `AFDX` value.
    UnexpectedEtherType {
        /// `EtherType` the protocol admits.
        expected: u16,
        /// `EtherType` observed on the wire.
        got: u16,
    },
}

/// Decoded application frame for one of the seven protocols.
#[must_use]
#[derive(Debug, Clone, PartialEq)]
pub enum BusFrameKind {
    /// Decoded ARINC 429 word.
    Arinc429(Arinc429Word),
    /// Decoded ARINC 653 partition message.
    Arinc653(Arinc653Message),
    /// Decoded ARINC 664 frame.
    Arinc664(Arinc664Frame),
    /// Decoded MIL-STD-1553B message.
    MilStd1553B(Mil1553Message),
    /// Decoded `CAN-FD` frame.
    CanFd(CanFdFrame),
    /// Decoded `SpaceWire` packet.
    SpaceWire(SpaceWirePacket),
    /// Decoded `ReactorTripBus` frame.
    ReactorTripBus(ReactorTripFrame),
}

/// ARINC 429 32-bit word, bit-fields normalized to host order.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arinc429Word {
    /// Label field (bits 1-8 on the wire).
    pub label: u8,
    /// Source/destination identifier (bits 9-10).
    pub sdi: u8,
    /// Data field (bits 11-29).
    pub data: u32,
    /// Sign/status matrix (bits 30-31).
    pub ssm: u8,
}

/// ARINC 653 partition message.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arinc653Message {
    /// Partition identifier.
    pub partition: u8,
    /// Sender tick counter.
    pub tick: u32,
    /// Partition payload.
    pub payload: Vec<u8>,
}

/// ARINC 664 / AFDX Layer-2 frame.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arinc664Frame {
    /// Destination MAC (6 bytes).
    pub dst_mac: [u8; 6],
    /// Source MAC (6 bytes).
    pub src_mac: [u8; 6],
    /// `EtherType` (`AFDX` uses `0x0800`).
    pub ethertype: u16,
    /// Ethernet payload (46..=1500 bytes).
    pub payload: Vec<u8>,
}

/// One MIL-STD-1553B 20-bit word.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mil1553Word {
    /// Three-bit sync pattern (`0b001` command/status, `0b000` data).
    pub sync: u8,
    /// Sixteen-bit word field.
    pub field: u16,
}

/// MIL-STD-1553B message: a sequence of 20-bit words.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mil1553Message {
    /// Words in transmission order.
    pub words: Vec<Mil1553Word>,
}

/// CAN-FD frame.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanFdFrame {
    /// 29-bit identifier (masked on encode).
    pub id: u32,
    /// Exact payload length in bytes (0..=64).
    pub dlc: u8,
    /// Payload (0..=64 bytes).
    pub payload: Vec<u8>,
}

/// `SpaceWire` packet.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceWirePacket {
    /// Header/path address byte.
    pub header: u8,
    /// Packet payload.
    pub payload: Vec<u8>,
}

/// `ReactorTripBus` fixed-width naval trip frame.
#[must_use]
#[derive(Debug, Clone, PartialEq)]
pub struct ReactorTripFrame {
    /// Trip status byte (nonzero = tripped).
    pub status: u8,
    /// Neutron flux in percent.
    pub flux_pct: f64,
    /// Coolant pressure in bar.
    pub pressure_bar: f64,
    /// Core temperature in degrees Celsius.
    pub temp_c: f64,
    /// Scratch generation epoch.
    pub epoch: u32,
}

/// Deterministic per-frame instruction-fuel meter.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuelMeter {
    remaining: u64,
    budget: u64,
}

impl FuelMeter {
    /// Constructs a meter with `budget` units.
    pub const fn new(budget: u64) -> Self {
        Self { remaining: budget, budget }
    }

    /// Remaining fuel units.
    #[must_use]
    pub const fn remaining(&self) -> u64 {
        self.remaining
    }

    /// Spends `units`, refusing with [`DecodeFault::FuelExhausted`] when starved.
    ///
    /// # Errors
    /// Returns [`DecodeFault::FuelExhausted`] when `units` exceeds the remainder;
    /// the meter is pinned to zero on refusal.
    pub const fn spend(&mut self, units: u64) -> Result<(), DecodeFault> {
        if units > self.remaining {
            let consumed = self.budget - self.remaining + units;
            self.remaining = 0;
            return Err(DecodeFault::FuelExhausted { consumed, budget: self.budget });
        }
        self.remaining -= units;
        Ok(())
    }
}

/// CRC-16/CCITT-FALSE (poly `0x1021`, init `0xFFFF`, no reflection, no xorout).
#[must_use]
pub fn crc16_ccitt_false(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    let mut idx = 0;
    while idx < data.len() {
        crc ^= u16::from(data[idx]) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
            bit += 1;
        }
        idx += 1;
    }
    crc
}

/// CRC-32/IEEE (poly `0xEDB8_8320` reflected, init and xorout `0xFFFF_FFFF`).
#[must_use]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    let mut idx = 0;
    while idx < data.len() {
        crc ^= u32::from(data[idx]);
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            bit += 1;
        }
        idx += 1;
    }
    crc ^ 0xFFFF_FFFF
}

/// `SpaceWire` CRC-8 (poly `0x07`, init `0x00`, no reflection).
#[must_use]
pub fn crc8_space_wire(data: &[u8]) -> u8 {
    let mut crc: u8 = 0x00;
    let mut idx = 0;
    while idx < data.len() {
        crc ^= data[idx];
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
            bit += 1;
        }
        idx += 1;
    }
    crc
}

/// CAN-FD CRC-17 (poly `0x1685B` implicit `x^17`, init all-ones, MSB-first).
#[must_use]
pub fn crc17_can_fd(data: &[u8]) -> u32 {
    let mut crc: u32 = 0x1_FFFF;
    let mut idx = 0;
    while idx < data.len() {
        crc ^= u32::from(data[idx]) << 9;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x1_0000 != 0 {
                ((crc << 1) & 0x1_FFFF) ^ 0x1_685B
            } else {
                (crc << 1) & 0x1_FFFF
            };
            bit += 1;
        }
        idx += 1;
    }
    crc
}

const CRC16_BYTES: usize = 2;
const CRC32_BYTES: usize = 4;
const WORD429_BYTES: usize = 4;
const WORD1553_BYTES: usize = 3;
const MAC_BYTES: usize = 6;
const TRIP_BYTES: usize = 32;
const TRIP_HEADER_LEN: usize = 30;
const ETHERTYPE_AFDX: u16 = 0x0800;
const CAN_FD_MAX_PAYLOAD: usize = 64;
const AFDX_MIN_PAYLOAD: usize = 46;
const AFDX_MAX_PAYLOAD: usize = 1500;
const SYNC_CMD_STATUS: u8 = 0b001;
const SYNC_DATA: u8 = 0b000;

const fn truncated(needed: usize, got: usize) -> DecodeFault {
    DecodeFault::Truncated { needed, got }
}

/// Spends a `usize` byte count, failing closed (fuel exhaustion) on any
/// conversion loss.
fn spend_len(fuel: &mut FuelMeter, units: usize) -> Result<(), DecodeFault> {
    fuel.spend(u64::try_from(units).unwrap_or(u64::MAX))
}

/// Reads one big-endian `u16` with fuel accounting.
fn read_u16(bytes: &[u8], pos: usize, fuel: &mut FuelMeter) -> Result<u16, DecodeFault> {
    spend_len(fuel, CRC16_BYTES)?;
    let end = pos + CRC16_BYTES;
    let Some(win) = bytes.get(pos..end) else {
        return Err(truncated(CRC16_BYTES, bytes.len().saturating_sub(pos)));
    };
    Ok(u16::from_be_bytes([win[0], win[1]]))
}

/// Reads one big-endian `u32` with fuel accounting.
fn read_u32(bytes: &[u8], pos: usize, fuel: &mut FuelMeter) -> Result<u32, DecodeFault> {
    spend_len(fuel, CRC32_BYTES)?;
    let end = pos + CRC32_BYTES;
    let Some(win) = bytes.get(pos..end) else {
        return Err(truncated(CRC32_BYTES, bytes.len().saturating_sub(pos)));
    };
    Ok(u32::from_be_bytes([win[0], win[1], win[2], win[3]]))
}

/// Reads a big-endian `f64` with fuel accounting.
fn read_f64(bytes: &[u8], pos: usize, fuel: &mut FuelMeter) -> Result<f64, DecodeFault> {
    fuel.spend(8)?;
    let end = pos + 8;
    let Some(win) = bytes.get(pos..end) else {
        return Err(truncated(8, bytes.len().saturating_sub(pos)));
    };
    let mut raw = [0_u8; 8];
    raw.copy_from_slice(win);
    Ok(f64::from_bits(u64::from_be_bytes(raw)))
}

/// Reads one 1553B word (3 bytes) with fuel accounting.
fn read_word1553(bytes: &[u8], pos: usize, fuel: &mut FuelMeter) -> Result<u32, DecodeFault> {
    spend_len(fuel, WORD1553_BYTES)?;
    let end = pos + WORD1553_BYTES;
    let Some(win) = bytes.get(pos..end) else {
        return Err(truncated(WORD1553_BYTES, bytes.len().saturating_sub(pos)));
    };
    if win[2] & 0x0F != 0 {
        return Err(DecodeFault::SyncFault);
    }
    Ok((u32::from(win[0]) << 12) | (u32::from(win[1]) << 4) | u32::from(win[2]) >> 4)
}

/// Encodes one ARINC 429 word: big-endian `u32` with odd parity in bit 32.
#[must_use]
pub fn encode_arinc429(word: &Arinc429Word) -> [u8; WORD429_BYTES] {
    let mut raw = u32::from(word.label) & 0xFF;
    raw |= u32::from(word.sdi & 0x03) << 8;
    raw |= (word.data & 0x7_FFFF) << 10;
    raw |= u32::from(word.ssm & 0x03) << 29;
    if raw.count_ones() % 2 == 0 {
        raw |= 1 << 31;
    }
    raw.to_be_bytes()
}

/// Encodes one 1553B 20-bit word into its 3-byte wire form.
#[must_use]
pub fn encode_word1553(sync: u8, field: u16) -> [u8; WORD1553_BYTES] {
    let mut word = u32::from(sync & 0x07) << 17;
    word |= u32::from(field) << 1;
    let parity_bits = word & 0x0003_FFFF;
    if parity_bits.count_ones() % 2 == 0 {
        word |= 1;
    }
    [
        u8::try_from((word >> 12) & 0xFF).unwrap_or(0),
        u8::try_from((word >> 4) & 0xFF).unwrap_or(0),
        u8::try_from((word & 0x0F) << 4).unwrap_or(0),
    ]
}

/// Encodes a 1553B message.
#[must_use]
pub fn encode_mil1553(msg: &Mil1553Message) -> Vec<u8> {
    let mut out = Vec::with_capacity(msg.words.len() * WORD1553_BYTES);
    for word in &msg.words {
        out.extend_from_slice(&encode_word1553(word.sync, word.field));
    }
    out
}

/// Encodes an ARINC 653 message: tag, partition, tick, length, payload, CRC-16.
#[must_use]
pub fn encode_arinc653(msg: &Arinc653Message) -> Vec<u8> {
    // Payload clamped to u16::MAX so the length field always matches the body.
    let body = &msg.payload[..msg.payload.len().min(usize::from(u16::MAX))];
    let mut out = Vec::with_capacity(10 + body.len());
    out.push(0xA6);
    out.push(msg.partition);
    out.extend_from_slice(&msg.tick.to_be_bytes());
    let len = u16::try_from(body.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(body);
    out.extend_from_slice(&crc16_ccitt_false(&out).to_be_bytes());
    out
}

/// Encodes an `ARINC 664` frame: MACs, `EtherType`, payload, `CRC-32`.
///
/// The payload is zero-padded to `AFDX_MIN_PAYLOAD` (46) and truncated to
/// `AFDX_MAX_PAYLOAD` (1500) so every encoded frame is admitted by the
/// decoder's length bounds (same clamp policy as the 653/`SpaceWire` encoders).
/// Padding is not stripped on decode.
#[must_use]
pub fn encode_arinc664(frame: &Arinc664Frame) -> Vec<u8> {
    let body = &frame.payload[..frame.payload.len().min(AFDX_MAX_PAYLOAD)];
    let pad = AFDX_MIN_PAYLOAD.saturating_sub(body.len());
    let mut out = Vec::with_capacity(18 + body.len() + pad);
    out.extend_from_slice(&frame.dst_mac);
    out.extend_from_slice(&frame.src_mac);
    out.extend_from_slice(&frame.ethertype.to_be_bytes());
    out.extend_from_slice(body);
    out.resize(out.len() + pad, 0);
    out.extend_from_slice(&crc32_ieee(&out).to_be_bytes());
    out
}

/// Encodes a CAN-FD frame: id (4B BE), dlc, payload, CRC-17 (4B BE).
///
/// Payloads longer than 64 bytes are refused by the decoder; here they are
/// truncated to the protocol maximum so the encoder stays total and pure.
#[must_use]
pub fn encode_can_fd(frame: &CanFdFrame) -> Vec<u8> {
    let cap = if frame.payload.len() > CAN_FD_MAX_PAYLOAD {
        CAN_FD_MAX_PAYLOAD
    } else {
        frame.payload.len()
    };
    let mut out = Vec::with_capacity(9 + cap);
    out.extend_from_slice(&(frame.id & 0x1F_FF_FF_FF).to_be_bytes());
    out.push(u8::try_from(cap).unwrap_or(0));
    out.extend_from_slice(&frame.payload[..cap]);
    out.extend_from_slice(&crc17_can_fd(&out).to_be_bytes());
    out
}

/// Encodes a `SpaceWire` packet: header, length, payload, `CRC-8`.
#[must_use]
pub fn encode_space_wire(pkt: &SpaceWirePacket) -> Vec<u8> {
    // Payload clamped to u16::MAX so the length field always matches the body.
    let body = &pkt.payload[..pkt.payload.len().min(usize::from(u16::MAX))];
    let mut out = Vec::with_capacity(4 + body.len());
    out.push(pkt.header);
    let len = u16::try_from(body.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(body);
    out.push(crc8_space_wire(&out));
    out
}

/// Encodes a `ReactorTripBus` frame: fixed 32 bytes with `CRC-16` trailer.
#[must_use]
pub fn encode_reactor_trip(frame: &ReactorTripFrame) -> [u8; TRIP_BYTES] {
    let mut out = [0_u8; TRIP_BYTES];
    out[0] = 0x52;
    out[1] = frame.status;
    out[2..10].copy_from_slice(&frame.flux_pct.to_bits().to_be_bytes());
    out[10..18].copy_from_slice(&frame.pressure_bar.to_bits().to_be_bytes());
    out[18..26].copy_from_slice(&frame.temp_c.to_bits().to_be_bytes());
    out[26..30].copy_from_slice(&frame.epoch.to_be_bytes());
    let crc = crc16_ccitt_false(&out[..TRIP_HEADER_LEN]).to_be_bytes();
    out[TRIP_HEADER_LEN..].copy_from_slice(&crc);
    out
}

/// Decodes an ARINC 429 word (total).
fn decode_arinc429(bytes: &[u8], fuel: &mut FuelMeter) -> Result<Arinc429Word, DecodeFault> {
    spend_len(fuel, WORD429_BYTES)?;
    let Some(win) = bytes.get(..WORD429_BYTES) else {
        return Err(truncated(WORD429_BYTES, bytes.len()));
    };
    let raw = u32::from_be_bytes([win[0], win[1], win[2], win[3]]);
    if raw.count_ones() % 2 == 0 {
        return Err(DecodeFault::ParityFault);
    }
    Ok(Arinc429Word {
        label: u8::try_from(raw & 0xFF).unwrap_or(0),
        sdi: u8::try_from((raw >> 8) & 0x03).unwrap_or(0),
        data: (raw >> 10) & 0x7_FFFF,
        ssm: u8::try_from((raw >> 29) & 0x03).unwrap_or(0),
    })
}

/// Decodes a 1553B message (total).
fn decode_mil1553(bytes: &[u8], fuel: &mut FuelMeter) -> Result<Mil1553Message, DecodeFault> {
    let mut words = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let raw = read_word1553(bytes, pos, fuel)?;
        pos += WORD1553_BYTES;
        let sync = u8::try_from((raw >> 17) & 0x07).unwrap_or(0);
        if sync != SYNC_CMD_STATUS && sync != SYNC_DATA {
            return Err(DecodeFault::SyncFault);
        }
        if (raw & 0x0003_FFFF).count_ones() % 2 == 0 {
            return Err(DecodeFault::ParityFault);
        }
        words.push(Mil1553Word { sync, field: u16::try_from((raw >> 1) & 0xFF_FF).unwrap_or(0) });
    }
    if words.is_empty() {
        return Err(truncated(WORD1553_BYTES, bytes.len()));
    }
    Ok(Mil1553Message { words })
}

/// Decodes an ARINC 653 message (total).
fn decode_arinc653(bytes: &[u8], fuel: &mut FuelMeter) -> Result<Arinc653Message, DecodeFault> {
    fuel.spend(2)?;
    let Some(win) = bytes.get(..2) else {
        return Err(truncated(2, bytes.len()));
    };
    let partition = win[1];
    let tick = read_u32(bytes, 2, fuel)?;
    let len = usize::from(read_u16(bytes, 6, fuel)?);
    spend_len(fuel, len)?;
    let Some(payload) = bytes.get(8..8 + len) else {
        return Err(truncated(8 + len, bytes.len()));
    };
    let payload = payload.to_vec();
    let expected = u32::from(read_u16(bytes, 8 + len, fuel)?);
    let computed = u32::from(crc16_ccitt_false(&bytes[..8 + len]));
    if expected != computed {
        return Err(DecodeFault::CrcMismatch { expected, computed });
    }
    Ok(Arinc653Message { partition, tick, payload })
}

/// Decodes an ARINC 664 frame (total).
fn decode_arinc664(bytes: &[u8], fuel: &mut FuelMeter) -> Result<Arinc664Frame, DecodeFault> {
    let header = MAC_BYTES * 2 + 2;
    spend_len(fuel, header)?;
    let Some(head) = bytes.get(..header) else {
        return Err(truncated(header, bytes.len()));
    };
    let mut dst_mac = [0_u8; MAC_BYTES];
    dst_mac.copy_from_slice(&head[..MAC_BYTES]);
    let mut src_mac = [0_u8; MAC_BYTES];
    src_mac.copy_from_slice(&head[MAC_BYTES..MAC_BYTES * 2]);
    let ethertype = u16::from_be_bytes([head[12], head[13]]);
    let min_total = header + AFDX_MIN_PAYLOAD + CRC32_BYTES;
    if bytes.len() < min_total {
        return Err(truncated(min_total, bytes.len()));
    }
    if ethertype != ETHERTYPE_AFDX {
        return Err(DecodeFault::UnexpectedEtherType { expected: ETHERTYPE_AFDX, got: ethertype });
    }
    let payload_len = bytes.len() - header - CRC32_BYTES;
    if payload_len > AFDX_MAX_PAYLOAD {
        return Err(DecodeFault::PayloadTooLong { max: AFDX_MAX_PAYLOAD, got: payload_len });
    }
    spend_len(fuel, payload_len)?;
    let payload = bytes
        .get(header..header + payload_len)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| truncated(header + payload_len, bytes.len()))?;
    let expected = read_u32(bytes, header + payload_len, fuel)?;
    let computed = crc32_ieee(&bytes[..header + payload_len]);
    if expected != computed {
        return Err(DecodeFault::CrcMismatch { expected, computed });
    }
    Ok(Arinc664Frame { dst_mac, src_mac, ethertype, payload })
}

/// Decodes a CAN-FD frame (total).
fn decode_can_fd(bytes: &[u8], fuel: &mut FuelMeter) -> Result<CanFdFrame, DecodeFault> {
    fuel.spend(5)?;
    let Some(head) = bytes.get(..5) else {
        return Err(truncated(5, bytes.len()));
    };
    let id = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let dlc = usize::from(head[4]);
    if dlc > CAN_FD_MAX_PAYLOAD {
        return Err(DecodeFault::PayloadTooLong { max: CAN_FD_MAX_PAYLOAD, got: dlc });
    }
    spend_len(fuel, dlc)?;
    let Some(payload) = bytes.get(5..5 + dlc) else {
        return Err(truncated(5 + dlc, bytes.len()));
    };
    let payload = payload.to_vec();
    let expected = read_u32(bytes, 5 + dlc, fuel)? & 0x1_FFFF;
    let computed = crc17_can_fd(&bytes[..5 + dlc]);
    if expected != computed {
        return Err(DecodeFault::CrcMismatch { expected, computed });
    }
    Ok(CanFdFrame { id, dlc: head[4], payload })
}

/// Decodes a `SpaceWire` packet (total).
fn decode_space_wire(bytes: &[u8], fuel: &mut FuelMeter) -> Result<SpaceWirePacket, DecodeFault> {
    fuel.spend(3)?;
    let Some(head) = bytes.get(..3) else {
        return Err(truncated(3, bytes.len()));
    };
    let header = head[0];
    let len = usize::from(u16::from_be_bytes([head[1], head[2]]));
    spend_len(fuel, len)?;
    let Some(payload) = bytes.get(3..3 + len) else {
        return Err(truncated(3 + len, bytes.len()));
    };
    let payload = payload.to_vec();
    fuel.spend(1)?;
    let Some(expected) = bytes.get(3 + len).copied() else {
        return Err(truncated(3 + len + 1, bytes.len()));
    };
    let computed = crc8_space_wire(&bytes[..3 + len]);
    if expected != computed {
        return Err(DecodeFault::CrcMismatch {
            expected: u32::from(expected),
            computed: u32::from(computed),
        });
    }
    Ok(SpaceWirePacket { header, payload })
}

/// Decodes a `ReactorTripBus` frame (total, fail-closed on non-finite signals).
fn decode_reactor_trip(
    bytes: &[u8],
    fuel: &mut FuelMeter,
) -> Result<ReactorTripFrame, DecodeFault> {
    spend_len(fuel, TRIP_BYTES)?;
    let Some(win) = bytes.get(..TRIP_BYTES) else {
        return Err(truncated(TRIP_BYTES, bytes.len()));
    };
    let flux = read_f64(win, 2, &mut FuelMeter::new(u64::MAX))?;
    let pressure = read_f64(win, 10, &mut FuelMeter::new(u64::MAX))?;
    let temp = read_f64(win, 18, &mut FuelMeter::new(u64::MAX))?;
    if !flux.is_finite() || !pressure.is_finite() || !temp.is_finite() {
        return Err(DecodeFault::NonFiniteSignal);
    }
    let epoch = read_u32(win, 26, &mut FuelMeter::new(u64::MAX))?;
    let expected = u32::from(u16::from_be_bytes([win[30], win[31]]));
    let computed = u32::from(crc16_ccitt_false(&win[..TRIP_HEADER_LEN]));
    if expected != computed {
        return Err(DecodeFault::CrcMismatch { expected, computed });
    }
    Ok(ReactorTripFrame {
        status: win[1],
        flux_pct: flux,
        pressure_bar: pressure,
        temp_c: temp,
        epoch,
    })
}

/// Decodes a frame of an explicit protocol (total).
///
/// Fuel precedence: when fuel starvation and truncation are both present, the
/// [`DecodeFault::FuelExhausted`] fault is returned first (fail closed).
///
/// # Errors
/// Returns a typed [`DecodeFault`] for every malformed, starved, or tampered input.
pub fn decode_frame(
    kind: WireKind,
    bytes: &[u8],
    fuel: &mut FuelMeter,
) -> Result<BusFrameKind, DecodeFault> {
    match kind {
        WireKind::Arinc429 => decode_arinc429(bytes, fuel).map(BusFrameKind::Arinc429),
        WireKind::Arinc653 => decode_arinc653(bytes, fuel).map(BusFrameKind::Arinc653),
        WireKind::Arinc664 => decode_arinc664(bytes, fuel).map(BusFrameKind::Arinc664),
        WireKind::MilStd1553B => decode_mil1553(bytes, fuel).map(BusFrameKind::MilStd1553B),
        WireKind::CanFd => decode_can_fd(bytes, fuel).map(BusFrameKind::CanFd),
        WireKind::SpaceWire => decode_space_wire(bytes, fuel).map(BusFrameKind::SpaceWire),
        WireKind::ReactorTripBus => {
            decode_reactor_trip(bytes, fuel).map(BusFrameKind::ReactorTripBus)
        }
    }
}

/// Decodes a self-describing frame whose first byte is the protocol tag (total).
///
/// # Errors
/// Returns [`DecodeFault::Truncated`] for an empty slice and
/// [`DecodeFault::PoisonSentinel`] for an unadmitted tag byte.
pub fn decode_tagged(bytes: &[u8], fuel: &mut FuelMeter) -> Result<BusFrameKind, DecodeFault> {
    fuel.spend(1)?;
    let Some(tag) = bytes.first().copied() else {
        return Err(truncated(1, 0));
    };
    let Some(kind) = WireKind::from_tag(tag) else {
        return Err(DecodeFault::PoisonSentinel);
    };
    decode_frame(kind, &bytes[1..], fuel)
}

/// DMA descriptor for an unaligned-transfer torture read.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmaDescriptor {
    /// Byte offset of the frame inside the DMA pool.
    pub offset: usize,
    /// Frame length in bytes.
    pub len: usize,
    /// Required byte alignment of `offset`.
    pub alignment: usize,
}

/// Reads a frame through a DMA descriptor and decodes it (total).
///
/// Refusal order: alignment first, then pool bounds, then decode faults.
///
/// # Errors
/// Returns [`DecodeFault::UnalignedDescriptor`] when `offset % alignment != 0`,
/// [`DecodeFault::Truncated`] when the window exits the pool, or any decode fault.
pub fn decode_dma(
    desc: &DmaDescriptor,
    pool: &[u8],
    kind: WireKind,
    fuel: &mut FuelMeter,
) -> Result<BusFrameKind, DecodeFault> {
    if desc.alignment == 0 || !desc.offset.is_multiple_of(desc.alignment) {
        return Err(DecodeFault::UnalignedDescriptor {
            offset: desc.offset,
            alignment: desc.alignment,
        });
    }
    let end = desc.offset + desc.len;
    let Some(window) = pool.get(desc.offset..end) else {
        return Err(truncated(desc.len, pool.len().saturating_sub(desc.offset)));
    };
    let mut window_fuel = FuelMeter::new(fuel.remaining());
    let frame = decode_frame(kind, window, &mut window_fuel);
    let _ = fuel.spend(fuel.remaining() - window_fuel.remaining());
    frame
}

/// Flips one bit inside the trailing CRC/parity region of a wire frame.
///
/// Bit 0 is the least-significant bit of the final byte. Returns `None` when
/// `bit` indexes outside the frame (total, never panics).
#[must_use]
pub fn inject_crc_bit_error(bytes: &[u8], bit: usize) -> Option<Vec<u8>> {
    let total_bits = bytes.len() * 8;
    if bit >= total_bits || bytes.is_empty() {
        return None;
    }
    let mut out = bytes.to_vec();
    let byte_idx = out.len() - 1 - (bit / 8);
    let mask = u8::try_from(1_u32 << (bit % 8)).unwrap_or(0);
    out[byte_idx] ^= mask;
    Some(out)
}

/// Bridges a decode fault into a [`RigError`] for integration contexts.
///
/// # Errors
/// Always returns [`RigError::VerificationFailed`] carrying the typed fault.
#[must_use]
pub fn fault_to_error(fault: &DecodeFault) -> RigError {
    RigError::VerificationFailed(format!("copper bird decode fault: {fault:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHECK_TEXT: &[u8] = b"123456789";

    #[test]
    fn crc16_ccitt_false_matches_published_check_value() {
        assert_eq!(crc16_ccitt_false(CHECK_TEXT), 0x29B1);
    }

    #[test]
    fn crc32_ieee_matches_published_check_value() {
        assert_eq!(crc32_ieee(CHECK_TEXT), 0xCBF4_3926);
    }

    #[test]
    fn crc8_space_wire_matches_published_check_value() {
        assert_eq!(crc8_space_wire(CHECK_TEXT), 0xF4);
    }

    #[test]
    fn crc17_can_fd_is_deterministic_and_flip_sensitive() {
        let base = crc17_can_fd(CHECK_TEXT);
        assert_eq!(base, crc17_can_fd(CHECK_TEXT));
        assert_ne!(base, crc17_can_fd(b"123456788"));
        assert_eq!(base & !0x1_FFFF, 0);
    }

    #[test]
    fn every_protocol_roundtrips_encode_decode() -> Result<(), DecodeFault> {
        let samples = [
            (WireKind::Arinc429, {
                encode_arinc429(&Arinc429Word { label: 0o205, sdi: 1, data: 0x12345, ssm: 1 })
                    .to_vec()
            }),
            (
                WireKind::Arinc653,
                encode_arinc653(&Arinc653Message {
                    partition: 2,
                    tick: 42,
                    payload: b"telemetry".to_vec(),
                }),
            ),
            (
                WireKind::Arinc664,
                encode_arinc664(&Arinc664Frame {
                    dst_mac: [0x02; 6],
                    src_mac: [0x03; 6],
                    ethertype: ETHERTYPE_AFDX,
                    payload: vec![0xAA; AFDX_MIN_PAYLOAD],
                }),
            ),
            (
                WireKind::MilStd1553B,
                encode_mil1553(&Mil1553Message {
                    words: vec![
                        Mil1553Word { sync: SYNC_CMD_STATUS, field: 0x0F0F },
                        Mil1553Word { sync: SYNC_DATA, field: 0xBEEF },
                    ],
                }),
            ),
            (
                WireKind::CanFd,
                encode_can_fd(&CanFdFrame {
                    id: 0x18_FF_AB_CD,
                    dlc: 16,
                    payload: (0..16).map(|i| u8::try_from(i).unwrap_or(0)).collect(),
                }),
            ),
            (
                WireKind::SpaceWire,
                encode_space_wire(&SpaceWirePacket { header: 0x51, payload: b"spw".to_vec() }),
            ),
            (
                WireKind::ReactorTripBus,
                encode_reactor_trip(&ReactorTripFrame {
                    status: 0,
                    flux_pct: 85.0,
                    pressure_bar: 152.0,
                    temp_c: 295.0,
                    epoch: 7,
                })
                .to_vec(),
            ),
        ];
        for (kind, wire) in samples {
            let mut fuel = FuelMeter::new(4096);
            let decoded = decode_frame(kind, &wire, &mut fuel);
            assert!(decoded.is_ok(), "{kind:?} refused: {decoded:?}");
            let mut tagged_fuel = FuelMeter::new(4096);
            let mut tagged = Vec::with_capacity(wire.len() + 1);
            tagged.push(kind.tag());
            tagged.extend_from_slice(&wire);
            let via_tag = decode_tagged(&tagged, &mut tagged_fuel);
            assert_eq!(via_tag?, decoded?);
        }
        Ok(())
    }

    #[test]
    fn torn_frames_are_refused_typed_on_every_protocol() {
        for kind in [
            WireKind::Arinc429,
            WireKind::Arinc653,
            WireKind::Arinc664,
            WireKind::MilStd1553B,
            WireKind::CanFd,
            WireKind::SpaceWire,
            WireKind::ReactorTripBus,
        ] {
            let mut fuel = FuelMeter::new(4096);
            let outcome = decode_frame(kind, &[0_u8; 1], &mut fuel);
            assert!(matches!(outcome, Err(DecodeFault::Truncated { .. })), "{kind:?}: {outcome:?}");
        }
    }

    #[test]
    fn crc_bit_flips_are_refused_typed() -> Result<(), DecodeFault> {
        let trip = encode_reactor_trip(&ReactorTripFrame {
            status: 0,
            flux_pct: 85.0,
            pressure_bar: 152.0,
            temp_c: 295.0,
            epoch: 7,
        });
        let Some(corrupted) = inject_crc_bit_error(&trip, 3) else {
            return Err(DecodeFault::Truncated { needed: TRIP_BYTES, got: 0 });
        };
        let mut fuel = FuelMeter::new(4096);
        let outcome = decode_frame(WireKind::ReactorTripBus, &corrupted, &mut fuel);
        assert!(matches!(outcome, Err(DecodeFault::CrcMismatch { .. })));

        let word429 = encode_arinc429(&Arinc429Word { label: 0o205, sdi: 0, data: 1, ssm: 0 });
        let Some(flipped) = inject_crc_bit_error(&word429, 5) else {
            return Err(DecodeFault::Truncated { needed: WORD429_BYTES, got: 0 });
        };
        let mut parity_fuel = FuelMeter::new(4096);
        let parity_outcome = decode_frame(WireKind::Arinc429, &flipped, &mut parity_fuel);
        assert!(matches!(parity_outcome, Err(DecodeFault::ParityFault)));
        Ok(())
    }

    #[test]
    fn mid_frame_fuel_exhaustion_is_typed_not_truncation() {
        let wire =
            encode_arinc653(&Arinc653Message { partition: 1, tick: 1, payload: vec![0x5A; 8] });
        assert!(wire.len() > 4);
        let mut fuel = FuelMeter::new(4);
        let outcome = decode_frame(WireKind::Arinc653, &wire, &mut fuel);
        assert!(matches!(outcome, Err(DecodeFault::FuelExhausted { .. })));
        assert_eq!(fuel.remaining(), 0);
    }

    #[test]
    fn unaligned_dma_descriptors_are_refused_before_decode() -> Result<(), DecodeFault> {
        let pool =
            encode_arinc653(&Arinc653Message { partition: 3, tick: 9, payload: b"align".to_vec() });
        let mut fuel = FuelMeter::new(4096);
        let unaligned = DmaDescriptor { offset: 3, len: pool.len(), alignment: 4 };
        let outcome = decode_dma(&unaligned, &pool, WireKind::Arinc653, &mut fuel);
        assert!(matches!(outcome, Err(DecodeFault::UnalignedDescriptor { .. })));
        let aligned = DmaDescriptor { offset: 4, len: pool.len() - 4, alignment: 4 };
        assert!(decode_dma(&aligned, &pool, WireKind::Arinc653, &mut fuel).is_err());
        Ok(())
    }

    #[test]
    fn non_finite_trip_signals_fail_closed() {
        let mut frame = encode_reactor_trip(&ReactorTripFrame {
            status: 0,
            flux_pct: 85.0,
            pressure_bar: 152.0,
            temp_c: 295.0,
            epoch: 7,
        });
        frame[2..10].copy_from_slice(&f64::NAN.to_bits().to_be_bytes());
        let recomputed = crc16_ccitt_false(&frame[..TRIP_HEADER_LEN]);
        frame[TRIP_HEADER_LEN..].copy_from_slice(&recomputed.to_be_bytes());
        let mut fuel = FuelMeter::new(4096);
        let outcome = decode_frame(WireKind::ReactorTripBus, &frame, &mut fuel);
        assert!(matches!(outcome, Err(DecodeFault::NonFiniteSignal)));
    }

    #[test]
    fn total_parser_never_panics_on_deterministic_garbage() {
        let mut seed: u64 = 0x1234_5678_9ABC_DEF0;
        for kind in [
            WireKind::Arinc429,
            WireKind::Arinc653,
            WireKind::Arinc664,
            WireKind::MilStd1553B,
            WireKind::CanFd,
            WireKind::SpaceWire,
            WireKind::ReactorTripBus,
        ] {
            for _ in 0..64 {
                let mut s = seed;
                s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                seed = s;
                let len = usize::try_from((s >> 56) % 40).unwrap_or(0);
                let bytes: Vec<u8> = (0..len)
                    .map(|i| {
                        let t = s.wrapping_add(u64::try_from(i).unwrap_or(0));
                        u8::try_from((t >> 32) & 0xFF).unwrap_or(0)
                    })
                    .collect();
                let mut fuel = FuelMeter::new(256);
                let _ = decode_frame(kind, &bytes, &mut fuel);
            }
        }
    }
}
