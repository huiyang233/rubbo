
use rubbo_jsonb::de::from_slice;
use serde::Deserialize;
use rubbo_jsonb::constants::*;

#[derive(Debug, Deserialize, PartialEq)]
struct HelloArgs {
    name: String,
    id: i32,
}

// For testing loose typing if needed
#[allow(dead_code)]
#[derive(Debug, Deserialize, PartialEq)]
struct HelloArgsLoose {
    #[serde(default)]
    name: String,
    #[serde(default)]
    id: i32,
}

#[test]
fn test_typed_any_with_object_id_and_marker() {
    // 0x92 (TypedAny)
    // "com.example.HelloArgs" (String)
    // 0x00 (Object ID?)
    // 0xa6 (BC_OBJECT)
    // 0x7f (Marker?)
    // "name" (String)
    // "test" (String)
    // "id" (String)
    // 123 (Int)
    
    let mut data = Vec::new();
    data.push(BC_TYPED_ANY);
    
    // Type name "com.example.HelloArgs"
    // Len 21. 0x49 + 21 = 0x5e.
    let type_name = "com.example.HelloArgs";
    data.push(0x49 + type_name.len() as u8);
    data.extend_from_slice(type_name.as_bytes());
    
    // The problematic sequence from log
    data.push(0x00); // Object ID 0
    data.push(BC_OBJECT); // 0xa6
    
    // Field 1: name
    data.push(0x7f); // Unknown marker
    
    // Key "name"
    let key1 = "name";
    data.push(0x49 + key1.len() as u8);
    data.extend_from_slice(key1.as_bytes());
    
    // Value "test"
    let val1 = "test";
    data.push(0x49 + val1.len() as u8);
    data.extend_from_slice(val1.as_bytes());
    
    // Field 2: id
    // Maybe marker here too? Let's assume yes/no.
    // data.push(0x7f); 
    
    let key2 = "id";
    data.push(0x49 + key2.len() as u8);
    data.extend_from_slice(key2.as_bytes());
    
    // Value 123
    data.push(0x48); // BC_INT32
    data.extend_from_slice(&123i32.to_be_bytes());
    
    // BC_OBJECT_END? 0xa5? Or maybe implied end?
    // Fastjson2 usually ends with BC_OBJECT_END if not fixed len.
    data.push(0xa5); // BC_OBJECT_END
    
    println!("Testing TypedAny with 0x00 and 0x7f");
    let result: HelloArgs = from_slice(&data).unwrap();
    assert_eq!(result.name, "test");
    assert_eq!(result.id, 123);
}
