#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORKSPACE_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
JAVA_OUT_DIR="$WORKSPACE_ROOT/target/jsonb-bench-java"
mkdir -p "$JAVA_OUT_DIR"

# Locate FastJson2 jar (can override via FASTJSON2_JAR=/path/to/fastjson2.jar)
FASTJSON2_JAR="${FASTJSON2_JAR:-}"
if [[ -z "$FASTJSON2_JAR" ]]; then
    M2_DIR="$HOME/.m2/repository/com/alibaba/fastjson2/fastjson2"
    if [[ -d "$M2_DIR" ]]; then
        LATEST_VER="$(ls -1 "$M2_DIR" | sort -V | tail -n 1 || true)"
        if [[ -n "$LATEST_VER" && -f "$M2_DIR/$LATEST_VER/fastjson2-$LATEST_VER.jar" ]]; then
            FASTJSON2_JAR="$M2_DIR/$LATEST_VER/fastjson2-$LATEST_VER.jar"
        fi
    fi
fi

if [[ -z "$FASTJSON2_JAR" || ! -f "$FASTJSON2_JAR" ]]; then
    echo "FastJson2 jar not found in ~/.m2. Downloading fastjson2-2.0.66.jar to $JAVA_OUT_DIR..."
    FASTJSON2_JAR="$JAVA_OUT_DIR/fastjson2-2.0.66.jar"
    curl -sSL -f -o "$FASTJSON2_JAR" \
        "https://repo1.maven.org/maven2/com/alibaba/fastjson2/fastjson2/2.0.66/fastjson2-2.0.66.jar"
fi

echo "==> FastJson2 JAR : $FASTJSON2_JAR"
echo "==> Compiling Java benchmark..."
javac -cp "$FASTJSON2_JAR" -d "$JAVA_OUT_DIR" "$SCRIPT_DIR/JsonbBench.java"

echo "==> Building Rust benchmark (--release)..."
cargo build --release -p rubbo-jsonb --example bench_compare --manifest-path "$WORKSPACE_ROOT/Cargo.toml" --quiet

RUST_BIN="$WORKSPACE_ROOT/target/release/examples/bench_compare"
JAVA_CSV="$JAVA_OUT_DIR/java.csv"
RUST_CSV="$JAVA_OUT_DIR/rust.csv"

echo "==> Running Java FastJson2 benchmark (with JIT warmup)..."
java -cp "$JAVA_OUT_DIR:$FASTJSON2_JAR" JsonbBench --csv > "$JAVA_CSV" 2>/dev/null

echo "==> Running Rust rubbo-jsonb benchmark..."
"$RUST_BIN" --csv > "$RUST_CSV"

echo ""
echo "========================================================================================================"
printf "%-30s | %12s | %12s | %14s | %12s\n" "Benchmark Case" "Java (ns/op)" "Rust (ns/op)" "Ratio (J / R)" "Size (J / R)"
echo "--------------------------------------------------------------------------------------------------------"

awk -F',' '
NR==FNR {
    j_ns[$1] = $2;
    j_bytes[$1] = $4;
    next;
}
{
    key = $1;
    r_ns = $2;
    r_bytes = $4;

    # Map native / reuse / zerocopy variants to their corresponding Java baseline case
    base = key;
    sub(/_reuse$/, "", base);
    sub(/_zerocopy$/, "", base);
    sub(/_native$/, "", base);

    if (base in j_ns) {
        jn = j_ns[base] + 0;
        rn = r_ns + 0;
        ratio = jn / rn;
        if (ratio >= 1.0) {
            verdict = sprintf("%.2fx Rust", ratio);
        } else {
            verdict = sprintf("%.2fx Java", 1.0 / ratio);
        }
        printf "%-30s | %12.1f | %12.1f | %14s | %5d / %-5d\n", key, jn, rn, verdict, j_bytes[base], r_bytes;
    } else {
        printf "%-30s | %12s | %12.1f | %14s |     - / %-5d\n", key, "-", r_ns + 0, "-", r_bytes;
    }
}
' "$JAVA_CSV" "$RUST_CSV"

echo "========================================================================================================"
echo "Note: Ratio > 1.0x Rust means Rust is faster; *_native uses #[derive(JsonbEncode, JsonbDecode)], *_reuse uses *_into(), *_zerocopy borrows &str."
