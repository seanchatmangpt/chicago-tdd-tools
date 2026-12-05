import subprocess
import sys
from pathlib import Path

GATE = Path(__file__).resolve().parent / "public_ontology_gate.py"

# 21 registered namespaces (>= the gate's 20 floor); prov and time are among them.
NAMESPACES = ["http://www.w3.org/ns/prov#", "http://www.w3.org/2006/time#"] + [
    f"https://vocab.registered.org/ns{i}/" for i in range(19)
]

SUBJ = "<ni:///blake3;abc123>"


def registry_ttl(namespaces):
    imports = " ,\n    ".join(f"<{n}>" for n in namespaces)
    return (
        "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n"
        "[] a owl:Ontology ;\n"
        f"  owl:imports\n    {imports} .\n"
    )


CLEAN = f"""@prefix prov: <http://www.w3.org/ns/prov#> .
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
{SUBJ} a prov:Entity ; rdfs:label "e"^^xsd:string ;
  owl:imports <http://www.w3.org/2006/time>, <http://www.w3.org/ns/prov#> .
<did:key:z6Mk> a prov:Agent .
[] a sh:NodeShape ; sh:targetNode {SUBJ} ; sh:hasValue prov:Entity .
"""

DIRTY = f"""{SUBJ} a <http://example.com/x> .
"""

NO_ORDER = f"""@prefix prov: <http://www.w3.org/ns/prov#> .
@prefix sh: <http://www.w3.org/ns/shacl#> .
{SUBJ} a sh:NodeShape ;
  sh:targetClass prov:Entity ;
  sh:property [ sh:path prov:value ] .
"""


def with_registry(d, namespaces=NAMESPACES):
    (d / "00-registry.ttl").write_text(registry_ttl(namespaces))


def run(d, *extra):
    return subprocess.run(
        [sys.executable, str(GATE), "--dir", str(d), *extra],
        capture_output=True, text=True,
    )


def check_fails(tmp_path, body, needle):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(body)
    r = run(tmp_path)
    assert r.returncode == 1, r.stdout + r.stderr
    assert needle in r.stdout


def test_clean_passes(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(CLEAN)
    r = run(tmp_path)
    assert r.returncode == 0, r.stdout + r.stderr


def test_registered_namespace_passes_and_unregistered_fails(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "ok.ttl").write_text(f"{SUBJ} a <https://vocab.registered.org/ns3/Thing> .\n")
    assert run(tmp_path).returncode == 0
    (tmp_path / "bad.ttl").write_text(f"{SUBJ} a <https://schema.org/Thing> .\n")
    r = run(tmp_path)
    assert r.returncode == 1
    assert "https://schema.org/" in r.stdout
    assert "bad.ttl" in r.stdout


def test_namespace_missing_from_temp_registry_fails(tmp_path):
    with_registry(tmp_path, NAMESPACES[:-1])  # drop ns18
    (tmp_path / "a.ttl").write_text(f"{SUBJ} a <https://vocab.registered.org/ns18/Thing> .\n")
    r = run(tmp_path)
    assert r.returncode == 1
    assert "https://vocab.registered.org/ns18/" in r.stdout


def test_registry_absent_exits_2(tmp_path):
    (tmp_path / "a.ttl").write_text(CLEAN)
    assert run(tmp_path).returncode == 2


def test_registry_too_small_exits_2(tmp_path):
    with_registry(tmp_path, NAMESPACES[:5])
    (tmp_path / "a.ttl").write_text(CLEAN)
    assert run(tmp_path).returncode == 2


def test_private_looking_registry_entry_exits_2(tmp_path):
    for bad in (
        "https://example.org/ns/",
        "http://localhost/ns/",
        "urn:ctt:ns:",
        "https://ctt.dev/ns/",
    ):
        with_registry(tmp_path, NAMESPACES + [bad])
        (tmp_path / "a.ttl").write_text(CLEAN)
        r = run(tmp_path)
        assert r.returncode == 2, (bad, r.stdout + r.stderr)


def test_private_class_fails(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(DIRTY)
    r = run(tmp_path)
    assert r.returncode == 1
    assert "http://example.com/x" in r.stdout
    assert "a.ttl" in r.stdout


def test_evil_target_node_fails(tmp_path):
    check_fails(
        tmp_path,
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n"
        "[] a sh:NodeShape ; sh:targetNode <https://evil.example/x> ; "
        "sh:hasValue <ni:///y> .\n",
        "https://evil.example/x",
    )


def test_has_value_private_iri_fails(tmp_path):
    check_fails(
        tmp_path,
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n"
        "[] a sh:NodeShape ; sh:hasValue <urn:ctt:y> .\n",
        "urn:ctt:y",
    )


def test_rdf_list_member_private_fails(tmp_path):
    check_fails(
        tmp_path,
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n"
        "[] a sh:NodeShape ; sh:in ( <ni:///ok> <https://evil.example/m> ) .\n",
        "https://evil.example/m",
    )


def test_owl_imports_private_fails(tmp_path):
    check_fails(
        tmp_path,
        "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n"
        f"{SUBJ} owl:imports <https://evil.example/onto> .\n",
        "https://evil.example/onto",
    )


def test_owl_imports_unlisted_public_fails(tmp_path):
    check_fails(
        tmp_path,
        "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n"
        f"{SUBJ} owl:imports <http://www.w3.org/ns/org> .\n",
        "http://www.w3.org/ns/org",
    )


def test_owl_imports_base_iri_of_registered_namespace_passes(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(
        "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n"
        f"{SUBJ} owl:imports <http://www.w3.org/2006/time>, <http://www.w3.org/2006/time#>, "
        "<http://www.w3.org/ns/prov> .\n"
    )
    r = run(tmp_path)
    assert r.returncode == 0, r.stdout + r.stderr


def test_owl_imports_parent_path_of_registered_namespace_fails(tmp_path):
    check_fails(
        tmp_path,
        "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n"
        f"{SUBJ} owl:imports <http://www.w3.org/2006/> .\n",
        "http://www.w3.org/2006/",
    )


def test_urn_uuid_predicate_fails(tmp_path):
    check_fails(
        tmp_path,
        f"{SUBJ} <urn:uuid:123e4567-e89b-12d3-a456-426614174000> {SUBJ} .\n",
        "urn:uuid:123e4567",
    )


def test_urn_uuid_subject_fails(tmp_path):
    check_fails(
        tmp_path,
        "<urn:uuid:123e4567-e89b-12d3-a456-426614174000> a "
        "<http://www.w3.org/ns/prov#Entity> .\n",
        "urn:uuid:123e4567",
    )


def test_private_datatype_fails(tmp_path):
    check_fails(
        tmp_path,
        f'{SUBJ} <http://www.w3.org/2000/01/rdf-schema#label> "x"^^<https://evil.example/dt> .\n',
        "https://evil.example/dt",
    )


def test_skos_not_registered_fails(tmp_path):
    check_fails(
        tmp_path,
        f"{SUBJ} <http://www.w3.org/2004/02/skos/core#prefLabel> {SUBJ} .\n",
        "skos/core#",
    )


def test_missing_dir_exits_2(tmp_path):
    assert run(tmp_path / "nope").returncode == 2


def test_empty_dir_exits_3(tmp_path):
    assert run(tmp_path).returncode == 3


def test_missing_order_fails_but_warns_in_warn_mode(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(NO_ORDER)
    assert run(tmp_path).returncode == 1
    r = run(tmp_path, "--warn")
    assert r.returncode == 0
    assert "WARN" in r.stdout


SH_PFX = "@prefix sh: <http://www.w3.org/ns/shacl#> .\n"
RDFS_PFX = "@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n"


def test_private_iri_in_sparql_select_fails(tmp_path):
    check_fails(
        tmp_path,
        SH_PFX
        + '[] a sh:SPARQLConstraint ; sh:select "SELECT $this WHERE { $this <urn:ctt:p> ?o }" .\n',
        "urn:ctt:p",
    )


def test_private_prefix_decl_in_sparql_ask_fails(tmp_path):
    check_fails(
        tmp_path,
        SH_PFX + '[] sh:ask "PREFIX c: <https://evil.example/ns#> ASK { ?s c:x ?o }" .\n',
        "https://evil.example/ns#",
    )


def test_private_iri_in_sparql_construct_and_update_fails(tmp_path):
    check_fails(
        tmp_path,
        SH_PFX + '[] sh:construct "CONSTRUCT { ?s <urn:ctt:c> ?o } WHERE { ?s ?p ?o }" .\n',
        "urn:ctt:c",
    )
    check_fails(
        tmp_path,
        SH_PFX + '[] sh:update "INSERT DATA { <urn:ctt:u> <urn:ctt:u> <urn:ctt:u> }" .\n',
        "urn:ctt:u",
    )


def test_lawful_sparql_iris_pass_and_comparison_not_misread(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(
        SH_PFX
        + '[] sh:select "SELECT ?x WHERE { ?x <http://www.w3.org/ns/prov#value> ?v '
        + 'FILTER(?v < 5 && ?v > 1) . ?x a <ni:///blake3;abc> }" .\n'
    )
    r = run(tmp_path)
    assert r.returncode == 0, r.stdout + r.stderr


def test_private_sh_namespace_literal_fails(tmp_path):
    check_fails(
        tmp_path,
        SH_PFX
        + "@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n"
        + '[] sh:prefix "c" ; sh:namespace "urn:ctt:"^^xsd:anyURI .\n',
        "urn:ctt:",
    )


def test_private_iri_in_rdfs_comment_fails(tmp_path):
    check_fails(
        tmp_path,
        RDFS_PFX + f'{SUBJ} rdfs:comment "see <https://evil.example/doc> for more" .\n',
        "https://evil.example/doc",
    )


NI_POS = (
    SH_PFX
    + "@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n"
    + "<ni:///blake3;PLACEHOLDER-new-shape> a sh:NodeShape ;\n"
    + "  sh:targetClass <ni:///blake3;PLACEHOLDER-new-class> ;\n"
    + "  sh:property [ sh:path <ni:///blake3;PLACEHOLDER-new-path> ; sh:order 1 ] .\n"
)


def test_ni_positions_default_passes_strict_without_allowlist_exits_2(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(NI_POS)
    assert run(tmp_path).returncode == 0
    assert run(tmp_path, "--strict-ni").returncode == 2


def test_strict_ni_refuses_unlisted_and_accepts_listed(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(NI_POS)
    allow = tmp_path / "ni-classes.allow"
    allow.write_text("# seed\nni:///blake3;PLACEHOLDER-new-class\n")
    r = run(tmp_path, "--strict-ni")
    assert r.returncode == 1, r.stdout + r.stderr
    assert "NI-NOT-ALLOWED" in r.stdout and "PLACEHOLDER-new-path" in r.stdout
    assert "PLACEHOLDER-new-class" not in r.stdout
    allow.write_text(
        "ni:///blake3;PLACEHOLDER-new-class\nni:///blake3;PLACEHOLDER-new-path\n"
    )
    r = run(tmp_path, "--strict-ni")
    assert r.returncode == 0, r.stdout + r.stderr


def test_strict_ni_prefix_wildcard_and_predicate_position(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(f"{SUBJ} <ni:///blake3;PLACEHOLDER-pred-x> {SUBJ} .\n")
    (tmp_path / "ni-classes.allow").write_text("ni:///blake3;PLACEHOLDER-other\n")
    r = run(tmp_path, "--strict-ni")
    assert r.returncode == 1 and "position=predicate" in r.stdout
    (tmp_path / "ni-classes.allow").write_text("ni:///blake3;PLACEHOLDER-pred-*\n")
    assert run(tmp_path, "--strict-ni").returncode == 0


def test_strict_ni_ignores_subject_position(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(CLEAN)
    (tmp_path / "ni-classes.allow").write_text("# empty\n")
    r = run(tmp_path, "--strict-ni")
    assert r.returncode == 0, r.stdout + r.stderr


def test_emit_ni_allow_lists_positions(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(NI_POS)
    r = run(tmp_path, "--emit-ni-allow")
    assert r.returncode == 0
    lines = set(r.stdout.split())
    assert lines == {
        "ni:///blake3;PLACEHOLDER-new-class",
        "ni:///blake3;PLACEHOLDER-new-path",
    }


NESTED_NO_ORDER = (
    SH_PFX
    + "@prefix prov: <http://www.w3.org/ns/prov#> .\n"
    + f"{SUBJ} a sh:NodeShape ; sh:targetClass prov:Entity ;\n"
    + "  sh:property [ sh:path prov:a ; sh:order 1 ;\n"
    + "    sh:or ( [ sh:property [ sh:path prov:b ] ] [ sh:class prov:Agent ] ) ] .\n"
)


def test_nested_property_shape_missing_order_warns_by_default_fails_strict(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(NESTED_NO_ORDER)
    r = run(tmp_path)
    assert r.returncode == 0, r.stdout + r.stderr
    assert "WARN-ORDER" in r.stdout
    r = run(tmp_path, "--strict-order")
    assert r.returncode == 1
    assert "MISSING-sh:order-strict" in r.stdout


def test_nested_property_with_order_clean_under_strict_order(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(NESTED_NO_ORDER.replace("sh:path prov:b ]", "sh:path prov:b ; sh:order 2 ]"))
    r = run(tmp_path, "--strict-order")
    assert r.returncode == 0, r.stdout + r.stderr
    assert "WARN-ORDER" not in r.stdout


def test_unparsable_ttl_fails_exit_1(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text("not turtle {{{\n")
    r = run(tmp_path)
    assert r.returncode == 1, r.stdout + r.stderr
    assert "PARSE-ERROR" in r.stdout


def test_unparsable_registry_exits_2(tmp_path):
    (tmp_path / "00-registry.ttl").write_text("not turtle {{{\n")
    (tmp_path / "a.ttl").write_text(CLEAN)
    r = run(tmp_path)
    assert r.returncode == 2, r.stdout + r.stderr
    assert "registry parse error" in r.stderr


def test_emit_ni_allow_unparsable_exits_1(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text("not turtle {{{\n")
    r = run(tmp_path, "--emit-ni-allow")
    assert r.returncode == 1, r.stdout + r.stderr
    assert "PARSE-ERROR" in r.stderr


def test_strict_ni_allowlist_explicit_missing_path_exits_2(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(NI_POS)
    r = run(tmp_path, "--strict-ni", "--ni-allow", str(tmp_path / "nope.allow"))
    assert r.returncode == 2, r.stdout + r.stderr


def test_todo_count_printed(tmp_path):
    with_registry(tmp_path)
    (tmp_path / "a.ttl").write_text(CLEAN + "# VERIFY-AGAINST-SPEC\n# VERIFY-AGAINST-SPEC\n")
    r = run(tmp_path)
    assert r.returncode == 0
    assert "VERIFY-AGAINST-SPEC count: 2" in r.stdout
