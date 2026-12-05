#!/usr/bin/env python3
"""SPARQL gate set over the NATO court receipt RDF lift.

Usage: python3 spec-harness/run_gates.py <turtle-file-or-dir>...

Loads the lifted receipt graph(s), runs the gate queries, and exits 0 iff
every gate passes. Report is printed as JSON on stdout.

Gates:
  all-courts-pass   every lifted court's earl:outcome is earl:passed
  refused-courts    (advisory, never fails) lists every court's earl:outcome
  seal-presence     every court carries a 64-hex literal dcterms:identifier
"""

import json
import sys

from rdflib import Graph

NS = "http://chicago-tdd-tools.dev/ontology/nato-court#"
EARL_NS = "http://www.w3.org/ns/earl#"
SACM_NS = "http://www.omg.org/spec/SACM/2.3/"
DCTERMS_NS = "http://purl.org/dc/terms/"
HEX64 = "^[0-9a-f]{64}$"

PREFIXES = f"""
PREFIX ct: <{NS}>
PREFIX earl: <{EARL_NS}>
PREFIX sacm: <{SACM_NS}>
PREFIX dcterms: <{DCTERMS_NS}>
"""

COURT_MATCH = """
  { ?court a earl:Assertion . } UNION { ?court a sacm:AssuranceCasePackage . }
"""

ALL_COURTS_PASS = f"""
{PREFIXES}
SELECT DISTINCT ?court ?outcome WHERE {{
{COURT_MATCH}
  ?court earl:result/earl:outcome ?outcome .
  FILTER(?outcome != earl:passed)
}}
"""

COURT_VERDICTS = f"""
{PREFIXES}
SELECT DISTINCT ?court ?outcome WHERE {{
{COURT_MATCH}
  ?court earl:result/earl:outcome ?outcome .
}}
"""

MISSING_VERDICT = f"""
{PREFIXES}
SELECT DISTINCT ?court WHERE {{
{COURT_MATCH}
  FILTER NOT EXISTS {{ ?court earl:result/earl:outcome ?outcome . }}
}}
"""

# Lists every court lacking a literal dcterms:identifier matching 64 lowercase
# hex (covers: absent result/identifier, IRI/blank-node identifier, wrong
# length, non-hex).
SEAL_PRESENCE = f"""
{PREFIXES}
SELECT DISTINCT ?court WHERE {{
{COURT_MATCH}
  FILTER NOT EXISTS {{
    ?court earl:result/dcterms:identifier ?d .
    FILTER(isLiteral(?d) && REGEX(STR(?d), "{HEX64}"))
  }}
}}
"""

COUNT_RECEIPTS = f"""
{PREFIXES}
SELECT (COUNT(DISTINCT ?court) AS ?n) WHERE {{
{COURT_MATCH}
}}
"""


def short_court(term):
    s = str(term)
    if "#" in s:
        return s.rsplit("#", 1)[-1]
    if "/" in s:
        return s.rsplit("/", 1)[-1]
    return s


def format_outcome(term):
    s = str(term)
    if s.startswith(EARL_NS):
        return f"earl:{s[len(EARL_NS) :]}"
    return s


def load(paths):
    g = Graph()
    for p in paths:
        g.parse(p, format="turtle")
    return g


def run_gates(g):
    total = int(g.query(COUNT_RECEIPTS).bindings[0]["n"].toPython() or 0)
    non_pass = sorted(
        {
            (short_court(row.court), format_outcome(row.outcome))
            for row in g.query(ALL_COURTS_PASS)
        }
        | {
            (short_court(row.court), "<missing outcome>")
            for row in g.query(MISSING_VERDICT)
        }
    )
    seals = sorted(short_court(row.court) for row in g.query(SEAL_PRESENCE))
    verdicts = {
        short_court(row.court): format_outcome(row.outcome)
        for row in g.query(COURT_VERDICTS)
    }
    gates = {
        "all-courts-pass": {"pass": total > 0 and not non_pass, "violations": non_pass},
        "refused-courts": {"pass": True, "verdicts": verdicts},
        "seal-presence": {"pass": total > 0 and not seals, "violations": seals},
    }
    return {
        "total_receipts": total,
        "gates": gates,
        "ok": all(gate["pass"] for gate in gates.values()),
    }


def selftest():
    good = "a" * 64
    cases = [
        (
            "valid-assertion",
            f'ex:c a earl:Assertion ; earl:result [ a earl:TestResult ; earl:outcome earl:passed ; dcterms:identifier "{good}" ] .',
            True,
            True,
        ),
        (
            "valid-package",
            f'ex:p a sacm:AssuranceCasePackage ; earl:result [ a earl:TestResult ; earl:outcome earl:passed ; dcterms:identifier "{good}" ] .',
            True,
            True,
        ),
        (
            "failed-package",
            f'ex:p a sacm:AssuranceCasePackage ; earl:result [ a earl:TestResult ; earl:outcome earl:failed ; dcterms:identifier "{good}" ] .',
            False,
            True,
        ),
        (
            "refused-cantTell",
            f'ex:c a earl:Assertion ; earl:result [ a earl:TestResult ; earl:outcome earl:cantTell ; dcterms:identifier "{good}" ] .',
            False,
            True,
        ),
        (
            "missing-outcome",
            f'ex:c a earl:Assertion ; earl:result [ a earl:TestResult ; dcterms:identifier "{good}" ] .',
            False,
            True,
        ),
        (
            "missing-digest",
            "ex:c a earl:Assertion ; earl:result [ a earl:TestResult ; earl:outcome earl:passed ] .",
            True,
            False,
        ),
        (
            "iri-digest",
            "ex:c a earl:Assertion ; earl:result [ a earl:TestResult ; earl:outcome earl:passed ; dcterms:identifier ex:zzz ] .",
            True,
            False,
        ),
        (
            "short-hex",
            'ex:c a earl:Assertion ; earl:result [ a earl:TestResult ; earl:outcome earl:passed ; dcterms:identifier "abc123" ] .',
            True,
            False,
        ),
        (
            "package-missing-digest",
            "ex:p a sacm:AssuranceCasePackage ; earl:result [ a earl:TestResult ; earl:outcome earl:passed ] .",
            True,
            False,
        ),
        (
            "empty-graph",
            "",
            False,
            False,
        ),
    ]
    bad = 0
    prefixes = (
        f"@prefix ct: <{NS}> .\n"
        f"@prefix earl: <{EARL_NS}> .\n"
        f"@prefix sacm: <{SACM_NS}> .\n"
        f"@prefix dcterms: <{DCTERMS_NS}> .\n"
        "@prefix ex: <http://example.org/> .\n"
    )
    for name, body, want_pass, want_seal in cases:
        g = Graph()
        g.parse(data=f"{prefixes}{body}\n", format="turtle")
        gates = run_gates(g)["gates"]
        got = (gates["all-courts-pass"]["pass"], gates["seal-presence"]["pass"])
        ok = got == (want_pass, want_seal)
        print(
            f"{'ok  ' if ok else 'FAIL'} {name}: got={got} want={(want_pass, want_seal)}"
        )
        bad += not ok
    return 1 if bad else 0


def main(argv):
    if len(argv) == 2 and argv[1] == "--selftest":
        return selftest()
    if len(argv) < 2:
        print(__doc__)
        return 2
    g = load(argv[1:])
    report = run_gates(g)
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
