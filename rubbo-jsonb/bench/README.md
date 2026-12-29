# `rubbo-jsonb` vs Alibaba FastJson2 Benchmark

本目录提供了 `rubbo-jsonb`（Rust）与阿里 `fastjson2`（Java）的一键性能对比工具，使用完全一致的数据模型与迭代次数，方便后续持续优化并复测。

## 一键运行对比

```bash
./rubbo-jsonb/bench/run_compare.sh
```

脚本会自动：
1. 查找本地 `~/.m2/repository/com/alibaba/fastjson2/fastjson2/` 中最新版本的 `fastjson2-*.jar`（如本地不存在会自动从 Maven Central 下载到 `target/jsonb-bench-java/`）；
2. 编译 `JsonbBench.java`（输出到 `target/jsonb-bench-java/`，不污染源码目录）；
3. 以 `--release` 模式编译 `rubbo-jsonb/examples/bench_compare.rs`；
4. 依次运行 Java（含充分 JIT 预热）与 Rust 基准测试，并打印对齐的性能对比表（含 `ns/op`、加速比和序列化体积）。

### 指定特定 FastJson2 JAR

```bash
FASTJSON2_JAR=/path/to/fastjson2-2.0.66.jar ./rubbo-jsonb/bench/run_compare.sh
```

### 仅快速复测 Rust 端

```bash
cargo run --release -p rubbo-jsonb --example bench_compare
```
