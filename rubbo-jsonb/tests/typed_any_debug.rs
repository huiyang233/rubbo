
use rubbo_jsonb::de::from_slice;
use serde::Deserialize;

#[allow(dead_code)]
#[derive(Debug, Deserialize, PartialEq)]
struct HelloArgs {
    name: String,
    id: i32,
}

#[test]
fn test_typed_any_with_string_typename() {
    // 0x92 (TypedAny)
    // "com.example.HelloArgs" (String)
    // Object { name: "test", id: 123 }
    
    // Construct bytes:
    // 0x92
    // String "com.example.HelloArgs": 
    //   Length 21. 0x49 + 21 = 0x5e? No, 0x49 is len 0. 
    //   BC_STR_ASCII_FIX_MIN is 0x49. 0x49 + 21 = 0x5e.
    //   Actually let's use explicit BC_STR_ASCII (0x79) + len + bytes just to be safe or calculate correctly.
    //   Fixed string: 0x49 + len. 21 bytes -> 0x49 + 21 = 73 + 21 = 94 = 0x5e. Correct.
    
    // Object:
    //   BC_OBJECT (0x8b)
    //   Field "name" (String)
    //   Value "test" (String)
    //   Field "id" (String)
    //   Value 123 (Int)
    //   BC_OBJECT_END (0x8c) ? No, Fastjson2 object is usually Map.
    //   Let's check MapAccess implementation. It expects keys and values until end?
    //   Wait, Fastjson2 object usually ends with 0x7b (BC_MAP_END) ?
    //   In de.rs: 
    //            BC_OBJECT => {
    //                 self.position += 1; // Skip start
    //                 visitor.visit_map(MapAccess::new(self))
    //            },
    //   And MapAccess needs to handle keys.
    
    // Let's use a simpler value for the TypedAny content, e.g. an integer.
    // 0x92 + "MyInt" + 123456
    
    let mut data = Vec::new();
    data.push(0x92); // BC_TYPED_ANY
    
    // Type name "MyInt" (len 5)
    // 0x49 + 5 = 0x4e
    data.push(0x4e);
    data.extend_from_slice(b"MyInt");
    
    // Value: 123 (0x7b) ? No, 123 is 0x7b.
    // wait, 123 fits in byte range?
    // 0x00..0x2f is 0..47.
    // 0x30..0x3f is 2 bytes.
    // 123 is a bit large for single byte optimization in some ranges.
    // 123 is 0x7b. 
    // In de.rs:
    // 0xf0..0xff (-16..-1)
    // 0x00..0x2f (0..47)
    // 0x30..0x3f (2 bytes)
    // 0x40..0x47 (3 bytes)
    // BC_INT32 (0x48)
    // 123 needs 2 bytes encoding? 123 - 0x30 = 75? No.
    // Let's use BC_INT32 (0x48) + 4 bytes for simplicity.
    data.push(0x48);
    data.extend_from_slice(&123i32.to_be_bytes());
    
    println!("Testing TypedAny with String TypeName");
    let result: i32 = from_slice(&data).unwrap();
    assert_eq!(result, 123);
}

#[test]
fn test_typed_any_with_symbol_typename() {
    // 0x92 (TypedAny)
    // Symbol 1 (int32)
    // Value 456
    
    let mut data = Vec::new();
    data.push(0x92); // BC_TYPED_ANY
    
    // Symbol ID 1.
    // 1 is in range 0x00..0x2f (0..47). So just byte 0x01.
    data.push(0x01);
    
    // Value: 456
    data.push(0x48);
    data.extend_from_slice(&456i32.to_be_bytes());
    
    println!("Testing TypedAny with Symbol TypeName");
    let result: i32 = from_slice(&data).unwrap();
    assert_eq!(result, 456);
}

#[test]
fn test_typed_any_with_negative_symbol_typename() {
    // Symbol ID -1 (0xff)
    let mut data = Vec::new();
    data.push(0x92);
    data.push(0xff); // -1
    data.push(0x48);
    data.extend_from_slice(&789i32.to_be_bytes());
    
    println!("Testing TypedAny with Negative Symbol TypeName");
    let result: i32 = from_slice(&data).unwrap();
    assert_eq!(result, 789);
}
