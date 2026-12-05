import subprocess
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "shacl_validate_public.py"

PREFIX = """@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
"""

GOOD = PREFIX + """
ex:PersonShape a sh:NodeShape ;
  sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] .
"""

BAD = PREFIX + """
ex:PersonShape a sh:NodeShape ;
  sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount "x" ] .
"""


def run(*args):
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args], capture_output=True, text=True
    )


def test_valid_shapes_pass(tmp_path):
    (tmp_path / "a.ttl").write_text(GOOD)
    r = run("--dir", str(tmp_path))
    assert r.returncode == 0, r.stdout + r.stderr
    assert "a.ttl: sh:NodeShape=1 sh:property=1" in r.stdout


def test_bad_datatype_fails_meta(tmp_path):
    (tmp_path / "a.ttl").write_text(BAD)
    r = run("--dir", str(tmp_path))
    assert r.returncode == 1, r.stdout + r.stderr


def test_data_mode(tmp_path):
    (tmp_path / "a.ttl").write_text(GOOD)
    ok = tmp_path / "ok.data"
    ok.write_text(PREFIX + 'ex:alice a ex:Person ; ex:name "Alice" .\n')
    bad = tmp_path / "bad.data"
    bad.write_text(PREFIX + "ex:bob a ex:Person .\n")
    shapes = tmp_path / "shapes"
    shapes.mkdir()
    (tmp_path / "a.ttl").rename(shapes / "a.ttl")
    r = run("--dir", str(shapes), "--data", str(ok))
    assert r.returncode == 0, r.stdout + r.stderr
    r = run("--dir", str(shapes), "--data", str(bad))
    assert r.returncode == 1
    assert "bob" in r.stdout


TARGET_NODE_SHAPE = PREFIX + """
ex:AliceShape a sh:NodeShape ;
  sh:targetNode ex:alice ;
  sh:property [ sh:path ex:name ; sh:qualifiedValueShape [ sh:datatype xsd:string ] ;
                sh:qualifiedMinCount 1 ] .
"""


def test_target_node_with_data_in_union_conforms(tmp_path):
    (tmp_path / "a.ttl").write_text(TARGET_NODE_SHAPE + 'ex:alice ex:name "Alice" .\n')
    r = run("--dir", str(tmp_path))
    assert r.returncode == 0, r.stdout + r.stderr
    assert "META: PASSED" in r.stdout and "DATA: PASSED" in r.stdout


def test_target_node_without_data_violates(tmp_path):
    (tmp_path / "a.ttl").write_text(TARGET_NODE_SHAPE + "ex:alice a ex:Person .\n")
    r = run("--dir", str(tmp_path))
    assert r.returncode == 1, r.stdout + r.stderr
    assert "META: PASSED" in r.stdout and "DATA: FAILED" in r.stdout


def test_target_node_data_file_supplies_triples(tmp_path):
    shapes = tmp_path / "shapes"
    shapes.mkdir()
    (shapes / "a.ttl").write_text(TARGET_NODE_SHAPE)
    data = tmp_path / "d.data"
    data.write_text(PREFIX + 'ex:alice ex:name "Alice" .\n')
    r = run("--dir", str(shapes), "--data", str(data))
    assert r.returncode == 0, r.stdout + r.stderr


def test_malformed_shapes_exit_1_no_traceback(tmp_path):
    (tmp_path / "a.ttl").write_text(
        PREFIX
        + 'ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ; sh:property "oops" .\n'
    )
    r = run("--dir", str(tmp_path))
    assert r.returncode == 1, r.stdout + r.stderr
    assert (r.stdout + r.stderr).strip()
    assert "Traceback" not in r.stdout + r.stderr


def _sev_shape(sev):
    return PREFIX + f"""
ex:PersonShape a sh:NodeShape ;
  sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:severity {sev} ] .
ex:bob a ex:Person .
"""


def test_warning_severity_rc0(tmp_path):
    (tmp_path / "a.ttl").write_text(_sev_shape("sh:Warning"))
    r = run("--dir", str(tmp_path))
    assert r.returncode == 0, r.stdout + r.stderr
    assert "DATA: WARNING" in r.stdout
    assert "DATA: VIOLATION" not in r.stdout
    assert "warnings: 1" in r.stdout


def test_warning_severity_strict_rc1(tmp_path):
    (tmp_path / "a.ttl").write_text(_sev_shape("sh:Warning"))
    r = run("--dir", str(tmp_path), "--strict-warnings")
    assert r.returncode == 1, r.stdout + r.stderr
    assert "DATA: WARNING" in r.stdout


def test_violation_severity_rc1(tmp_path):
    (tmp_path / "a.ttl").write_text(_sev_shape("sh:Violation"))
    r = run("--dir", str(tmp_path))
    assert r.returncode == 1, r.stdout + r.stderr
    assert "DATA: VIOLATION" in r.stdout


def test_info_severity_rc0(tmp_path):
    (tmp_path / "a.ttl").write_text(_sev_shape("sh:Info"))
    r = run("--dir", str(tmp_path))
    assert r.returncode == 0, r.stdout + r.stderr
    assert "DATA: INFO" in r.stdout


def test_vacuous_shape_reported_info_by_default_fails_strict(tmp_path):
    (tmp_path / "a.ttl").write_text(GOOD)  # targetClass ex:Person, no Person instance
    r = run("--dir", str(tmp_path))
    assert r.returncode == 0, r.stdout + r.stderr
    assert "DATA: VACUOUS shape=" in r.stdout and "file=a.ttl" in r.stdout
    assert "vacuous=1" in r.stdout
    r = run("--dir", str(tmp_path), "--strict-vacuous")
    assert r.returncode == 1, r.stdout + r.stderr


def test_non_vacuous_shape_not_reported(tmp_path):
    (tmp_path / "a.ttl").write_text(GOOD + 'ex:alice a ex:Person ; ex:name "Alice" .\n')
    r = run("--dir", str(tmp_path), "--strict-vacuous")
    assert r.returncode == 0, r.stdout + r.stderr
    assert "VACUOUS" not in r.stdout
    assert "vacuous=0" in r.stdout


def test_focus_counts_each_target_kind(tmp_path):
    body = PREFIX + """
ex:S1 a sh:NodeShape ; sh:targetNode ex:n1 .
ex:S2 a sh:NodeShape ; sh:targetSubjectsOf ex:p .
ex:S3 a sh:NodeShape ; sh:targetObjectsOf ex:q .
ex:S4 a sh:NodeShape ; sh:targetSubjectsOf ex:absent .
ex:S5 a sh:NodeShape ; sh:targetClass ex:Sub .
ex:Sub <http://www.w3.org/2000/01/rdf-schema#subClassOf> ex:Base .
ex:S6 a sh:NodeShape ; sh:targetClass ex:Base .
ex:s ex:p ex:o .
ex:s2 ex:q ex:o2 .
ex:i a ex:Sub .
"""
    (tmp_path / "a.ttl").write_text(body)
    r = run("--dir", str(tmp_path))
    assert r.returncode == 0, r.stdout + r.stderr
    vac = [ln for ln in r.stdout.splitlines() if "DATA: VACUOUS" in ln]
    assert len(vac) == 1, vac
    assert "example.org/S4" in vac[0]
    assert "vacuous=1" in r.stdout


def test_blank_shape_vacuous_labelled(tmp_path):
    (tmp_path / "a.ttl").write_text(
        PREFIX + "[] a sh:NodeShape ; sh:targetClass ex:Nobody .\n"
    )
    r = run("--dir", str(tmp_path))
    assert r.returncode == 0, r.stdout + r.stderr
    assert "DATA: VACUOUS shape=[blank]" in r.stdout


def test_unparsable_ttl_exit_4(tmp_path):
    (tmp_path / "a.ttl").write_text("this is not turtle {{{\n")
    r = run("--dir", str(tmp_path))
    assert r.returncode == 4, r.stdout + r.stderr
    assert "PARSE-ERROR" in r.stderr
    assert "Traceback" not in r.stdout + r.stderr


def test_missing_data_file_exit_4(tmp_path):
    (tmp_path / "a.ttl").write_text(GOOD)
    r = run("--dir", str(tmp_path), "--data", str(tmp_path / "absent.data"))
    assert r.returncode == 4, r.stdout + r.stderr
    assert "MISSING DATA FILE" in r.stderr


def test_dir_without_ttl_but_other_files_exit_3(tmp_path):
    (tmp_path / "a.txt").write_text(GOOD)
    assert run("--dir", str(tmp_path)).returncode == 3


def test_missing_dir_exit_3(tmp_path):
    r = run("--dir", str(tmp_path / "nope"))
    assert r.returncode == 3
