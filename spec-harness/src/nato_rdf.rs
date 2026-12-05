//! Receipt → RDF bridge for the 20 NATO courts (v26.11.30 addendum §2.5).
//!
//! Lifts the canonical TOML court receipts emitted by the real runner
//! (`CTT_EMIT_RECEIPTS=1`, `docs/receipts/N{01..20}.toml`) into a small
//! Turtle graph so the SPARQL gate set in `spec-harness/run_gates.py` can
//! adjudicate the same verdicts the courts produced.
//!
//! Vocabulary law: public ontology terms only — `W3C EARL 1.0` for the
//! per-court assertions, `OMG SACM 2.3` for the N20 assurance case package
//! and asserted context, `W3C DQV` for the scoping quality measurements,
//! `OSLC QM` for the test-case criterion, `SPDX` for tool/subject classes,
//! `PROV-O` for the emitting tool, and RFC 6920 `ni:` URIs for the SUT
//! subject identity (`ni:///blake3;<digest>`).
//!
//! Verdict mapping (`RigVerdict` → `earl:outcome`): `Pass` → `earl:passed`,
//! `Fail` → `earl:failed`, `Refused` → `earl:cantTell` (a refused run never
//! claims a passed or failed outcome).
//!
//! Wire law: JSON is prohibited in the dossier plane — the lift reads
//! `N{NN}.toml` only and refuses any `.json` residue in the receipts dir.

use std::fs;
use std::path::Path;

/// Ontology namespace for the harness's own instance IRIs (court criteria,
/// the rig-compiler tool instance). All CLASS terms come from public
/// vocabularies (EARL, SACM, DQV, OSLC QM, SPDX, PROV-O).
pub const NATO_RDF_NS: &str = "http://chicago-tdd-tools.dev/ontology/nato-court#";

/// The pinned rig-compiler instance that asserts every court run
/// (`earl:assertedBy`): `earl:Software` ∩ `spdx:Tool`.
pub const ASSERTER_IRI: &str = "ct:rig-compiler-v26.11.30";

/// Fields lifted per receipt. Everything else on the wire is intentionally
/// not projected — the gates reason over verdict/subject/digest only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiftedReceipt {
    pub court_id: String,
    pub receipt_id: String,
    pub pillar: String,
    pub verdict: String,
    pub subject_sha: String,
    pub sealed_digest: String,
    pub timestamp_ms: u64,
    pub spec_mandate: String,
    pub delivered_evidence: String,
    pub is_full_spec_scale: bool,
    pub bound: String,
}

/// Map a court verdict label to its public `earl:outcome` term.
/// `Pass` → `earl:passed`, `Fail` → `earl:failed`, `Refused` →
/// `earl:cantTell`; any other label is refused.
pub fn earl_outcome(verdict: &str) -> Result<&'static str, String> {
    match verdict {
        "Pass" => Ok("earl:passed"),
        "Fail" => Ok("earl:failed"),
        "Refused" => Ok("earl:cantTell"),
        other => Err(format!("unknown verdict label `{other}` (Pass | Fail | Refused)")),
    }
}

/// Extract a required string field from a TOML table.
fn str_field<'a>(v: &'a toml::Value, key: &str) -> Result<&'a str, String> {
    v.get(key)
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("missing or non-string field `{key}`"))
}

/// Parse one canonical receipt TOML document into a [`LiftedReceipt`].
///
/// Typed errors name the missing/invalid field — a malformed receipt is a
/// refusal, never a silent skip. The 64-hex digest invariant is enforced
/// here (an unsealed receipt must not lift).
pub fn parse_receipt(v: &toml::Value) -> Result<LiftedReceipt, String> {
    if !v.is_table() {
        return Err("receipt is not a TOML table".to_string());
    }
    let scoping = v.get("scoping").ok_or_else(|| "missing field `scoping`".to_string())?;
    let receipt = LiftedReceipt {
        court_id: str_field(v, "court_id")?.to_string(),
        receipt_id: str_field(v, "receipt_id")?.to_string(),
        pillar: str_field(v, "pillar")?.to_string(),
        verdict: str_field(v, "verdict")?.to_string(),
        subject_sha: str_field(v, "subject_sha")?.to_string(),
        sealed_digest: str_field(v, "digest")?.to_string(),
        timestamp_ms: v
            .get("timestamp_ms")
            .and_then(toml::Value::as_integer)
            .filter(|x| *x >= 0)
            .map(|x| x as u64)
            .ok_or_else(|| "missing or non-u64 field `timestamp_ms`".to_string())?,
        spec_mandate: str_field(scoping, "spec_mandate")?.to_string(),
        delivered_evidence: str_field(scoping, "delivered_evidence")?.to_string(),
        is_full_spec_scale: scoping
            .get("is_full_spec_scale")
            .and_then(toml::Value::as_bool)
            .ok_or_else(|| "missing or non-bool field `scoping.is_full_spec_scale`".to_string())?,
        bound: str_field(scoping, "bound")?.to_string(),
    };
    earl_outcome(&receipt.verdict)?;
    if receipt.sealed_digest.len() != 64
        || !receipt.sealed_digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("digest is not 64 hex chars — refusing to lift an unsealed receipt".to_string());
    }
    Ok(receipt)
}

/// The `earl:subject` IRI for a receipt: RFC 6920 named-info form over the
/// subject digest (`ni:///blake3;<hex>`), per the addendum's SUT identity.
fn subject_iri(subject_sha: &str) -> String {
    format!("<ni:///blake3;{subject_sha}>")
}

/// Lift one receipt into its Turtle block.
///
/// `N01`..`N19` lift as `earl:Assertion` (assertedBy/subject/test/mode/
/// result + `sacm:AssertedContext` with a `dqv:QualityMeasurement` for the
/// scoping record). `N20` lifts as `sacm:AssuranceCasePackage` — the
/// aggregate — with `sacm:assertedInference` links wired by the caller's
/// package block (see [`lift_receipts_dir`]).
fn lift_receipt(r: &LiftedReceipt) -> Result<String, String> {
    let outcome = earl_outcome(&r.verdict)?;
    if r.court_id == "N20" {
        // The dossier aggregate: an assurance case package over the
        // per-court assertions (wired below in lift_receipts_dir), carrying
        // its own earl:result so SPARQL verdict and seal gates cover all 20
        // courts uniformly.
        Ok(format!(
            "ct:{id} a sacm:AssuranceCasePackage ;\n    dcterms:title \"Sovereign STANAG 4107 Dossier\" ;\n    prov:wasAttributedTo {ASSERTER_IRI} ;\n    earl:result [ a earl:TestResult ; earl:outcome {outcome} ; earl:pointer \"{receipt_id}\" ; dcterms:identifier \"{digest}\" ] .\n\n",
            id = r.court_id,
            outcome = outcome,
            receipt_id = r.receipt_id,
            digest = r.sealed_digest,
        ))
    } else {
        Ok(format!(
            "ct:{id} a earl:Assertion ;\n    earl:assertedBy {ASSERTER_IRI} ;\n    earl:subject {subject} ;\n    earl:test ct:criterion-{id} ;\n    earl:mode earl:automatic ;\n    earl:result [ a earl:TestResult ; earl:outcome {outcome} ; earl:pointer \"{receipt_id}\" ; dcterms:identifier \"{digest}\" ] ;\n    sacm:assertedContext [ a sacm:AssertedContext ; dqv:hasQualityMeasurement [ a dqv:QualityMeasurement ; dqv:isMeasurementOf ct:mandate-{id} ; dqv:value {full_scale} ] ] .\n\nct:criterion-{id} a earl:TestCriterion, oslc_qm:TestCase ;\n    dcterms:title {court:?} ;\n    dcterms:description {mandate:?} .\n\nct:mandate-{id} a dqv:Dimension ;\n    dcterms:title {mandate:?} ;\n    dcterms:description {bound:?} .\n\n",
            id = r.court_id,
            subject = subject_iri(&r.subject_sha),
            outcome = outcome,
            receipt_id = r.receipt_id,
            digest = r.sealed_digest,
            court = r.pillar,
            mandate = r.spec_mandate,
            bound = r.bound,
            full_scale = r.is_full_spec_scale,
        ))
    }
}

/// Lift a directory of court receipts (`N*.toml`) to a Turtle string.
///
/// Receipts are emitted sorted by filename (`N01.toml` .. `N20.toml`), and
/// the lift preserves that order. The N20 package aggregates the N01..N19
/// assertions via `sacm:assertedInference`.
///
/// Refusals (typed error strings, fail closed): an empty receipts dir, any
/// `.json` residue (JSON is prohibited in the dossier plane), a malformed
/// receipt, or a digest that is not 64 hex chars.
pub fn lift_receipts_dir(dir: impl AsRef<Path>) -> Result<String, String> {
    let dir = dir.as_ref();
    let mut paths: Vec<std::path::PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("cannot read receipts dir {}: {e}", dir.display()))?
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .collect();
    paths.sort();

    for path in &paths {
        if path.extension().and_then(|x| x.to_str()) == Some("json") {
            return Err(format!(
                "{}: JSON is prohibited in the dossier plane — the lift reads \
                 canonical N{{NN}}.toml receipts only",
                path.display()
            ));
        }
    }
    let toml_paths: Vec<std::path::PathBuf> = paths
        .iter()
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("toml"))
        .cloned()
        .collect();
    if toml_paths.is_empty() {
        return Err(format!(
            "no receipt TOML files in {} — run the real court emitter \
             (CTT_EMIT_RECEIPTS=1) first; the lift refuses an empty subject",
            dir.display()
        ));
    }

    let mut turtle = String::from(
        "@prefix ct: <http://chicago-tdd-tools.dev/ontology/nato-court#> .\n\
         @prefix earl: <http://www.w3.org/ns/earl#> .\n\
         @prefix sacm: <http://www.omg.org/spec/SACM/2.3/> .\n\
         @prefix dqv: <http://www.w3.org/ns/dqv#> .\n\
         @prefix oslc_qm: <http://open-services.net/ns/qm#> .\n\
         @prefix spdx: <http://spdx.org/rdf/terms#> .\n\
         @prefix prov: <http://www.w3.org/ns/prov#> .\n\
         @prefix dcterms: <http://purl.org/dc/terms/> .\n\n",
    );
    // The asserting tool: earl:Software ∩ spdx:Tool, provenance-anchored.
    turtle.push_str(&format!(
        "{ASSERTER_IRI} a earl:Software, spdx:Tool ;\n    prov:wasGeneratedBy ct:release-v26.11.30 .\n\n"
    ));

    let mut lifted: Vec<LiftedReceipt> = Vec::new();
    for path in &toml_paths {
        let raw =
            fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let v: toml::Value =
            toml::from_str(&raw).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
        let r = parse_receipt(&v).map_err(|e| format!("{}: {e}", path.display()))?;
        lifted.push(r);
    }
    for r in &lifted {
        turtle.push_str(&lift_receipt(r)?);
    }
    // The N20 package aggregates every N01..N19 assertion it received.
    if lifted.iter().any(|r| r.court_id == "N20") {
        let inferred: Vec<String> = lifted
            .iter()
            .filter(|r| r.court_id != "N20")
            .map(|r| format!("ct:{}", r.court_id))
            .collect();
        if !inferred.is_empty() {
            turtle.push_str(&format!(
                "ct:N20 sacm:assertedInference {} .\n\n",
                inferred.join(",\n    ")
            ));
        }
    }
    Ok(turtle)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A canonical receipt in the exact shape `nato::receipts::persist`
    /// emits (mirror struct, `[[metrics]]` tables, `positive_control` and
    /// `scoping` tables).
    fn fixture_receipt(court: &str, verdict: &str) -> String {
        format!(
            "receipt_id = \"cr-{court}-abc123\"\ncourt_id = \"{court}\"\npillar = \"Security\"\nname = \"{court}\"\nsubject_sha = \"9f2c1d\"\nverdict = \"{verdict}\"\ndigest = \"{digest}\"\ntimestamp_ms = 0\n[[metrics]]\nname = \"k\"\nkind = \"u64\"\nvalue_u64 = 7\n[positive_control]\n[positive_control.mutant_caught]\nmutant_id = \"m-1\"\ndetection_channel = \"c\"\n[scoping]\nspec_mandate = \"mandate\"\ndelivered_evidence = \"evidence\"\nis_full_spec_scale = false\nbound = \"10k samples\"\n",
            digest = "a".repeat(64)
        )
    }

    #[test]
    fn parse_receipt_extracts_lifted_fields() {
        let v: toml::Value =
            toml::from_str(&fixture_receipt("N01", "Pass")).expect("fixture parses");
        let r = parse_receipt(&v).expect("parses");
        assert_eq!(r.court_id, "N01");
        assert_eq!(r.verdict, "Pass");
        assert_eq!(r.timestamp_ms, 0);
        assert_eq!(r.spec_mandate, "mandate");
        assert_eq!(r.subject_sha, "9f2c1d");
    }

    #[test]
    fn verdict_maps_to_public_earl_outcomes() {
        assert_eq!(earl_outcome("Pass").ok(), Some("earl:passed"));
        assert_eq!(earl_outcome("Fail").ok(), Some("earl:failed"));
        // A Refused run never claims passed/failed: it is earl:cantTell.
        assert_eq!(earl_outcome("Refused").ok(), Some("earl:cantTell"));
        assert!(earl_outcome("Skipped").is_err());
    }

    #[test]
    fn parse_receipt_refuses_missing_fields_and_bad_digest() {
        let v: toml::Value = toml::from_str("court_id = \"N01\"").expect("toml");
        let err = parse_receipt(&v).expect_err("must refuse");
        assert!(err.contains("missing"), "must name the field law, got {err}");

        let mut short = fixture_receipt("N02", "Fail");
        short = short.replace(&"a".repeat(64), &"a".repeat(63));
        let v: toml::Value = toml::from_str(&short).expect("toml");
        let err = parse_receipt(&v).expect_err("short digest must refuse");
        assert!(err.contains("64 hex chars"), "got {err}");
    }

    #[test]
    fn lift_wires_earl_assertion_subject_test_mode_result() {
        let tmp = std::env::temp_dir().join(format!("ctt-lift-earl-{}", std::process::id()));
        fs::create_dir_all(&tmp).expect("mkdir");
        fs::write(tmp.join("N07.toml"), fixture_receipt("N07", "Refused")).expect("write");
        let turtle = lift_receipts_dir(&tmp).expect("lift");
        for shape in [
            "ct:N07 a earl:Assertion",
            "earl:assertedBy ct:rig-compiler-v26.11.30",
            "earl:subject <ni:///blake3;9f2c1d>",
            "earl:test ct:criterion-N07",
            "earl:mode earl:automatic",
            "earl:outcome earl:cantTell",
            "a sacm:AssertedContext",
            "a dqv:QualityMeasurement",
            "a earl:Software, spdx:Tool",
            "@prefix earl: <http://www.w3.org/ns/earl#>",
            "@prefix sacm: <http://www.omg.org/spec/SACM/2.3/>",
            "@prefix dqv: <http://www.w3.org/ns/dqv#>",
        ] {
            assert!(turtle.contains(shape), "lift must contain `{shape}`");
        }
        assert!(!turtle.contains("earl:passed"), "a Refused run must not claim passed");
        fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn lift_n20_package_aggregates_assertions() {
        let tmp = std::env::temp_dir().join(format!("ctt-lift-n20-{}", std::process::id()));
        fs::create_dir_all(&tmp).expect("mkdir");
        fs::write(tmp.join("N01.toml"), fixture_receipt("N01", "Pass")).expect("write");
        let mut n20 = fixture_receipt("N20", "Pass");
        n20 = n20.replace("pillar = \"Security\"", "pillar = \"Dossier\"");
        fs::write(tmp.join("N20.toml"), n20).expect("write");
        let turtle = lift_receipts_dir(&tmp).expect("lift");
        assert!(turtle.contains("ct:N20 a sacm:AssuranceCasePackage"));
        assert!(turtle.contains("earl:outcome earl:passed"));
        assert!(turtle.contains("earl:pointer \"cr-N20-abc123\""));
        assert!(turtle.contains(&format!("dcterms:identifier \"{}\"", "a".repeat(64))));
        assert!(turtle.contains("sacm:assertedInference ct:N01"));
        fs::remove_dir_all(&tmp).ok();

        let tmp_fail =
            std::env::temp_dir().join(format!("ctt-lift-n20-fail-{}", std::process::id()));
        fs::create_dir_all(&tmp_fail).expect("mkdir");
        fs::write(tmp_fail.join("N01.toml"), fixture_receipt("N01", "Pass")).expect("write");
        let n20_fail =
            fixture_receipt("N20", "Fail").replace("pillar = \"Security\"", "pillar = \"Dossier\"");
        fs::write(tmp_fail.join("N20.toml"), n20_fail).expect("write");
        let turtle_fail = lift_receipts_dir(&tmp_fail).expect("lift");
        assert!(turtle_fail.contains("ct:N20 a sacm:AssuranceCasePackage"));
        assert!(turtle_fail.contains("earl:outcome earl:failed"));
        fs::remove_dir_all(&tmp_fail).ok();
    }

    #[test]
    fn lift_refuses_json_residue_and_empty_dir() {
        let tmp = std::env::temp_dir().join(format!("ctt-lift-json-{}", std::process::id()));
        fs::create_dir_all(&tmp).expect("mkdir");
        fs::write(tmp.join("N01.toml"), fixture_receipt("N01", "Pass")).expect("write");
        fs::write(tmp.join("N02.json"), "{\"receipt_id\":\"cr-control-1\"}").expect("stub");
        let err = lift_receipts_dir(&tmp).expect_err("JSON residue must refuse");
        assert!(err.contains("JSON is prohibited"), "got {err}");
        fs::remove_dir_all(&tmp).ok();

        let empty = std::env::temp_dir().join(format!("ctt-lift-empty-{}", std::process::id()));
        fs::create_dir_all(&empty).expect("mkdir");
        let err = lift_receipts_dir(&empty).expect_err("must refuse");
        assert!(err.contains("no receipt TOML files"));
        fs::remove_dir_all(&empty).ok();
    }
}
