# Rubbo JSONB

[English](#english) | [中文](#chinese)

<a name="english"></a>
## English

`rubbo-jsonb` is a high-performance Rust implementation of the [Alibaba Fastjson2 JSONB](https://alibaba.github.io/fastjson2/jsonb_format_cn) binary protocol, verified against Fastjson2 `2.0.66` and designed for Dubbo 3's Triple protocol (`fastjson2` serialization).

### Features

- **Serde Compatibility**: Integrates with Rust's `serde` ecosystem (`to_vec`, `to_vec_into`, `from_slice`).
- **Native Zero-Overhead Codec**: Optional `#[derive(JsonbEncode, JsonbDecode)]` (enabled by default via the `derive` feature) generating compile-time pre-encoded wire keys, single-pass capacity-hoisted serialization, and speculative straight-line zero-copy deserialization with byte-for-byte identical Fastjson2 JSONB output.
- **Dubbo 3 Ready**: Implements the binary wire format required by Dubbo 3 `fastjson2` serialization.

### Fastjson2 Compatibility & Limitations Matrix

Verified bidirectionally against Alibaba Fastjson2 `2.0.66` (`JSONB.toBytes` / `JSONB.parseObject`).

#### 1. Fully Supported (Bidirectional: Rust ↔ Java)

| Rust Type | Fastjson2 JSONB Wire Type | Serde | Native Codec | Notes |
|-----------|---------------------------|-------|--------------|-------|
| `bool` | `BC_TRUE` / `BC_FALSE` | Yes | Yes | |
| `i8`, `i16`, `i32` | `BC_INT8`, `BC_INT16`, `BC_INT32_*` | Yes | Yes | Full compact encoding (`-16..=47`, 2B, 3B, 5B) |
| `i64` | `BC_INT64_*` | Yes | Yes | Full compact encoding (`-8..=15`, 2B, 3B, 5B, 9B) |
| `u8`, `u16`, `u32` | `BC_INT32_*` / `BC_INT64_*` | Yes | Yes | Encoded as signed integers |
| `u64` (`0..=i64::MAX`) | `BC_INT64_*` | Yes | Yes | **Values `> i64::MAX` cannot be serialized** (see Unsupported below) |
| `f32`, `f64` | `BC_FLOAT*`, `BC_DOUBLE*` | Yes | Yes | Compact integer-float forms + `NaN` / `±Infinity` / `-0.0` |
| `String`, `&str`, `Cow<str>` | `BC_STR_ASCII*`, `BC_STR_UTF8`, `BC_STR_UTF16*` | Yes | Yes | Reads ASCII, Latin-1, UTF-8, UTF-16LE/BE/BOM; writes ASCII / UTF-8 |
| `Option<T>`, `()` | `BC_NULL` or Value | Yes | Yes | `None` / `()` map to `BC_NULL` |
| `Vec<T>`, `&[T]`, Tuples | `BC_ARRAY_FIX_0..15`, `BC_ARRAY` | Yes | Yes | Also decodes Java `List` and `Set` |
| `Struct` | `BC_OBJECT` (`0xa6` .. `0xa5`) | Yes | Yes | Field-value pairs; out-of-order & unknown fields supported |
| `HashMap<String, V>`, `BTreeMap<String, V>` | `BC_OBJECT` | Yes | Yes | |

#### 2. Read-Only / Partial Support (Java → Rust or Caveats)

| Feature / Type | Rust → Java (Serialize) | Java → Rust (Deserialize) | Details & Workarounds |
|----------------|-------------------------|---------------------------|-----------------------|
| **Java `BigInteger`** (`BC_BIGINT*`) | **No** (cannot emit `BC_BIGINT`) | **Yes** (`i64`, `i128`, `u128`, `String`) | Rust `i128`/`u128` **cannot be serialized**; serialize large integers as `String` when sending to Java. |
| **Java `BigDecimal`** (`BC_DECIMAL*`) | **No** (cannot emit `BC_DECIMAL`) | **Yes** (`String`, `f64`) | Decode into `String` to preserve arbitrary decimal precision; send as `String` or `f64` to Java. |
| **Java Date & Time** (`LocalDate`, `LocalTime`, `LocalDateTime`, `Instant`, `ZonedDateTime`, `OffsetDateTime`, `java.util.Date`) | **No** (cannot emit `0xa7..=0xae`) | **Yes** (`String` ISO-8601 / `i64` epoch millis) | All 8 Fastjson2 binary date/time markers decode cleanly; serialize as ISO-8601 `String` or epoch millis `i64` when sending to Java. |
| **`BC_TYPED_ANY` / AutoType** (`WriteClassName`, `0x92`) | **No** (cannot write class names) | **Yes** (transparently stripped) | Rust strips leading `BC_TYPED_ANY` wrappers (including symbol-indexed class names in lists). When Java parses Rust output, pass the target class (`JSONB.parseObject(bytes, MyPojo.class)`); `Object.class` with `SupportAutoType` yields a `JSONObject`. |
| **Inline `BC_SYMBOL`** (`0x7f`) | **No** (always writes full keys) | **Yes** (O(1) zero-copy table) | Inline symbol definitions emitted by Fastjson2 are fully resolved. External pre-shared `SymbolTable` (negative IDs) is **not supported**. |
| **`byte[]` / `BC_BINARY`** (`0x91`) | **Serde**: only via `serde_bytes` (`serialize_bytes`). Plain `Vec<u8>` writes `BC_ARRAY` (Java `byte[].class` still accepts it). **Native**: `Vec<u8>` writes `BC_ARRAY`. | **Serde**: only via `&[u8]` or `serde_bytes::ByteBuf` (`from_slice::<Vec<u8>>` fails on `BC_BINARY`). **Native**: **No** (`Vec<u8>` expects `BC_ARRAY`). | Use `serde_bytes` with Serde for `BC_BINARY` interop with Java `byte[]`. |
| **Java `UUID`** | **No** native UUID marker | **Serde**: via `&[u8]` / `serde_bytes::ByteBuf` (16 raw bytes). **Native**: **No**. | Fastjson2 encodes `UUID` as 16-byte `BC_BINARY`, not as a hyphenated string. |
| **`char` / `Character`** | **BMP only** (`U+0000..=U+FFFF`) via `BC_CHAR` (`0x90`) | **Only `BC_CHAR` or 1-char string** | Fastjson2 `JSONB.toBytes('A')` encodes standalone `Character` as plain `INT32`, which Rust `char` rejects. Conversely, Rust non-BMP `char` (e.g. `'😀'`) is truncated by Java's 16-bit `char`. Prefer `String` for Unicode/emoji. |
| **Rust `enum`** | **Serde**: unit variants as string (matches Java `Enum`); data variants as `{"Variant": ...}`. **Native**: **No**. | **Serde**: unit & externally-tagged variants. **Native**: **No**. | `#[derive(JsonbEncode, JsonbDecode)]` only supports `struct`. Java `WriteEnumUsingOrdinal` is not mapped to unit enum variants. |
| **Non-String Map Keys** (`Map<Integer, V>`, etc.) | **Serde**: Yes (`HashMap<i32, V>`). **Native**: **No** (`String` keys only). | **Partial**: Fastjson2 stringifies integer map keys by default (`"1"`), so decode into `HashMap<String, V>`. | |
| **Fastjson2 `BeanToArray`** | **No** (structs always write `BC_OBJECT`) | **Serde**: Yes (only if Rust struct field order matches Java's array order). **Native**: **No** (expects `BC_OBJECT`). | |

#### 3. Unsupported Features (Cannot Serialize or Deserialize)

| Feature | Status | Reason |
|---------|--------|--------|
| **`u64 > i64::MAX` serialization** | **Unsupported** (returns `Error::UnsupportedType`) | Fastjson2 JSONB integer tags are signed `i64`; encoding `> i64::MAX` requires `BC_BIGINT` writing which is not implemented. |
| **`i128` / `u128` serialization** | **Unsupported** | Deserialization from `BC_BIGINT*` works, but serialization is not implemented in either Serde or Native. |
| **`BC_REFERENCE` (`0x93`)** (`ReferenceDetection`) | **Unsupported** | Duplicate object references (`"$[0]"`) and circular references (`".."`) cannot be resolved (only skipped inside unknown fields) and are never written. |
| **External pre-shared `SymbolTable`** | **Unsupported** | Payloads referencing negative symbol IDs (`JSONB.toBytes(obj, symbolTable)`) fail with `Unknown symbol id`. |
| **`BC_STR_GB18030` (`0x7e`)** | **Unsupported** | GB18030-encoded strings cannot be decoded into UTF-8 `String` (only skipped inside unknown fields). |
| **Native `#[derive(JsonbEncode, JsonbDecode)]` limitations** | **Struct-only** | Does not support `enum`, `BC_BINARY`, non-`String` map keys, or advanced Serde attributes (`flatten`, `tag`/`content`/`untagged`, `with`, `serialize_with`/`deserialize_with`, `alias`, `deny_unknown_fields`, `skip_serializing_if`, `default = "fn_path"`). Supported attributes: `rename_all`, `rename`, bare `default`, `skip`, `skip_serializing`, `skip_deserializing`. |

### Usage

Add to your `Cargo.toml`:

```toml
[dependencies]
rubbo-jsonb = { path = "../rubbo-jsonb" }
```

Use with Serde:

```rust
use rubbo_jsonb::{to_vec, from_slice};
use serde::{Serialize, Deserialize};

#[derive(Serialize, Deserialize, PartialEq, Debug)]
struct User {
    id: i32,
    name: String,
}

fn main() {
    let user = User { id: 1, name: "Rubbo".to_string() };

    // Serialize
    let bytes = to_vec(&user).unwrap();

    // Deserialize
    let decoded: User = from_slice(&bytes).unwrap();

    assert_eq!(user, decoded);
}
```

Use with Native Zero-Overhead Codec (fastest, wire-identical to Serde & Fastjson2):

```rust
use rubbo_jsonb::{encode_to_vec, encode_to_vec_into, decode_from_slice, JsonbEncode, JsonbDecode};

#[derive(JsonbEncode, JsonbDecode, PartialEq, Debug)]
struct User<'a> {
    id: i32,
    name: &'a str, // zero-copy borrow directly from input slice (owned String is also supported)
}

fn main() {
    let user = User { id: 1, name: "Rubbo" };

    // Encode
    let bytes = encode_to_vec(&user).unwrap();

    // Zero-copy decode
    let decoded: User<'_> = decode_from_slice(&bytes).unwrap();
    assert_eq!(user, decoded);

    // Reusable buffer encoding (zero heap allocation in hot loops)
    let mut buf = Vec::with_capacity(256);
    encode_to_vec_into(&user, &mut buf).unwrap();
}
```

---

<a name="chinese"></a>
## 中文 (Chinese)

`rubbo-jsonb` 是 [阿里巴巴 Fastjson2 JSONB](https://alibaba.github.io/fastjson2/jsonb_format_cn) 二进制协议的高性能 Rust 实现，已基于 Fastjson2 `2.0.66` 完成双向互操作验证，用于支持 Dubbo 3 Triple 协议的 `fastjson2` 序列化。

### 特性

- **兼容 Serde**：完整集成 Rust 的 `serde` 生态系统（`to_vec`、`to_vec_into`、`from_slice`）。
- **原生零开销直编直解（Native Codec）**：默认开启 `derive` 特性，提供 `#[derive(JsonbEncode, JsonbDecode)]`，通过编译期预编码字段名、单次容量预留与推测式顺序零拷贝解码，在保持与 Fastjson2/Serde 逐字节一致的前提下突破 Serde 抽象天花板。
- **Dubbo 3 就绪**：实现了 Dubbo 3 `fastjson2` 序列化所需的二进制线协议。

### Fastjson2 兼容性与限制说明（基于 Fastjson2 `2.0.66` 双向实测）

#### 1. 完整支持（Rust ↔ Java 双向互通）

| Rust 类型 | Fastjson2 JSONB 线类型 | Serde | Native Codec | 说明 |
|-----------|------------------------|-------|--------------|------|
| `bool` | `BC_TRUE` / `BC_FALSE` | 支持 | 支持 | 布尔值 |
| `i8`, `i16`, `i32` | `BC_INT8`, `BC_INT16`, `BC_INT32_*` | 支持 | 支持 | 完整支持紧凑编码（`-16..=47`、2B、3B、5B） |
| `i64` | `BC_INT64_*` | 支持 | 支持 | 完整支持紧凑编码（`-8..=15`、2B、3B、5B、9B） |
| `u8`, `u16`, `u32` | `BC_INT32_*` / `BC_INT64_*` | 支持 | 支持 | 按有符号整数编码 |
| `u64`（`0..=i64::MAX`） | `BC_INT64_*` | 支持 | 支持 | **超过 `i64::MAX` 的 `u64` 无法序列化**（见下方不支持列表） |
| `f32`, `f64` | `BC_FLOAT*`, `BC_DOUBLE*` | 支持 | 支持 | 支持整数压缩浮点以及 `NaN` / `±Infinity` / `-0.0` |
| `String`, `&str`, `Cow<str>` | `BC_STR_ASCII*`, `BC_STR_UTF8`, `BC_STR_UTF16*` | 支持 | 支持 | 读取支持 ASCII、Latin-1、UTF-8、UTF-16LE/BE/BOM；写入采用 ASCII / UTF-8 |
| `Option<T>`, `()` | `BC_NULL` 或值 | 支持 | 支持 | `None` / `()` 映射为 `BC_NULL` |
| `Vec<T>`, `&[T]`, 元组 | `BC_ARRAY_FIX_0..15`, `BC_ARRAY` | 支持 | 支持 | 同时兼容读取 Java `List` 和 `Set` |
| `Struct` | `BC_OBJECT`（`0xa6` .. `0xa5`） | 支持 | 支持 | 字段-值对；支持乱序字段、缺失可选字段与自动跳过未知字段 |
| `HashMap<String, V>`, `BTreeMap<String, V>` | `BC_OBJECT` | 支持 | 支持 | 字符串键 Map |

#### 2. 仅单向读取或有使用限制的功能

| 特性 / 类型 | Rust → Java（序列化） | Java → Rust（反序列化） | 详细说明与规避方式 |
|-------------|----------------------|------------------------|-------------------|
| **Java `BigInteger`**（`BC_BIGINT*`） | **不支持**（不能写出 `BC_BIGINT`） | **支持**（可读为 `i64`、`i128`、`u128`、`String`） | Rust 的 `i128`/`u128` **不能序列化**；发往 Java 时建议转为 `String`。 |
| **Java `BigDecimal`**（`BC_DECIMAL*`） | **不支持**（不能写出 `BC_DECIMAL`） | **支持**（可读为 `String` 或 `f64`） | 建议解码为 `String` 以避免浮点精度损失；发往 Java 时可按 `String` 或 `f64` 传输。 |
| **Java 日期时间**（`LocalDate`, `LocalTime`, `LocalDateTime`, `Instant`, `ZonedDateTime`, `OffsetDateTime`, `java.util.Date`） | **不支持**（不能写出 `0xa7..=0xae` 二进制时间标记） | **支持**（可读为 ISO-8601 `String` 或毫秒时间戳 `i64`） | 全部 8 种 Fastjson2 二进制日期时间标记均可正常解码；发往 Java 时请用 ISO-8601 字符串或毫秒时间戳 `i64`。 |
| **`BC_TYPED_ANY` / AutoType**（`WriteClassName`，`0x92`） | **不支持**（不能写出 Java 类名） | **支持**（自动剥离类名包装） | Rust 可透明跳过对象或列表元素前的 `BC_TYPED_ANY`（含符号表类名）。Java 解析 Rust 输出时请指定目标类（`JSONB.parseObject(bytes, MyPojo.class)`）；若用 `Object.class + SupportAutoType` 只会得到 `JSONObject`。 |
| **内联符号表 `BC_SYMBOL`**（`0x7f`） | **不支持**（始终写完整字段名，Java 可直接解析） | **支持**（O(1) 零拷贝符号表） | 完整支持流内定义的 `BC_SYMBOL`。**不支持** Java 预共享的外部 `SymbolTable`（负数符号 ID）。 |
| **`byte[]` / `BC_BINARY`**（`0x91`） | **Serde**：需用 `serde_bytes` 才会写出 `BC_BINARY`；普通 `Vec<u8>` 写出 `BC_ARRAY`（Java `byte[].class` 仍能兼容解析）。**Native**：`Vec<u8>` 写出 `BC_ARRAY`。 | **Serde**：仅支持通过 `&[u8]` 或 `serde_bytes::ByteBuf` 读取（直接 `from_slice::<Vec<u8>>` 会报错）。**Native**：**不支持** `BC_BINARY`（`Vec<u8>` 仅接受 `BC_ARRAY`）。 | 若需与 Java `byte[]` 互通 `BC_BINARY`，请使用 Serde + `serde_bytes`。 |
| **Java `UUID`** | **不支持**原生 UUID 标记 | **Serde**：可用 `&[u8]` / `serde_bytes::ByteBuf` 读出 16 字节原始二进制；**Native**：**不支持**。 | Fastjson2 将 `UUID` 编码为 16 字节 `BC_BINARY`，而非带连字符的字符串。 |
| **`char` / `Character`** | 仅建议 **BMP 字符**（`U+0000..=U+FFFF`），写出 `BC_CHAR`（`0x90`） | 仅接受 `BC_CHAR` 或单字符字符串 | Java `JSONB.toBytes('A')` 单独序列化 `Character` 时写的是普通 `INT32`，Rust `char` 会拒绝解码；反之 Rust 的非 BMP 字符（如 `'😀'`）传给 Java `Character` 会被 16 位截断损坏。涉及 Emoji 建议直接用 `String`。 |
| **Rust `enum`** | **Serde**：无字段变体写为字符串（兼容 Java `Enum`），带数据变体按 Serde 外部标签写为 `{"Variant": ...}`。**Native**：**不支持**。 | **Serde**：支持无字段与外部标签变体。**Native**：**不支持**。 | `#[derive(JsonbEncode, JsonbDecode)]` 仅支持结构体；不支持自动将 Java `WriteEnumUsingOrdinal` 序号映射到 Rust 枚举变体。 |
| **非字符串键 Map**（如 `Map<Integer, V>`） | **Serde**：支持（写出整数键）。**Native**：**不支持**（仅支持 `String` 键）。 | **部分支持**：Fastjson2 默认将整型键转为字符串（如 `"1"`），Rust 需按 `HashMap<String, V>` 解码。 | |
| **Fastjson2 `BeanToArray`** | **不支持**（结构体始终写出 `BC_OBJECT`） | **Serde**：仅当 Rust 结构体字段顺序与 Java 数组顺序完全一致时可解码。**Native**：**不支持**（要求 `BC_OBJECT`）。 | |

#### 3. 明确不支持的功能（无法序列化或反序列化）

| 功能 / 场景 | 状态 | 原因说明 |
|-------------|------|----------|
| **序列化 `u64 > i64::MAX`** | **不支持**（返回 `Error::UnsupportedType`） | Fastjson2 JSONB 整数标记为有符号 `i64`，超出范围需写 `BC_BIGINT`，当前未实现。 |
| **序列化 `i128` / `u128`** | **不支持** | 仅支持从 Java `BC_BIGINT*` 反序列化为 `i128`/`u128`，Serde 与 Native 均不支持序列化。 |
| **`BC_REFERENCE`（`0x93`）引用检测**（`ReferenceDetection`） | **不支持** | 不支持解析重复引用（`"$[0]"`）与循环引用（`".."`），仅在跳过未知字段时忽略，也不会写出引用。 |
| **外部预共享 `SymbolTable`** | **不支持** | Java 使用 `JSONB.toBytes(obj, symbolTable)` 产生的负数符号 ID 无法解析（会报 `Unknown symbol id`）。 |
| **`BC_STR_GB18030`（`0x7e`）** | **不支持** | 不支持将 GB18030 编码字符串解码为 UTF-8 `String`（仅在跳过未知字段时可跳过）。 |
| **Native 宏 `#[derive(JsonbEncode, JsonbDecode)]` 限制** | **仅支持 `struct`** | 不支持 `enum`、`BC_BINARY`、非 `String` 键 Map，也不支持高级 Serde 属性（`flatten`、`tag`/`content`/`untagged`、`with`、`serialize_with`/`deserialize_with`、`alias`、`deny_unknown_fields`、`skip_serializing_if`、`default = "函数路径"`）。已支持属性：`rename_all`、`rename`、无参 `default`、`skip`、`skip_serializing`、`skip_deserializing`。 |

### 使用方法

在 `Cargo.toml` 中添加：

```toml
[dependencies]
rubbo-jsonb = { path = "../rubbo-jsonb" }
```

配合 Serde 使用：

```rust
use rubbo_jsonb::{to_vec, from_slice};
use serde::{Serialize, Deserialize};

#[derive(Serialize, Deserialize, PartialEq, Debug)]
struct User {
    id: i32,
    name: String,
}

fn main() {
    let user = User { id: 1, name: "Rubbo".to_string() };

    // 序列化
    let bytes = to_vec(&user).unwrap();

    // 反序列化
    let decoded: User = from_slice(&bytes).unwrap();

    assert_eq!(user, decoded);
}
```

使用原生零开销直编直解（极限性能，与 Serde 和 Fastjson2 逐字节一致）：

```rust
use rubbo_jsonb::{encode_to_vec, encode_to_vec_into, decode_from_slice, JsonbEncode, JsonbDecode};

#[derive(JsonbEncode, JsonbDecode, PartialEq, Debug)]
struct User<'a> {
    id: i32,
    name: &'a str, // 直接从输入切片零拷贝借用（日常业务也可直接用普通 String）
}

fn main() {
    let user = User { id: 1, name: "Rubbo" };

    // 编码
    let bytes = encode_to_vec(&user).unwrap();

    // 零拷贝解码
    let decoded: User<'_> = decode_from_slice(&bytes).unwrap();
    assert_eq!(user, decoded);

    // 复用缓冲区编码（热循环零堆分配）
    let mut buf = Vec::with_capacity(256);
    encode_to_vec_into(&user, &mut buf).unwrap();
}
```
