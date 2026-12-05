//! Sector-Grade Reference Stacks
//!
//! Worked sector examples of the Chatman Equation in two sectors (demo-grade:
//! synthetic data, deterministic pseudo-assignments — see per-module docs).
//! 1. Academic Publishing: Complete paper review workflow
//! 2. Enterprise Claims: Insurance claims processing (100 synthetic test cases)
//!
//! Both demonstrate:
//! - Deterministic knowledge hooks
//! - Guard-based safety constraints
//! - Cryptographic receipt generation
//! - Multi-stage workflow validation
//!
//! ## RDF Integration
//!
//! The `rdf` module provides stage-ordering/latency validation over in-memory
//! sector models (no TTL parsing; RDF loading is delegated to an external
//! playground project — the `GuardViolation` error variant is reserved for
//! future guard evaluation).

pub mod academic;
pub mod claims;
pub mod rdf;

use serde::{Deserialize, Serialize};
use std::fmt;

/// Generic receipt for all sector operations
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationReceipt {
    /// Unique operation ID
    pub id: String,
    /// Sector (Academic, Claims, etc.)
    pub sector: String,
    /// Operation type (Submission, Decision, Settlement, etc.)
    pub operation: String,
    /// Status of operation
    pub status: OperationStatus,
    /// Detailed result
    pub result: String,
    /// Cryptographic merkle root
    pub merkle_root: String,
    /// Timestamp
    pub timestamp: String,
}

/// Status of a sector operation
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperationStatus {
    /// Operation completed successfully
    Success,
    /// Operation completed with partial success
    PartialSuccess,
    /// Operation failed
    Failed,
    /// Operation is pending review
    PendingReview,
}

impl fmt::Display for OperationStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Success => write!(f, "Success"),
            Self::PartialSuccess => write!(f, "PartialSuccess"),
            Self::Failed => write!(f, "Failed"),
            Self::PendingReview => write!(f, "PendingReview"),
        }
    }
}

/// Trait for sector-specific operations
pub trait SectorOperation: Send + Sync {
    /// Get sector name
    fn sector_name(&self) -> &'static str;

    /// Get operation description
    fn description(&self) -> &'static str;

    /// Check if operation is deterministic
    fn is_deterministic(&self) -> bool;

    /// Generate operation receipt
    fn generate_receipt(&self, status: OperationStatus) -> OperationReceipt;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_operation_status_display() {
        assert_eq!(OperationStatus::Success.to_string(), "Success");
        assert_eq!(OperationStatus::Failed.to_string(), "Failed");
    }

    #[test]
    fn test_receipt_json_round_trip_all_statuses() -> Result<(), serde_json::Error> {
        for status in [
            OperationStatus::Success,
            OperationStatus::PartialSuccess,
            OperationStatus::Failed,
            OperationStatus::PendingReview,
        ] {
            let receipt = OperationReceipt {
                id: "rt-1".to_string(),
                sector: "Claims".to_string(),
                operation: "Settlement".to_string(),
                status,
                result: "ok".to_string(),
                merkle_root: "deadbeef".to_string(),
                timestamp: "2026-11-30T00:00:00Z".to_string(),
            };
            let json = serde_json::to_string(&receipt)?;
            let back: OperationReceipt = serde_json::from_str(&json)?;
            assert_eq!(back.status, status, "status must survive round trip");
            assert_eq!(back.merkle_root, "deadbeef", "merkle root must survive");
            assert_eq!(status.to_string(), format!("{status:?}"), "Display matches variant");
        }
        Ok(())
    }

    #[test]
    fn test_receipt_rejects_unknown_status() {
        let json = r#"{"id":"x","sector":"s","operation":"o","status":"Bogus",
            "result":"r","merkle_root":"m","timestamp":"t"}"#;
        let parsed = serde_json::from_str::<OperationReceipt>(json);
        assert!(parsed.is_err(), "unknown status must be rejected");
    }

    #[test]
    fn test_receipt_creation() {
        let receipt = OperationReceipt {
            id: "test-123".to_string(),
            sector: "Academic".to_string(),
            operation: "Decision".to_string(),
            status: OperationStatus::Success,
            result: "Paper accepted".to_string(),
            merkle_root: "abc123".to_string(),
            timestamp: "2025-11-16T00:00:00Z".to_string(),
        };

        assert_eq!(receipt.sector, "Academic");
        assert_eq!(receipt.status, OperationStatus::Success);
    }
}
