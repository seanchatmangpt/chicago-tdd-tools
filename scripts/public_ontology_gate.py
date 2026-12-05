#!/usr/bin/env python3
# pyright: reportMissingImports=false
"""Zero-private-namespaces gate over ontology/public/*.ttl.

Allowed namespaces come from 00-registry.ttl (rdfs:seeAlso / owl:imports) plus a core set.
Exit codes: 0 pass, 1 violations, 2 rdflib/ontology dir/registry missing or < 20 namespaces,
3 zero ttl files.
"""
import argparse
import re
import sys
from pathlib import Path

try:
    from rdflib import BNode, Graph, Literal, URIRef  # type: ignore[import-not-found]
    from rdflib.namespace import OWL, RDF, RDFS, SH  # type: ignore[import-not-found]
except ImportError as exc:  # never fake-pass
    print(f"public_ontology_gate: rdflib unavailable (install rdflib): {exc}", file=sys.stderr)
    sys.exit(2)

# W3C meta vocabularies declared in 00-registry.ttl header (rdf, rdfs, owl, xsd, dcterms, sh).
CORE = (
    "http://www.w3.org/1999/02/22-rdf-syntax-ns#",
    "http://www.w3.org/2000/01/rdf-schema#",
    "http://www.w3.org/2002/07/owl#",
    "http://www.w3.org/2001/XMLSchema#",
    "http://purl.org/dc/terms/",
    "http://www.w3.org/ns/shacl#",
)
SCHEMES = ("ni:///", "did:key:")
MIN_REGISTRY = 20
PRIVATE_LOOKING = re.compile(r"(ctt|example|localhost|127\.0\.0\.1|urn:ctt)", re.IGNORECASE)


def load_registry(path):
    """Return the set of namespace IRIs listed in the registry file, or None if absent."""
    if not path.is_file():
        return None
    g = Graph()
    g.parse(str(path), format="turtle")
    found = set()
    for pred in (RDFS.seeAlso, OWL.imports):
        for o in g.objects(None, pred):
            if isinstance(o, URIRef):
                found.add(str(o))
    return found


def lawful(iri, allowed):
    return str(iri).startswith(allowed)


def strip_one(iri):
    """Strip exactly one trailing '#' or '/'."""
    s = str(iri)
    return s[:-1] if s.endswith(("#", "/")) else s


def namespace_of(iri):
    s = str(iri)
    for sep in ("#", "/"):
        i = s.rfind(sep)
        if i > s.find("://") + 2:
            return s[: i + 1]
    return s


def check_graph(g, allowed):
    """Return (private_terms:set[(term, ns)], missing_order:list[str])."""
    terms = set()
    bad_imports = set()
    base_set = {strip_one(a) for a in allowed if not a.startswith(SCHEMES)}

    def add(t):
        if isinstance(t, URIRef):
            terms.add(t)
        elif isinstance(t, Literal) and t.datatype is not None:
            terms.add(t.datatype)

    for s, p, o in g:
        add(s)
        add(p)
        if p in (OWL.imports, OWL.versionIRI) and isinstance(o, URIRef):
            # Import objects are checked by exact base-IRI equality, not term prefix.
            iri = str(o)
            if not (lawful(iri, SCHEMES) or lawful(iri, allowed) or strip_one(iri) in base_set):
                bad_imports.add((iri, namespace_of(iri)))
        else:
            add(o)
    bad = {(str(t), namespace_of(t)) for t in terms if not lawful(t, allowed)}
    bad |= bad_imports

    missing = []
    for shape in g.subjects(RDF.type, SH.NodeShape):
        for prop in g.objects(shape, SH.property):
            if g.value(prop, SH.order) is None:
                label = prop.n3() if not isinstance(prop, BNode) else "[blank]"
                missing.append(f"{shape.n3()} -> {label}")
    return bad, missing


QUERY_PREDICATES = tuple(
    URIRef(str(SH) + n) for n in ("select", "ask", "construct", "update")
)
SH_NAMESPACE = URIRef(str(SH) + "namespace")
SCHEME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.\-]*:")
IRIREF_RE = re.compile(r"<([^<>\"{}|^`\\\s]*)>")
# Predicates whose URI object is used as a class / property (a "position" for --strict-ni).
POSITION_OBJECT_PREDICATES = (
    RDF.type,
    URIRef(str(SH) + "targetClass"),
    URIRef(str(SH) + "class"),
    URIRef(str(SH) + "path"),
    URIRef(str(SH) + "targetSubjectsOf"),
    URIRef(str(SH) + "targetObjectsOf"),
)


def iri_is_lawful(iri, allowed):
    base_set = {strip_one(a) for a in allowed if not a.startswith(SCHEMES)}
    return lawful(iri, SCHEMES) or lawful(iri, allowed) or strip_one(iri) in base_set


def check_literals(g, allowed):
    """Scan SPARQL strings, sh:namespace values and rdfs:comment text for private IRIs.

    Returns a set of (iri, predicate_n3).
    """
    found = set()
    for p, o in g.predicate_objects():
        if not isinstance(o, Literal):
            continue
        if p in QUERY_PREDICATES or p == RDFS.comment:
            for m in IRIREF_RE.finditer(str(o)):
                iri = m.group(1)
                if SCHEME_RE.match(iri) and not iri_is_lawful(iri, allowed):
                    found.add((iri, p.n3()))
        elif p == SH_NAMESPACE:
            iri = str(o).strip()
            if not iri_is_lawful(iri, allowed):
                found.add((iri, p.n3()))
    return found


def ni_positions(g):
    """Return {(iri, position)} for ni: IRIs in predicate or class/path-object position."""
    out = set()
    for p, o in g.predicate_objects():
        if isinstance(p, URIRef) and str(p).startswith("ni:"):
            out.add((str(p), "predicate"))
        if p in POSITION_OBJECT_PREDICATES and isinstance(o, URIRef) and str(o).startswith("ni:"):
            out.add((str(o), "class-or-path"))
    return out


def load_ni_allow(path):
    """Allowlist lines: exact IRI, or a prefix ending in '*'. '#' comments, blanks skipped."""
    exact, prefixes = set(), []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if line.endswith("*"):
            prefixes.append(line[:-1])
        else:
            exact.add(line)
    return exact, tuple(prefixes)


def ni_allowed(iri, exact, prefixes):
    return iri in exact or iri.startswith(prefixes)


def property_shapes_without_order(g):
    """Every object of sh:property (named or blank, at any nesting depth) lacking sh:order."""
    out = []
    for parent, prop in g.subject_objects(SH.property):
        if g.value(prop, SH.order) is None:
            label = "[blank]" if isinstance(prop, BNode) else prop.n3()
            out.append(f"{parent.n3()} -> {label}")
    return sorted(set(out))


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", default=None, help="ontology/public dir")
    ap.add_argument("--warn", action="store_true", help="sh:order gaps warn, not fail")
    ap.add_argument(
        "--strict-ni",
        action="store_true",
        help="refuse ni: IRIs in predicate/class/path position unless in the allowlist",
    )
    ap.add_argument("--ni-allow", default=None, help="allowlist file (default <dir>/ni-classes.allow)")
    ap.add_argument(
        "--emit-ni-allow", action="store_true", help="print ni: IRIs found in positions and exit 0"
    )
    ap.add_argument(
        "--strict-order",
        action="store_true",
        help="sh:order missing on any sh:property object (incl. nested blank nodes) fails",
    )
    args = ap.parse_args(argv)

    d = Path(args.dir) if args.dir else Path(__file__).resolve().parent.parent / "ontology" / "public"
    if not d.is_dir():
        print(f"public_ontology_gate: missing directory {d}", file=sys.stderr)
        return 2
    files = sorted(d.glob("*.ttl"))
    if not files:
        print(f"public_ontology_gate: zero ttl files in {d}", file=sys.stderr)
        return 3

    try:
        registry = load_registry(d / "00-registry.ttl")
    except Exception as exc:
        print(f"public_ontology_gate: registry parse error: {exc}", file=sys.stderr)
        return 2
    if registry is None:
        print(f"public_ontology_gate: 00-registry.ttl absent in {d}", file=sys.stderr)
        return 2
    if len(registry) < MIN_REGISTRY:
        print(
            f"public_ontology_gate: registry lists {len(registry)} namespaces (< {MIN_REGISTRY})",
            file=sys.stderr,
        )
        return 2
    private = sorted(ns for ns in registry if PRIVATE_LOOKING.search(ns))
    if private:
        print(
            f"public_ontology_gate: registry self-authority violation, private-looking "
            f"namespaces: {private}",
            file=sys.stderr,
        )
        return 2
    allowed = tuple(sorted(registry)) + CORE + SCHEMES

    allow_path = Path(args.ni_allow) if args.ni_allow else d / "ni-classes.allow"
    ni_exact, ni_prefixes = set(), ()
    if args.strict_ni and not args.emit_ni_allow:
        if not allow_path.is_file():
            print(f"public_ontology_gate: --strict-ni allowlist absent: {allow_path}", file=sys.stderr)
            return 2
        ni_exact, ni_prefixes = load_ni_allow(allow_path)

    if args.emit_ni_allow:
        found = set()
        for f in files:
            g = Graph()
            try:
                g.parse(str(f), format="turtle")
            except Exception as exc:
                print(f"public_ontology_gate: PARSE-ERROR {f}: {exc}", file=sys.stderr)
                return 1
            found |= {pair[0] for pair in ni_positions(g)}
        for iri in sorted(found):
            print(iri)
        return 0

    failed = False
    todo = 0
    for f in files:
        text = f.read_text(encoding="utf-8")
        todo += text.count("VERIFY-AGAINST-SPEC")
        g = Graph()
        try:
            g.parse(str(f), format="turtle")
        except Exception as exc:
            print(f"PARSE-ERROR {f}: {exc}")
            failed = True
            continue
        bad, missing = check_graph(g, allowed)
        for term, ns in sorted(bad):
            print(f"PRIVATE-NAMESPACE {f} term={term} namespace={ns}")
            failed = True
        for m in missing:
            tag = "WARN" if args.warn else "MISSING-sh:order"
            print(f"{tag} {f} {m} lacks sh:order")
            if not args.warn:
                failed = True
        for iri, pred in sorted(check_literals(g, allowed)):
            print(f"PRIVATE-LITERAL-IRI {f} iri={iri} in={pred}")
            failed = True
        reported = set(missing)
        for m in property_shapes_without_order(g):
            if m in reported:
                continue
            if args.strict_order:
                print(f"MISSING-sh:order-strict {f} {m} lacks sh:order")
                failed = True
            else:
                print(f"WARN-ORDER {f} {m} lacks sh:order")
        if args.strict_ni:
            for iri, pos in sorted(ni_positions(g)):
                if not ni_allowed(iri, ni_exact, ni_prefixes):
                    print(f"NI-NOT-ALLOWED {f} iri={iri} position={pos}")
                    failed = True
    print(f"VERIFY-AGAINST-SPEC count: {todo}")
    print(f"files: {len(files)} result: {'FAIL' if failed else 'PASS'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
