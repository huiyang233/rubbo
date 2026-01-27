pub fn to_camel_case(s: &str) -> String {
    let mut result = String::new();
    let mut next_cap = false;
    for c in s.chars() {
        if c == '_' {
            next_cap = true;
        } else if next_cap {
            result.push(c.to_ascii_uppercase());
            next_cap = false;
        } else {
            result.push(c);
        }
    }
    result
}

pub fn get_java_signature(ty: &syn::Type, package: &str) -> String {
    match ty {
        syn::Type::Path(type_path) => {
            let segment = type_path.path.segments.last().unwrap();
            let type_name = segment.ident.to_string();
            
            match type_name.as_str() {
                "String" => "Ljava/lang/String;".to_string(),
                "i32" => "I".to_string(), // int
                "i64" => "J".to_string(), // long
                "f32" => "F".to_string(), // float
                "f64" => "D".to_string(), // double
                "bool" => "Z".to_string(), // boolean
                "u8" => "B".to_string(), // byte
                "i16" => "S".to_string(), // short
                "char" => "C".to_string(), // char
                "Vec" => "Ljava/util/List;".to_string(), // List
                "Option" => {
                    // Generic arg?
                    if let syn::PathArguments::AngleBracketed(args) = &segment.arguments {
                        if let Some(syn::GenericArgument::Type(inner_ty)) = args.args.first() {
                            return get_java_signature(inner_ty, package);
                        }
                    }
                    "Ljava/lang/Object;".to_string()
                },
                _ => {
                    // Custom type
                    let package_path = package.replace('.', "/");
                    format!("L{}/{};", package_path, type_name)
                }
            }
        },
        _ => "Ljava/lang/Object;".to_string(),
    }
}
