// Char & Binary & Typed Any & Reference
pub const BC_CHAR: u8 = 0x90;
pub const BC_BINARY: u8 = 0x91;
pub const BC_TYPED_ANY: u8 = 0x92;
pub const BC_REFERENCE: u8 = 0x93;

// Array
pub const BC_ARRAY_FIX_0: u8 = 0x94;
pub const BC_ARRAY_FIX_15: u8 = 0xa3; // 0x94 + 15
pub const BC_ARRAY: u8 = 0xa4;

// Object
pub const BC_OBJECT_END: u8 = 0xa5;
pub const BC_OBJECT: u8 = 0xa6;

// Date & Time
pub const BC_LOCAL_TIME: u8 = 0xa7;              // b0 b1 b2 nano_int32
pub const BC_LOCAL_DATETIME: u8 = 0xa8;          // year(2B) month day hour minute second nano_int32
pub const BC_LOCAL_DATE: u8 = 0xa9;              // year(2B) month day
pub const BC_TIMESTAMP_WITH_TIMEZONE: u8 = 0xaa; // year(2B) month day hour minute second nano_int32 zone_str
pub const BC_TIMESTAMP_MILLIS: u8 = 0xab;        // millis(8B BE)
pub const BC_TIMESTAMP_SECONDS: u8 = 0xac;       // seconds(4B BE)
pub const BC_TIMESTAMP_MINUTES: u8 = 0xad;       // minutes(4B BE)
pub const BC_TIMESTAMP: u8 = 0xae;               // epochSeconds(int64) nano(int32)

// Values
pub const BC_NULL: u8 = 0xaf;
pub const BC_FALSE: u8 = 0xb0;
pub const BC_TRUE: u8 = 0xb1;

// Floating-point Numbers
pub const BC_DOUBLE_NUM_0: u8 = 0xb2;
pub const BC_DOUBLE_NUM_1: u8 = 0xb3;
pub const BC_DOUBLE_LONG: u8 = 0xb4;
pub const BC_DOUBLE: u8 = 0xb5;
pub const BC_FLOAT_INT: u8 = 0xb6;
pub const BC_FLOAT: u8 = 0xb7;

// High-precision Numbers
pub const BC_DECIMAL_LONG: u8 = 0xb8;
pub const BC_DECIMAL: u8 = 0xb9;
pub const BC_BIGINT_LONG: u8 = 0xba;
pub const BC_BIGINT: u8 = 0xbb;

// Fixed-width Integers
pub const BC_INT16: u8 = 0xbc;
pub const BC_INT8: u8 = 0xbd;
pub const BC_INT64: u8 = 0xbe;
pub const BC_INT64_INT: u8 = 0xbf;
pub const BC_INT64_INT32: u8 = 0xbf; // alias kept for backwards compatibility

// Compact Longs
pub const BC_INT64_SHORT_MIN: u8 = 0xc0;  // -0x40000 (-262144)
pub const BC_INT64_SHORT_ZERO: u8 = 0xc4;
pub const BC_INT64_SHORT_MAX: u8 = 0xc7;  // 0x3ffff (262143)

pub const BC_INT64_BYTE_MIN: u8 = 0xc8;   // -0x800 (-2048)
pub const BC_INT64_BYTE_ZERO: u8 = 0xd0;
pub const BC_INT64_BYTE_MAX: u8 = 0xd7;   // 0x7ff (2047)

pub const BC_INT64_NUM_MIN: u8 = 0xd8;    // -8
pub const BC_INT64_NUM_ZERO: u8 = 0xe0;   // 0
pub const BC_INT64_NUM_MAX: u8 = 0xef;    // 15

// Compact Ints
pub const BC_INT32_NUM_MIN: u8 = 0xf0;    // -16
pub const BC_INT32_NUM_MAX: u8 = 0x2f;    // 47 (wraps around 0xff -> 0x00)

pub const BC_INT32_BYTE_MIN: u8 = 0x30;   // -2048
pub const BC_INT32_BYTE_ZERO: u8 = 0x38;
pub const BC_INT32_BYTE_MAX: u8 = 0x3f;   // 2047

pub const BC_INT32_SHORT_MIN: u8 = 0x40;  // -262144
pub const BC_INT32_SHORT_ZERO: u8 = 0x44;
pub const BC_INT32_SHORT_MAX: u8 = 0x47;  // 262143
pub const BC_INT32: u8 = 0x48;

// Strings & Symbol
pub const BC_STR_ASCII_FIX_MIN: u8 = 0x49;
pub const BC_STR_ASCII_FIX_MAX: u8 = 0x78; // 0x49 + 47 = 0x78
pub const BC_STR_ASCII: u8 = 0x79;
pub const BC_STR_UTF8: u8 = 0x7a;
pub const BC_STR_UTF16: u8 = 0x7b;
pub const BC_STR_UTF16LE: u8 = 0x7c;
pub const BC_STR_UTF16BE: u8 = 0x7d;
pub const BC_STR_GB18030: u8 = 0x7e;
pub const BC_SYMBOL: u8 = 0x7f;
