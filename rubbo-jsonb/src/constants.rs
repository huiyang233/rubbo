    // Array
    pub const BC_ARRAY_FIX_0: u8 = 0x94;
    pub const BC_ARRAY_FIX_15: u8 = 0xa3; // 0x94 + 15
    pub const BC_ARRAY: u8 = 0xa4;

    // Object
    pub const BC_OBJECT_END: u8 = 0xa5;
    pub const BC_OBJECT: u8 = 0xa6;

    // Values
    pub const BC_NULL: u8 = 0xaf;
    pub const BC_FALSE: u8 = 0xb0;
    pub const BC_TRUE: u8 = 0xb1;
    
    // Numbers
    pub const BC_DOUBLE_NUM_0: u8 = 0xb2;
    pub const BC_DOUBLE_NUM_1: u8 = 0xb3;
    pub const BC_DOUBLE_LONG: u8 = 0xb4;
    pub const BC_DOUBLE: u8 = 0xb5;
    pub const BC_FLOAT_INT: u8 = 0xb6;
    pub const BC_FLOAT: u8 = 0xb7;
    
    pub const BC_INT64_INT: u8 = 0xb8; // DECIMAL, but spec says xB8 + int64 for decimal? Wait.
    // Spec:
    // xb8: decimal_long (prefix for decimal with no fractional part?)
    // xba: bigint_long
    // xbb: bigint
    // xbc: short
    // xbd: byte
    // xbe: long
    // xbf: long encoded as 32-bit int ('Y'?) Spec says "long encoded as 32-bit int"
    
    pub const BC_INT64: u8 = 0xbe;
    pub const BC_INT64_INT32: u8 = 0xbf; 

    // Compact Longs
    pub const BC_INT64_SHORT_MIN: u8 = 0xc0; // -0x40000
    pub const BC_INT64_SHORT_MAX: u8 = 0xc7; // 0x3ffff
    
    pub const BC_INT64_BYTE_MIN: u8 = 0xc8; // -0x800
    pub const BC_INT64_BYTE_MAX: u8 = 0xd7; // 0x7ff
    pub const BC_INT64_BYTE_ZERO: u8 = 0xd0;

    pub const BC_INT64_NUM_MIN: u8 = 0xd8; // -8
    pub const BC_INT64_NUM_MAX: u8 = 0xef; // 15
    pub const BC_INT64_NUM_ZERO: u8 = 0xe0;

    // Compact Ints
    pub const BC_INT32_NUM_MIN: u8 = 0xf0; // -16
    pub const BC_INT32_NUM_MAX: u8 = 0x2f; // 47 (wraps around 0xff -> 0x00)
    // 0xf0 (-16) .. 0xff (-1) .. 0x00 (0) .. 0x2f (47)
    // This requires careful handling as it crosses the byte boundary in unsigned repr.
    
    pub const BC_INT32_BYTE_MIN: u8 = 0x30; // -2048
    pub const BC_INT32_BYTE_MAX: u8 = 0x3f; // 2047
    pub const BC_INT32_BYTE_ZERO: u8 = 0x38; // Check this calculation: range size is 0x10 (16). 2048*2 / ? No.
    // Spec says: x30 - x3f : two-octet compact int (-x800 to x7ff) which is -2048 to 2047.
    // Wait, 0x3f - 0x30 + 1 = 16 values.
    // -2048 to 2047 is 4096 values.
    // How does 16 bytes represent 4096 values?
    // Ah, "two-octet". So it's [0x30..0x3f] [byte].
    // High nibble/byte encodes the high bits?
    
    pub const BC_INT32_SHORT_MIN: u8 = 0x40; // -262144
    pub const BC_INT32_SHORT_MAX: u8 = 0x47; // 262143
    pub const BC_INT32: u8 = 0x48;

    // Strings
    pub const BC_STR_ASCII_FIX_MIN: u8 = 0x49;
    pub const BC_STR_ASCII_FIX_MAX: u8 = 0x78; // 0x49 + 47 = 0x78
    pub const BC_STR_ASCII: u8 = 0x79;
    pub const BC_STR_UTF8: u8 = 0x7a;
    pub const BC_STR_UTF16: u8 = 0x7b;
    pub const BC_STR_UTF16LE: u8 = 0x7c;
    pub const BC_STR_UTF16BE: u8 = 0x7d;

    // Binary
    pub const BC_BINARY: u8 = 0x91;
    
    // Typed Any
    pub const BC_TYPED_ANY: u8 = 0x92;

    // Reference
    pub const BC_REFERENCE: u8 = 0x93;

    // Char
    pub const BC_CHAR: u8 = 0x90;
