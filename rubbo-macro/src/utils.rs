pub fn to_camel_case(s: &str) -> String {
    let mut result = String::new();
    let mut next_cap = false;
    for c in s.chars() {
        if c == '_' {
            next_cap = true;
        } else {
            if next_cap {
                result.push(c.to_ascii_uppercase());
                next_cap = false;
            } else {
                result.push(c);
            }
        }
    }
    result
}
