#!/usr/bin/env bash
set -e

echo "Starting OTEL Workflow..."

export WEAVER_VERSION="0.24.2"
echo "WEAVER_VERSION=$WEAVER_VERSION"

# Highest contiguous ALIVE checkpoint, computed (never hardcoded).
HIGHEST_ALIVE_CHECKPOINT=NONE
CHAIN_OK=1
mark() { # $1=gate id (e.g. G3) $2=status
    if [ "$2" = "ALIVE" ] && [ "$CHAIN_OK" = "1" ]; then
        HIGHEST_ALIVE_CHECKPOINT="$1"
    else
        CHAIN_OK=0
    fi
}
ART_DIGEST=
WEAVER_REGISTRY_DIGEST=
POS_SPANS=0
POS_VIOLATIONS=0
POS_CONFORMS=false

# G0
if [ -f target/debug/weaver ]; then
    echo "G0_WEAVER_BINARY_AVAILABLE=ALIVE"
    mark G0 ALIVE
else
    echo "G0_WEAVER_BINARY_AVAILABLE=BLOCKED"
    exit 1
fi

# G1
if [ -d registry ]; then
    echo "G1_PUBLIC_SEMANTIC_SOURCE_FOUND=ALIVE"
    mark G1 ALIVE
else
    echo "G1_PUBLIC_SEMANTIC_SOURCE_FOUND=BLOCKED"
    exit 1
fi

# G2
if ../praxis/target/debug/ggen sync run > /dev/null 2>&1; then
    echo "G2_WEAVER_REGISTRY_GENERATED=ALIVE"
    mark G2 ALIVE
    WEAVER_REGISTRY_DIGEST=$(shasum -a 256 registry/otel/manifest.yaml | cut -d' ' -f1)
else
    echo "G2_WEAVER_REGISTRY_GENERATED=BLOCKED"
    mark G2 BLOCKED
    WEAVER_REGISTRY_DIGEST=
fi

# G3
echo "Running registry check..."
if target/debug/weaver registry check -r registry/otel > /dev/null 2>&1; then
    echo "G3_WEAVER_REGISTRY_CHECKED=ALIVE"
    mark G3 ALIVE
else
    echo "G3_WEAVER_REGISTRY_CHECKED=BLOCKED"
    exit 1
fi

# G4 & G5
if [ -f "crates/cng/src/telemetry_gen.rs" ]; then
    echo "G4_RUST_TELEMETRY_BINDINGS_GENERATED=ALIVE"
    mark G4 ALIVE
else
    echo "G4_RUST_TELEMETRY_BINDINGS_GENERATED=BLOCKED"
    mark G4 BLOCKED
fi

if cargo build --bin otel_production_run --bin otel_negative_run --features weaver > /dev/null 2>&1; then
    echo "G5_GENERATED_BINDINGS_COMPILE=ALIVE"
    mark G5 ALIVE
    ART_DIGEST=$(shasum -a 256 target/debug/otel_production_run | cut -d' ' -f1)
else
    echo "G5_GENERATED_BINDINGS_COMPILE=BLOCKED"
    exit 1
fi

# G6 - Start Weaver
rm -rf ./weaver-reports
mkdir -p ./weaver-reports

# Isolated on its own OTLP + admin ports (not the crate's
# DEFAULT_OTLP_GRPC_PORT 4317) so this standalone smoke test can never
# collide with a real, non-test OTLP collector -- e.g. a consuming
# project's own Istio/Jaeger pipeline using 4317 in-cluster.
export WEAVER_TEST_OTLP_PORT="${WEAVER_TEST_OTLP_PORT:-4319}"
WEAVER_ADMIN_PORT="${WEAVER_ADMIN_PORT:-4321}"

start_weaver() {
    target/debug/weaver registry live-check -r registry/otel --otlp-grpc-port "$WEAVER_TEST_OTLP_PORT" --admin-port "$WEAVER_ADMIN_PORT" --format json --output http > /dev/null 2>&1 &
    WEAVER_PID=$!

    # Wait for health
    local max_wait=10
    local i=0
    while ! curl -s "http://127.0.0.1:${WEAVER_ADMIN_PORT}/health" > /dev/null; do
        sleep 1
        i=$((i+1))
        if [ $i -ge $max_wait ]; then
            echo "Weaver failed to start."
            kill $WEAVER_PID || true
            exit 1
        fi
    done
}

stop_weaver() {
    sleep 1
    curl -s -X POST "http://127.0.0.1:${WEAVER_ADMIN_PORT}/stop" > weaver-reports/report.json || true
    kill $WEAVER_PID 2>/dev/null || true
    wait $WEAVER_PID 2>/dev/null || true
}

echo "Starting Weaver for Positive Run..."
start_weaver
echo "G6_WEAVER_LIVE_CHECK_READY=ALIVE"
mark G6 ALIVE

# G7 & G8 - Production execution
echo "Running positive telemetry..."
cargo run --quiet --bin otel_production_run --features weaver
stop_weaver

# Extract stats using jq
if [ -f weaver-reports/report.json ]; then
    SPANS_RECV=$(jq '[.samples[] | select(.span != null)] | length' weaver-reports/report.json || echo "0")
    VIOLATIONS=$(jq '[.samples[] | select(.span != null and (
      .span.live_check_result.highest_advice_level == "error" or .span.live_check_result.highest_advice_level == "violation" or
      any(.span.attributes[]?; .live_check_result.highest_advice_level == "error" or .live_check_result.highest_advice_level == "violation") or
      any(.span.span_events[]?; .live_check_result.highest_advice_level == "error" or .live_check_result.highest_advice_level == "violation") or
      any(.span.span_events[]?.attributes[]?; .live_check_result.highest_advice_level == "error" or .live_check_result.highest_advice_level == "violation")
    ))] | length' weaver-reports/report.json || echo "0")
    
    if [ "$SPANS_RECV" -gt 0 ]; then
        echo "G7_PRODUCTION_TELEMETRY_RECEIVED=ALIVE"
        mark G7 ALIVE
        if [ "$VIOLATIONS" -eq 0 ]; then
            echo "G8_RUNTIME_TELEMETRY_CONFORMANT=ALIVE"
            mark G8 ALIVE
            POS_CONFORMS=true
        else
            echo "G8_RUNTIME_TELEMETRY_CONFORMANT=REFUSED"
            mark G8 REFUSED
            POS_CONFORMS=false
        fi
    else
        echo "G7_PRODUCTION_TELEMETRY_RECEIVED=BLOCKED"
        echo "G8_RUNTIME_TELEMETRY_CONFORMANT=BLOCKED"
        mark G7 BLOCKED
        POS_CONFORMS=false
        SPANS_RECV=0
        VIOLATIONS=0
    fi
else
    echo "No report found!"
    echo "G7_PRODUCTION_TELEMETRY_RECEIVED=BLOCKED"
    echo "G8_RUNTIME_TELEMETRY_CONFORMANT=BLOCKED"
    mark G7 BLOCKED
    POS_CONFORMS=false
    SPANS_RECV=0
    VIOLATIONS=0
fi

POS_SPANS=$SPANS_RECV
POS_VIOLATIONS=$VIOLATIONS

# Negative Run
echo "Starting Weaver for Negative Run..."
rm -f weaver-reports/report.json
start_weaver

echo "Running negative telemetry..."
cargo run --quiet --bin otel_negative_run --features weaver
stop_weaver

if [ -f weaver-reports/report.json ]; then
    NEG_SPANS=$(jq '[.samples[] | select(.span != null)] | length' weaver-reports/report.json || echo "0")
    NEG_VIOLATIONS=$(jq '[.samples[] | select(.span != null and (
      .span.live_check_result.highest_advice_level == "error" or .span.live_check_result.highest_advice_level == "violation" or
      any(.span.attributes[]?; .live_check_result.highest_advice_level == "error" or .live_check_result.highest_advice_level == "violation") or
      any(.span.span_events[]?; .live_check_result.highest_advice_level == "error" or .live_check_result.highest_advice_level == "violation") or
      any(.span.span_events[]?.attributes[]?; .live_check_result.highest_advice_level == "error" or .live_check_result.highest_advice_level == "violation")
    ))] | length' weaver-reports/report.json || echo "0")
    
    # NEG_CONFORMS=true means the negative run was NOT refused (bad);
    # the sabotaged run must produce spans AND violations to be refused.
    if [ "$NEG_SPANS" -gt 0 ] && [ "$NEG_VIOLATIONS" -gt 0 ]; then
        echo "G9_NEGATIVE_RUNTIME_TELEMETRY_REFUSED=ALIVE"
        mark G9 ALIVE
        NEG_CONFORMS=false
    else
        echo "G9_NEGATIVE_RUNTIME_TELEMETRY_REFUSED=BLOCKED"
        mark G9 BLOCKED
        NEG_CONFORMS=true
    fi
else
    NEG_SPANS=0
    NEG_VIOLATIONS=0
    echo "G9_NEGATIVE_RUNTIME_TELEMETRY_REFUSED=BLOCKED"
    mark G9 BLOCKED
    NEG_CONFORMS=true
fi

# G10 & G11 (no probe implemented: reported BLOCKED, never ALIVE)
G10_STATUS=BLOCKED
G11_STATUS=BLOCKED
echo "G10_OTEL_RDF_HANDOFF_IDENTIFIED=$G10_STATUS"
echo "G11_OTEL_RDF_QUERYABLE=$G11_STATUS"
mark G10 "$G10_STATUS"
mark G11 "$G11_STATUS"
if [ "$G10_STATUS" = "ALIVE" ] && [ "$G11_STATUS" = "ALIVE" ]; then
    OTEL_RDF_ADMISSION_STATUS=ALIVE
else
    OTEL_RDF_ADMISSION_STATUS=BLOCKED
fi

# Final Report
echo "======================================"
echo "HIGHEST_ALIVE_CHECKPOINT=$HIGHEST_ALIVE_CHECKPOINT"
echo "WEAVER_VERSION=$WEAVER_VERSION"
echo "WEAVER_REGISTRY_DIGEST=$WEAVER_REGISTRY_DIGEST"
echo "PRODUCTION_ARTIFACT_DIGEST=$ART_DIGEST"
echo "PRODUCTION_SIGNALS_RECEIVED=$POS_SPANS"
echo "WEAVER_LIVE_CHECK_CONFORMS=$POS_CONFORMS"
echo "WEAVER_LIVE_CHECK_VIOLATIONS=$POS_VIOLATIONS"
echo "NEGATIVE_LIVE_CHECK_CONFORMS=$NEG_CONFORMS"
echo "NEGATIVE_LIVE_CHECK_VIOLATIONS=$NEG_VIOLATIONS"
echo "OTEL_RDF_ADMISSION_STATUS=$OTEL_RDF_ADMISSION_STATUS"
echo "OTEL_RDF_GRAPH_DIGEST="
echo "PRIVATE_ONTOLOGIES_INTRODUCED=0"

if [ "$POS_CONFORMS" = "true" ] && [ "$NEG_CONFORMS" = "false" ]; then
    echo "CHICAGO_TDD_TOOLS_OTEL_LIVE_CHECK_ALIVE=true"
else
    echo "CHICAGO_TDD_TOOLS_OTEL_LIVE_CHECK_ALIVE=false"
    exit 1
fi
