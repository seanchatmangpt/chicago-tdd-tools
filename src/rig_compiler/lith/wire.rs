//! Wire-layout projection derived from `sh:order` in `ontology/public/60-wire.ttl`.
//!
//! The field tables below are transcriptions of the `sh:order` / width facts of
//! `60-wire.ttl` (CTRT fields `sh:order` 1..=22, OCEL64 bit fields `sh:order` 1..=3).
//! Byte offsets are *derived* here as prefix sums of the transcribed widths — never
//! hand-written constants — and [`verify_field_table`] fail-closes on any gap,
//! duplicate order, non-monotonic layout, or total-length mismatch.
//!
//! Provenance: `ontology/public/60-wire.ttl` revision read 2026-11-30T06:5xZ
//! (CTRT shape lines ~50-117, OCEL64 shape lines ~157-168). The TTL file is
//! foreign-owned and in flux; this module never `include_str!`s it.

/// One wire field projected from a `sh:property` row: its 1-based `sh:order`,
/// canonical name, and width in bytes (or bits for the OCEL64 word).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireField {
    /// 1-based `sh:order` index from the ontology shape.
    pub order: u8,
    /// Canonical field name (`snake_case` transcription of the `sh:path` fragment).
    pub name: &'static str,
    /// Field width in bytes (CTRT) or bits (OCEL64).
    pub width: u16,
}

/// CTRT record fields, `sh:order` 1..=22 (`60-wire.ttl` CTRT shape, lines ~50-117).
pub const CTRT_FIELDS: [WireField; 22] = [
    WireField { order: 1, name: "magic", width: 4 },
    WireField { order: 2, name: "version", width: 2 },
    WireField { order: 3, name: "flags", width: 1 },
    WireField { order: 4, name: "header_reserved", width: 1 },
    WireField { order: 5, name: "body_len", width: 8 },
    WireField { order: 6, name: "body_reserved", width: 8 },
    WireField { order: 7, name: "subject_hash", width: 32 },
    WireField { order: 8, name: "parent_receipt_hash", width: 32 },
    WireField { order: 9, name: "timestamp_ms", width: 8 },
    WireField { order: 10, name: "run_id", width: 8 },
    WireField { order: 11, name: "total_ticks", width: 8 },
    WireField { order: 12, name: "wall_ms", width: 8 },
    WireField { order: 13, name: "thermal", width: 1 },
    WireField { order: 14, name: "outcome", width: 1 },
    WireField { order: 15, name: "budget_met", width: 1 },
    WireField { order: 16, name: "padding", width: 1 },
    WireField { order: 17, name: "positive_control", width: 32 },
    WireField { order: 18, name: "metadata_digest", width: 32 },
    WireField { order: 19, name: "prev_self_hash", width: 32 },
    WireField { order: 20, name: "name", width: 84 },
    WireField { order: 21, name: "zero_trailer", width: 16 },
    WireField { order: 22, name: "chain_hash", width: 32 },
];

/// OCEL64 word bit fields, `sh:order` 1..=3 (`60-wire.ttl` OCEL64 shape, lines ~157-168).
pub const OCEL64_FIELDS: [WireField; 3] = [
    WireField { order: 1, name: "activity_id", width: 8 },
    WireField { order: 2, name: "tick", width: 8 },
    WireField { order: 3, name: "upper_reserved", width: 48 },
];

/// Transcribed CTRT record total (`60-wire.ttl` line ~19: 16 + 304 + 32 = 352).
pub const CTRT_RECORD_LEN: u16 = 352;

/// Transcribed OCEL64 word width in bits (`60-wire.ttl`: 8 + 8 + 48 = 64).
pub const OCEL64_WORD_BITS: u16 = 64;

/// Derived byte offset of the CTRT field with the given `sh:order`.
///
/// The offset is the prefix sum of the widths of all fields with a smaller
/// `sh:order` — never a hand-written constant.
///
/// # Errors
///
/// Returns [`LithError::LayoutViolation`] when `order` is not present in
/// [`CTRT_FIELDS`].
pub fn ctrt_field_offset(order: u8) -> Result<u16, LithError> {
    field_offset(&CTRT_FIELDS, order)
}

/// Derived bit offset of the OCEL64 field with the given `sh:order`.
///
/// # Errors
///
/// Returns [`LithError::LayoutViolation`] when `order` is not present in
/// [`OCEL64_FIELDS`].
pub fn ocel64_field_bit_offset(order: u8) -> Result<u16, LithError> {
    field_offset(&OCEL64_FIELDS, order)
}

/// Derived offset (byte or bit) of the field with the given order as a prefix
/// sum of all strictly smaller orders.
///
/// # Errors
///
/// Returns [`LithError::LayoutViolation`] when no field carries `order`, or on
/// width-sum overflow (fail closed).
pub fn field_offset(fields: &[WireField], order: u8) -> Result<u16, LithError> {
    let mut offset: u16 = 0;
    let mut found = false;
    for field in fields {
        if field.order == order {
            found = true;
            break;
        }
        offset = offset.checked_add(field.width).ok_or_else(|| LithError::LayoutViolation {
            detail: format!("width prefix sum overflowed before order {order}"),
        })?;
    }
    if found {
        Ok(offset)
    } else {
        Err(LithError::LayoutViolation {
            detail: format!("no wire field carries sh:order {order}"),
        })
    }
}

/// Derived-layout report: number of fields and computed total width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutReport {
    /// Number of fields in the verified table.
    pub fields: usize,
    /// Computed total width (bytes for CTRT, bits for OCEL64).
    pub total: u16,
}

/// Fail-closed verifier for a projected field table.
///
/// Refuses duplicate `sh:order` values, non-contiguous order sequences
/// (must be exactly `1..=n`), and a computed total width different from
/// `expected_total`.
///
/// # Errors
///
/// Returns [`LithError::LayoutViolation`] on any duplicate, gap, overflow, or
/// total mismatch.
pub fn verify_field_table(
    fields: &[WireField],
    expected_total: u16,
    units_label: &str,
) -> Result<LayoutReport, LithError> {
    let mut seen_orders: Vec<u8> = Vec::with_capacity(fields.len());
    let mut total: u16 = 0;
    for field in fields {
        if seen_orders.contains(&field.order) {
            return Err(LithError::LayoutViolation {
                detail: format!("duplicate sh:order {} (`{}`)", field.order, field.name),
            });
        }
        seen_orders.push(field.order);
        total = total.checked_add(field.width).ok_or_else(|| LithError::LayoutViolation {
            detail: format!("width sum overflowed at sh:order {} (`{}`)", field.order, field.name),
        })?;
    }
    seen_orders.sort_unstable();
    for (index, order) in seen_orders.iter().enumerate() {
        let expected_order = u8::try_from(index + 1).map_err(|_| LithError::LayoutViolation {
            detail: "field table exceeds 255 orders".to_string(),
        })?;
        if *order != expected_order {
            return Err(LithError::LayoutViolation {
                detail: format!(
                    "non-contiguous sh:order sequence: expected {expected_order}, found {order}"
                ),
            });
        }
    }
    if total != expected_total {
        return Err(LithError::LayoutViolation {
            detail: format!(
                "layout total mismatch: derived {total} {units_label}, ontology declares {expected_total}"
            ),
        });
    }
    Ok(LayoutReport { fields: fields.len(), total })
}

/// Verify the shipped CTRT table against the transcribed 352-byte total.
///
/// # Errors
///
/// Returns [`LithError::LayoutViolation`] when the derived layout diverges from
/// the ontology transcription.
pub fn verify_ctrt_layout() -> Result<LayoutReport, LithError> {
    verify_field_table(&CTRT_FIELDS, CTRT_RECORD_LEN, "bytes")
}

/// Verify the shipped OCEL64 table against the transcribed 64-bit total.
///
/// # Errors
///
/// Returns [`LithError::LayoutViolation`] when the derived layout diverges from
/// the ontology transcription.
pub fn verify_ocel64_layout() -> Result<LayoutReport, LithError> {
    verify_field_table(&OCEL64_FIELDS, OCEL64_WORD_BITS, "bits")
}

use crate::rig_compiler::lith::LithError;
