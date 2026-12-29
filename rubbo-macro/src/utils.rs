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

/// Returns `true` if `ty` looks like `Result<T>` (or `rubbo::Result<T>` / `rubbo_core::Result<T>`).
pub fn is_result_type(ty: &syn::Type) -> bool {
    if let syn::Type::Path(tp) = ty
        && let Some(seg) = tp.path.segments.last()
    {
        return seg.ident == "Result";
    }
    false
}

/// Extracts the `Ok` inner type from `Result<T>` if present.
pub fn extract_result_ok_type(ty: &syn::Type) -> Option<&syn::Type> {
    if let syn::Type::Path(tp) = ty
        && let Some(seg) = tp.path.segments.last()
        && seg.ident == "Result"
        && let syn::PathArguments::AngleBracketed(args) = &seg.arguments
        && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
    {
        return Some(inner);
    }
    None
}

/// Returns `true` if `ty` is the unit type `()`.
pub fn is_unit_type(ty: &syn::Type) -> bool {
    matches!(ty, syn::Type::Tuple(t) if t.elems.is_empty())
}

pub fn get_java_signature(ty: &syn::Type, package: &str) -> String {
    match ty {
        syn::Type::Path(type_path) => {
            let Some(segment) = type_path.path.segments.last() else {
                return "Ljava/lang/Object;".to_string();
            };
            let type_name = segment.ident.to_string();

            match type_name.as_str() {
                "String" => "Ljava/lang/String;".to_string(),
                "i32" => "I".to_string(),
                "i64" => "J".to_string(),
                "f32" => "F".to_string(),
                "f64" => "D".to_string(),
                "bool" => "Z".to_string(),
                "u8" => "B".to_string(),
                "i16" => "S".to_string(),
                "char" => "C".to_string(),
                "Vec" => "Ljava/util/List;".to_string(),
                "Option" => {
                    if let syn::PathArguments::AngleBracketed(args) = &segment.arguments
                        && let Some(syn::GenericArgument::Type(inner_ty)) = args.args.first()
                    {
                        return get_java_signature(inner_ty, package);
                    }
                    "Ljava/lang/Object;".to_string()
                }
                _ => {
                    let package_path = package.replace('.', "/");
                    if package_path.is_empty() {
                        format!("L{};", type_name)
                    } else {
                        format!("L{}/{};", package_path, type_name)
                    }
                }
            }
        }
        _ => "Ljava/lang/Object;".to_string(),
    }
}
