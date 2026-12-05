#!/usr/bin/env python3
"""Validate ontology/public/*.ttl shapes: META (SHACL-SHACL) and DATA (union conformance).

META: the union is meta-validated as a shapes graph against SHACL-SHACL.
DATA: the union (plus optional --data file) is the data graph AND the shapes graph, inference
none, so sh:targetNode shapes see their real triples.

Severity-aware: DATA prints VIOLATION/WARNING/INFO per sh:resultSeverity; only META failure or
an sh:Violation exits 1 (--strict-warnings also fails on Warning/Info).

Exit: 0 ok, 1 META or DATA failed, 2 pyshacl/rdflib missing, 3 no ttl files,
4 unparsable ttl file or missing --data file.
"""
import argparse
import sys
from pathlib import Path

DEFAULT_DIR = Path(__file__).resolve().parent.parent / "ontology" / "public"


FOCUS_QUERY = """
PREFIX sh: <http://www.w3.org/ns/shacl#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT (COUNT(DISTINCT ?n) AS ?c) WHERE {
  { ?shape sh:targetNode ?n }
  UNION { ?shape sh:targetClass ?k . ?n rdf:type/rdfs:subClassOf* ?k }
  UNION { ?shape sh:targetSubjectsOf ?p . ?n ?p ?x }
  UNION { ?shape sh:targetObjectsOf ?p . ?x ?p ?n }
  UNION { ?shape a rdfs:Class . ?n rdf:type/rdfs:subClassOf* ?shape }
}
"""


def focus_report(data, shape_files):
    """Print `DATA: VACUOUS shape=<label> file=<f>` for each NodeShape with zero focus nodes.

    Returns the list of vacuous shape labels. Targets are counted by SPARQL over the data graph.
    """
    from rdflib import RDF, BNode, Namespace

    sh = Namespace("http://www.w3.org/ns/shacl#")
    vacuous = []
    shapes = sorted(set(data.subjects(RDF.type, sh.NodeShape)), key=str)
    for shp in shapes:
        rows = list(data.query(FOCUS_QUERY, initBindings={"shape": shp}))
        count = int(rows[0][0]) if rows else 0
        if count == 0:
            label = "[blank]" if isinstance(shp, BNode) else shp.n3()
            vacuous.append(label)
            print(f"DATA: VACUOUS shape={label} file={shape_files.get(shp, '?')}")
    print(f"focus: shapes={len(shapes)} vacuous={len(vacuous)}")
    return vacuous


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--dir", default=str(DEFAULT_DIR), help="directory of *.ttl files")
    ap.add_argument("--data", default=None, help="extra data graph merged into the data graph")
    ap.add_argument(
        "--strict-warnings",
        action="store_true",
        help="treat sh:Warning/sh:Info results as failures (default: only sh:Violation fails)",
    )
    ap.add_argument(
        "--strict-vacuous",
        action="store_true",
        help="fail when any sh:NodeShape has zero focus nodes in the data graph (default: INFO)",
    )
    args = ap.parse_args(argv)

    try:
        from rdflib import RDF, Graph, Namespace
        import pyshacl
    except ImportError as exc:
        print(f"MISSING DEPENDENCY: {exc}", file=sys.stderr)
        return 2

    SH = Namespace("http://www.w3.org/ns/shacl#")
    d = Path(args.dir)
    files = sorted(d.glob("*.ttl")) if d.is_dir() else []
    if not files:
        print(f"NO TTL FILES in {d}", file=sys.stderr)
        return 3

    union = Graph()
    shape_files = {}
    for f in files:
        g = Graph()
        try:
            g.parse(str(f), format="turtle")
        except Exception as exc:
            print(f"PARSE-ERROR {f}: {exc}", file=sys.stderr)
            return 4
        for shp in g.subjects(RDF.type, SH.NodeShape):
            shape_files.setdefault(shp, f.name)
        n_node = len(set(g.subjects(RDF.type, SH.NodeShape)))
        n_prop = len(set(g.objects(None, SH.property)))
        print(f"{f.name}: sh:NodeShape={n_node} sh:property={n_prop}")
        union += g

    if args.data and not Path(args.data).is_file():
        print(f"MISSING DATA FILE: {args.data}", file=sys.stderr)
        return 4

    failed = False

    # META: pyshacl raises on a shapes graph that violates SHACL-SHACL before it touches data,
    # so a returned tuple means the shapes are well-formed; its data verdict is ignored here
    # (the data graph is empty, which would falsely fire sh:targetNode shapes).
    try:
        pyshacl.validate(data_graph=Graph(), shacl_graph=union, meta_shacl=True, inference="none")
        print("META: PASSED")
    except Exception as exc:  # ValidationFailure/ShapeLoadError/ReportableRuntimeError
        print(f"META: FAILED {type(exc).__name__}: {exc}")
        failed = True

    # DATA: union is both data and shapes.
    try:
        data = Graph()
        data += union
        if args.data:
            data.parse(args.data)
        vacuous = focus_report(data, shape_files)
        if vacuous and args.strict_vacuous:
            print(f"DATA: FAILED (--strict-vacuous: {len(vacuous)} vacuous shape(s))")
            failed = True
        result = pyshacl.validate(data, shacl_graph=union, inference="none", advanced=True)
        if not isinstance(result, tuple):
            print(f"DATA: FAILED {result}")
            failed = True
        else:
            conforms, rgraph, text = result
            if conforms:
                print("DATA: PASSED")
            else:
                n_viol = n_warn = n_info = 0
                if isinstance(rgraph, Graph):
                    for r in rgraph.subjects(RDF.type, SH.ValidationResult):
                        sev = rgraph.value(r, SH.resultSeverity)
                        if sev == SH.Warning:
                            label = "WARNING"
                            n_warn += 1
                        elif sev == SH.Info:
                            label = "INFO"
                            n_info += 1
                        else:  # sh:Violation or unknown severity: fail closed
                            label = "VIOLATION"
                            n_viol += 1
                        print(
                            f"DATA: {label} focusNode={rgraph.value(r, SH.focusNode)} "
                            f"message={rgraph.value(r, SH.resultMessage)}"
                        )
                else:
                    n_viol = 1  # non-conformant with no parsable report: fail closed
                if n_viol:
                    print("DATA: FAILED")
                    if text:
                        print(text)
                    failed = True
                else:
                    print("DATA: PASSED (no sh:Violation)")
                print(f"warnings: {n_warn + n_info}")
                if (n_warn or n_info) and args.strict_warnings and not n_viol:
                    print("DATA: FAILED (--strict-warnings)")
                    failed = True
    except Exception as exc:
        print(f"DATA: FAILED {type(exc).__name__}: {exc}")
        failed = True

    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
