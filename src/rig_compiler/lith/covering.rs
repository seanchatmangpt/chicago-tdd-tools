//! Deterministic mixed-level covering arrays `CA(N; t, k, (v_1..v_k))` for
//! `1 <= t <= 6` and `k >= 10`.
//!
//! Construction: let `q` be the smallest admitted prime at least
//! `max(max(v_1..v_k), k)` so every column index is a distinct point of `GF(q)`.
//! Rows are indexed by coefficient vectors `(a_0..a_{t-1})` of polynomials of
//! degree `< t` over `GF(q)` (`N = q^t` rows, enumerated in base-`q` counting
//! order), and the entry at column `c` is
//! `(a_0 + a_1*c + ... + a_{t-1}*c^{t-1}) mod q` reduced modulo the column's
//! level count `v_c`. Because exactly one polynomial of degree `< t` passes
//! through any `t` distinct points over a field, every `t`-way interaction is
//! covered by construction; [`CoveringArray::verifies_t_way_coverage`] proves it
//! exhaustively by directed interpolation (no row scan).

use crate::rig_compiler::lith::LithError;

/// Domain-separation tag for the canonical array preimage.
const COVERING_DIGEST_DOMAIN: &[u8] = b"ctdd-lith-covering-v1";

/// Admitted primes for the polynomial construction (quantized boundary levels).
const PRIMES: [u64; 12] = [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37];

/// Minimum admitted strength (`1 <= t`).
pub const MIN_STRENGTH: u8 = 1;

/// Maximum admitted strength (`t <= 6`).
pub const MAX_STRENGTH: u8 = 6;

/// Minimum admitted column count (`k >= 10`).
pub const MIN_COLUMNS: usize = 10;

/// Maximum admitted column count (bounded lattice, fail closed beyond).
pub const MAX_COLUMNS: usize = 32;

/// Maximum admitted per-column level count (must not exceed the largest prime).
pub const MAX_LEVEL: u8 = 31;

/// Row budget for the constructed array (explicit bounded lattice).
pub const MAX_ROWS: u64 = 2_000_000;

/// Cell budget (`rows * k` bytes) bounding the flat row store.
pub const MAX_CELLS: u64 = 64_000_000;

/// Admitted covering-array specification (typestate domain gate).
///
/// Construct through [`CoveringArraySpec::new`]; inputs outside the admitted
/// domain are refused with [`LithError::CoveringArrayDomain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoveringArraySpec {
    strength: u8,
    levels: Vec<u8>,
}

impl CoveringArraySpec {
    /// Admit a specification with strength `t` and per-column level counts.
    ///
    /// # Errors
    ///
    /// Returns [`LithError::CoveringArrayDomain`] unless `1 <= t <= 6`,
    /// `10 <= k <= 32`, and every level is in `2..=31`.
    pub fn new(strength: u8, levels: Vec<u8>) -> Result<Self, LithError> {
        if !(MIN_STRENGTH..=MAX_STRENGTH).contains(&strength) {
            return Err(LithError::CoveringArrayDomain {
                detail: format!(
                    "strength t = {strength} outside admitted {MIN_STRENGTH}..={MAX_STRENGTH}"
                ),
            });
        }
        let columns = levels.len();
        if !(MIN_COLUMNS..=MAX_COLUMNS).contains(&columns) {
            return Err(LithError::CoveringArrayDomain {
                detail: format!(
                    "column count k = {columns} outside admitted {MIN_COLUMNS}..={MAX_COLUMNS}"
                ),
            });
        }
        for (index, level) in levels.iter().enumerate() {
            if *level < 2 {
                return Err(LithError::CoveringArrayDomain {
                    detail: format!("column {index} declares {level} levels; at least 2 required"),
                });
            }
            if *level > MAX_LEVEL {
                return Err(LithError::CoveringArrayDomain {
                    detail: format!(
                        "column {index} declares {level} levels; admitted maximum is {MAX_LEVEL}"
                    ),
                });
            }
        }
        Ok(Self { strength, levels })
    }

    /// Admitted interaction strength `t`.
    #[must_use]
    pub const fn strength(&self) -> u8 {
        self.strength
    }

    /// Admitted per-column level counts `(v_1..v_k)`.
    #[must_use]
    pub fn levels(&self) -> &[u8] {
        &self.levels
    }

    /// Column count `k`.
    #[must_use]
    pub const fn columns(&self) -> usize {
        self.levels.len()
    }
}

/// Deterministic constructed covering array stored as a flat cell buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoveringArray {
    strength: u8,
    levels: Vec<u8>,
    prime: u64,
    columns: usize,
    rows_total: u64,
    cells: Vec<u8>,
}

impl CoveringArray {
    /// Smallest admitted prime `q` backing the construction (`q >= k` and
    /// `q >= max(v_1..v_k)`).
    #[must_use]
    pub const fn prime(&self) -> u64 {
        self.prime
    }

    /// Interaction strength `t`.
    #[must_use]
    pub const fn strength(&self) -> u8 {
        self.strength
    }

    /// Per-column level counts `(v_1..v_k)`.
    #[must_use]
    pub fn levels(&self) -> &[u8] {
        &self.levels
    }

    /// Column count `k`.
    #[must_use]
    pub const fn columns(&self) -> usize {
        self.columns
    }

    /// Row count `N = q^t`.
    #[must_use]
    pub fn row_count(&self) -> usize {
        usize::try_from(self.rows_total).unwrap_or(usize::MAX)
    }

    /// Row `index` in deterministic base-`q` counting order.
    #[must_use]
    pub fn row(&self, index: usize) -> Option<&[u8]> {
        let start = index.checked_mul(self.columns)?;
        let end = start.checked_add(self.columns)?;
        self.cells.get(start..end)
    }

    /// Canonical length-prefixed little-endian byte emission of the array.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(32 + self.cells.len());
        out.extend_from_slice(COVERING_DIGEST_DOMAIN);
        out.push(self.strength);
        out.extend_from_slice(&self.prime.to_le_bytes());
        out.extend_from_slice(&u64::try_from(self.columns).unwrap_or(u64::MAX).to_le_bytes());
        out.extend_from_slice(&u64::try_from(self.levels.len()).unwrap_or(u64::MAX).to_le_bytes());
        for level in &self.levels {
            out.push(*level);
        }
        out.extend_from_slice(&self.rows_total.to_le_bytes());
        out.extend_from_slice(&self.cells);
        out
    }

    /// Whether some row covers the `t`-way interaction `columns = values`,
    /// checked directly by interpolating the covering row over `GF(q)`.
    ///
    /// Returns `false` for malformed column/value slices (wrong length,
    /// duplicate columns, out-of-range columns or values) — fail closed.
    #[must_use]
    pub fn covers_interaction(&self, columns: &[usize], values: &[u8]) -> bool {
        if columns.len() != usize::from(self.strength) || values.len() != columns.len() {
            return false;
        }
        for (column, value) in columns.iter().zip(values.iter()) {
            if *column >= self.columns {
                return false;
            }
            if *value >= self.levels[*column] {
                return false;
            }
        }
        for position in 0..columns.len() {
            for follower in position + 1..columns.len() {
                if columns[position] == columns[follower] {
                    return false;
                }
            }
        }
        let Some(coefficients) = self.interpolate(columns, values) else {
            return false;
        };
        let Some(row_index) = self.coefficients_to_row(&coefficients) else {
            return false;
        };
        let Some(row) = self.row(row_index) else {
            return false;
        };
        columns.iter().zip(values.iter()).all(|(column, value)| row[*column] == *value)
    }

    /// Exhaustive `t`-way coverage verifier: every `t`-column subset crossed
    /// with every admissible value tuple must be covered. Feasible for every
    /// constructible instance because the directed check costs `O(t^2)` per
    /// interaction.
    #[must_use]
    pub fn verifies_t_way_coverage(&self) -> bool {
        let Some(mut subset) = first_subset(self.strength, self.columns) else {
            return false;
        };
        loop {
            let subset_levels: Vec<u8> = subset.iter().map(|column| self.levels[*column]).collect();
            let tuple_space: u64 = subset_levels.iter().map(|level| u64::from(*level)).product();
            for tuple_index in 0..tuple_space {
                let values = mixed_radix_digits(tuple_index, &subset_levels);
                if !self.covers_interaction(&subset, &values) {
                    return false;
                }
            }
            if !advance_subset(&mut subset, self.columns) {
                return true;
            }
        }
    }

    /// Solve the Vandermonde system `sum(a_i * c^i) = y_i` for all request
    /// points over `GF(q)`; returns the polynomial coefficients, or `None`
    /// when the system is singular (impossible for distinct columns `< q`).
    fn interpolate(&self, columns: &[usize], values: &[u8]) -> Option<Vec<u64>> {
        let size = columns.len();
        let mut matrix: Vec<Vec<u64>> = Vec::with_capacity(size);
        for (column, value) in columns.iter().zip(values.iter()) {
            let point = u64::try_from(*column).ok()?;
            let mut equation = Vec::with_capacity(size + 1);
            let mut power = 1_u64;
            for _ in 0..size {
                equation.push(power);
                power = power.wrapping_mul(point) % self.prime;
            }
            equation.push(u64::from(*value));
            matrix.push(equation);
        }
        for pivot in 0..size {
            let factor = matrix.get(pivot)?.get(pivot).copied()?;
            let factor_inverse = modular_inverse(factor, self.prime)?;
            let normalized: Vec<u64> = matrix
                .get(pivot)?
                .iter()
                .map(|entry| entry.wrapping_mul(factor_inverse) % self.prime)
                .collect();
            let pivot_slot = matrix.get_mut(pivot)?;
            pivot_slot.clone_from(&normalized);
            for other in 0..size {
                if other == pivot {
                    continue;
                }
                let elimination = matrix.get(other)?.get(pivot).copied()?;
                if elimination == 0 {
                    continue;
                }
                let other_row = matrix.get_mut(other)?;
                for (position, cell) in other_row.iter_mut().enumerate().skip(pivot) {
                    let pivot_value = normalized.get(position).copied()?;
                    let product = elimination.wrapping_mul(pivot_value) % self.prime;
                    *cell = (*cell + self.prime - product) % self.prime;
                }
            }
        }
        matrix.into_iter().map(|equation| equation.last().copied()).collect()
    }

    /// Base-`q` row index of a coefficient vector (`sum a_i * q^i`).
    fn coefficients_to_row(&self, coefficients: &[u64]) -> Option<usize> {
        let mut index = 0_u64;
        let mut power = 1_u64;
        for coefficient in coefficients {
            index = index.checked_add(coefficient.wrapping_mul(power))?;
            power = power.checked_mul(self.prime)?;
        }
        usize::try_from(index).ok()
    }
}

/// Deterministic polynomial-method construction of the covering array.
///
/// # Errors
///
/// Returns [`LithError::CoveringArrayDomain`] when no admitted prime covers
/// `max(max_level, k)`, or when the implied row or cell totals exceed
/// [`MAX_ROWS`] / [`MAX_CELLS`] (explicit bounded lattice, fail closed).
pub fn build_covering_array(spec: &CoveringArraySpec) -> Result<CoveringArray, LithError> {
    let max_level = spec.levels.iter().copied().max().unwrap_or(MAX_LEVEL);
    let required = u64::from(max_level).max(u64::try_from(spec.columns()).unwrap_or(u64::MAX));
    let prime = PRIMES.iter().copied().find(|prime| *prime >= required).ok_or_else(|| {
        LithError::CoveringArrayDomain {
            detail: format!(
                "no admitted prime covers requirement {required} (largest admitted prime {})",
                PRIMES[PRIMES.len() - 1]
            ),
        }
    })?;
    let rows_total = prime.pow(u32::from(spec.strength));
    if rows_total > MAX_ROWS {
        return Err(LithError::CoveringArrayDomain {
            detail: format!(
                "construction needs {rows_total} rows (q = {prime}, t = {}), exceeding the {MAX_ROWS} row budget",
                spec.strength
            ),
        });
    }
    let cells_total = rows_total.saturating_mul(u64::try_from(spec.columns()).unwrap_or(u64::MAX));
    if cells_total > MAX_CELLS {
        return Err(LithError::CoveringArrayDomain {
            detail: format!(
                "construction needs {cells_total} cells, exceeding the {MAX_CELLS} cell budget"
            ),
        });
    }
    let columns = spec.columns();
    let mut column_powers = vec![1_u64; columns * usize::from(spec.strength)];
    for column in 0..columns {
        let point = u64::try_from(column).unwrap_or(u64::MAX) % prime;
        let mut power = 1_u64;
        for digit in 0..usize::from(spec.strength) {
            column_powers[column * usize::from(spec.strength) + digit] = power;
            power = power.wrapping_mul(point) % prime;
        }
    }
    let mut cells = Vec::with_capacity(usize::try_from(cells_total).unwrap_or(usize::MAX));
    for row_index in 0..rows_total {
        let mut coefficient = row_index;
        let mut coefficients = [0_u64; 6];
        for slot in coefficients.iter_mut().take(usize::from(spec.strength)) {
            *slot = coefficient % prime;
            coefficient /= prime;
        }
        for column in 0..columns {
            let mut value = 0_u64;
            for digit in 0..usize::from(spec.strength) {
                let term = coefficients[digit]
                    .wrapping_mul(column_powers[column * usize::from(spec.strength) + digit]);
                value = (value + term) % prime;
            }
            let level = u64::from(spec.levels[column]);
            cells.push(u8::try_from(value % level).unwrap_or(0));
        }
    }
    Ok(CoveringArray {
        strength: spec.strength,
        levels: spec.levels.clone(),
        prime,
        columns,
        rows_total,
        cells,
    })
}

/// Modular multiplicative inverse of `value` mod the prime `modulus`.
fn modular_inverse(value: u64, modulus: u64) -> Option<u64> {
    if value.is_multiple_of(modulus) {
        return None;
    }
    Some(
        (1..modulus - 1)
            .find(|candidate| candidate.wrapping_mul(value) % modulus == 1)
            .unwrap_or(modulus - 1),
    )
}

/// First lexicographic combination of `size` indices from `columns` columns.
fn first_subset(size: u8, columns: usize) -> Option<Vec<usize>> {
    let size = usize::from(size);
    if size == 0 || size > columns {
        return None;
    }
    Some((0..size).collect())
}

/// Advance a combination in place; returns `false` after the last combination.
fn advance_subset(subset: &mut [usize], columns: usize) -> bool {
    let size = subset.len();
    for position in (0..size).rev() {
        let ceiling = columns - (size - position - 1);
        if subset[position] + 1 < ceiling {
            subset[position] += 1;
            for follower in position + 1..size {
                subset[follower] = subset[follower - 1] + 1;
            }
            return true;
        }
    }
    false
}

/// Mixed-radix little-endian digits of `index` under `radices`.
fn mixed_radix_digits(index: u64, radices: &[u8]) -> Vec<u8> {
    let mut remaining = index;
    radices
        .iter()
        .map(|radix| {
            let digit = remaining % u64::from(*radix);
            remaining /= u64::from(*radix);
            u8::try_from(digit).unwrap_or(0)
        })
        .collect()
}
