use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::{
    parse_macro_input, Attribute, Data, DeriveInput, Fields, GenericParam, Generics, Ident,
    Lifetime, LifetimeParam, LitStr, Type,
};

const BC_OBJECT: u8 = 0xa6;
const BC_STR_ASCII_FIX_MIN: u8 = 0x49;
const BC_STR_ASCII: u8 = 0x79;
const BC_STR_UTF8: u8 = 0x7a;
const BC_INT32_BYTE_ZERO: i32 = 0x38;
const BC_INT32_SHORT_ZERO: i32 = 0x44;
const BC_INT32: u8 = 0x48;

#[proc_macro_derive(JsonbEncode, attributes(jsonb))]
pub fn derive_jsonb_encode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_encode(&input) {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

#[proc_macro_derive(JsonbDecode, attributes(jsonb))]
pub fn derive_jsonb_decode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_decode(&input) {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

#[derive(Default)]
struct ContainerAttrs {
    rename_all: Option<String>,
    default_all: bool,
}

#[derive(Default)]
struct FieldAttrs {
    rename: Option<String>,
    default: bool,
    skip: bool,
    skip_serializing: bool,
    skip_deserializing: bool,
}

fn parse_container_attrs(attrs: &[Attribute]) -> syn::Result<ContainerAttrs> {
    let mut out = ContainerAttrs::default();
    for attr in attrs {
        if !attr.path().is_ident("jsonb") && !attr.path().is_ident("serde") {
            continue;
        }
        let is_jsonb = attr.path().is_ident("jsonb");
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename_all") {
                if let Ok(val) = meta.value()
                    && let Ok(lit) = val.parse::<LitStr>()
                    && (is_jsonb || out.rename_all.is_none())
                {
                    out.rename_all = Some(lit.value());
                }
            } else if meta.path.is_ident("default") {
                out.default_all = true;
            } else {
                // Consume unknown serde/jsonb meta items gracefully
                if meta.input.peek(syn::Token![=]) {
                    let _ = meta.value().and_then(|v| v.parse::<proc_macro2::TokenTree>());
                } else if meta.input.peek(syn::token::Paren) {
                    let _content;
                    let _ = syn::parenthesized!(_content in meta.input);
                }
            }
            Ok(())
        });
    }
    Ok(out)
}

fn parse_field_attrs(attrs: &[Attribute]) -> syn::Result<FieldAttrs> {
    let mut out = FieldAttrs::default();
    for attr in attrs {
        if !attr.path().is_ident("jsonb") && !attr.path().is_ident("serde") {
            continue;
        }
        let is_jsonb = attr.path().is_ident("jsonb");
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") {
                if let Ok(val) = meta.value()
                    && let Ok(lit) = val.parse::<LitStr>()
                    && (is_jsonb || out.rename.is_none())
                {
                    out.rename = Some(lit.value());
                }
            } else if meta.path.is_ident("default") {
                out.default = true;
                if meta.input.peek(syn::Token![=]) {
                    let _ = meta.value().and_then(|v| v.parse::<LitStr>());
                }
            } else if meta.path.is_ident("skip") {
                out.skip = true;
            } else if meta.path.is_ident("skip_serializing") {
                out.skip_serializing = true;
            } else if meta.path.is_ident("skip_deserializing") {
                out.skip_deserializing = true;
            } else if meta.input.peek(syn::Token![=]) {
                let _ = meta.value().and_then(|v| v.parse::<proc_macro2::TokenTree>());
            } else if meta.input.peek(syn::token::Paren) {
                let _content;
                let _ = syn::parenthesized!(_content in meta.input);
            }
            Ok(())
        });
    }
    Ok(out)
}

fn apply_rename_all(name: &str, rule: Option<&str>) -> String {
    match rule {
        Some("camelCase") => {
            let mut out = String::with_capacity(name.len());
            let mut upper_next = false;
            for ch in name.chars() {
                if ch == '_' {
                    upper_next = true;
                } else if upper_next {
                    out.extend(ch.to_uppercase());
                    upper_next = false;
                } else {
                    out.push(ch);
                }
            }
            out
        }
        Some("PascalCase") => {
            let mut out = String::with_capacity(name.len());
            let mut upper_next = true;
            for ch in name.chars() {
                if ch == '_' {
                    upper_next = true;
                } else if upper_next {
                    out.extend(ch.to_uppercase());
                    upper_next = false;
                } else {
                    out.push(ch);
                }
            }
            out
        }
        Some("kebab-case") => name.replace('_', "-"),
        Some("SCREAMING_SNAKE_CASE") | Some("UPPERCASE") => name.to_uppercase(),
        Some("lowercase") => name.to_lowercase(),
        _ => name.to_string(),
    }
}

fn encode_jsonb_key_bytes(key: &str) -> Vec<u8> {
    let bytes = key.as_bytes();
    let len = bytes.len();
    let mut out = Vec::with_capacity(len + 6);
    if len <= 47 && bytes.is_ascii() {
        out.push(BC_STR_ASCII_FIX_MIN + len as u8);
        out.extend_from_slice(bytes);
        return out;
    }
    if bytes.is_ascii() {
        out.push(BC_STR_ASCII);
    } else {
        out.push(BC_STR_UTF8);
    }
    let v = len as i32;
    if (-16..=47).contains(&v) {
        out.push(v as u8);
    } else if (-2048..=2047).contains(&v) {
        let be = ((v + (BC_INT32_BYTE_ZERO << 8)) as u16).to_be_bytes();
        out.extend_from_slice(&be);
    } else if (-262_144..=262_143).contains(&v) {
        let enc = (v + (BC_INT32_SHORT_ZERO << 16)) as u32;
        out.push(((enc >> 16) & 0xff) as u8);
        out.push(((enc >> 8) & 0xff) as u8);
        out.push((enc & 0xff) as u8);
    } else {
        out.push(BC_INT32);
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend_from_slice(bytes);
    out
}

/// Emits minimal unaligned word-store instructions to write compile-time constant `bytes` to `p`.
fn emit_const_write(bytes: &[u8]) -> TokenStream2 {
    let n = bytes.len();
    match n {
        0 => quote! {},
        1 => {
            let b0 = bytes[0];
            quote! { p = ::rubbo_jsonb::codec::write_u8(p, #b0); }
        }
        2 => {
            let (b0, b1) = (bytes[0], bytes[1]);
            quote! { p = ::rubbo_jsonb::codec::write_u16_ne(p, u16::from_ne_bytes([#b0, #b1])); }
        }
        3..=4 => {
            let mut arr = [0u8; 4];
            arr[..n].copy_from_slice(bytes);
            let [b0, b1, b2, b3] = arr;
            quote! { p = ::rubbo_jsonb::codec::write_u32_partial(p, u32::from_ne_bytes([#b0, #b1, #b2, #b3]), #n); }
        }
        5..=8 => {
            let mut arr = [0u8; 8];
            arr[..n].copy_from_slice(bytes);
            let [b0, b1, b2, b3, b4, b5, b6, b7] = arr;
            quote! { p = ::rubbo_jsonb::codec::write_u64_partial(p, u64::from_ne_bytes([#b0, #b1, #b2, #b3, #b4, #b5, #b6, #b7]), #n); }
        }
        9..=16 => {
            let first = emit_const_write(&bytes[..8]);
            let rest = emit_const_write(&bytes[8..]);
            quote! { #first #rest }
        }
        _ => {
            quote! { p = ::rubbo_jsonb::codec::write_const_bytes(p, &[#(#bytes),*]); }
        }
    }
}

/// Emits a single-word (or 2-word overlap) endian-neutral comparison for pre-encoded wire key bytes.
fn emit_key_match(bytes: &[u8]) -> TokenStream2 {
    let n = bytes.len();
    match n {
        1..=3 => {
            let mut exp = [0u8; 4];
            let mut mask = [0u8; 4];
            exp[..n].copy_from_slice(bytes);
            for m in &mut mask[..n] {
                *m = 0xff;
            }
            let [e0, e1, e2, e3] = exp;
            let [m0, m1, m2, m3] = mask;
            quote! {
                ::rubbo_jsonb::codec::match_key_u32(
                    cur,
                    end,
                    u32::from_ne_bytes([#e0, #e1, #e2, #e3]),
                    u32::from_ne_bytes([#m0, #m1, #m2, #m3]),
                )
            }
        }
        4 => {
            let [e0, e1, e2, e3] = [bytes[0], bytes[1], bytes[2], bytes[3]];
            quote! {
                ::rubbo_jsonb::codec::match_key_u32_exact(
                    cur,
                    end,
                    u32::from_ne_bytes([#e0, #e1, #e2, #e3]),
                )
            }
        }
        5..=7 => {
            let mut exp = [0u8; 8];
            let mut mask = [0u8; 8];
            exp[..n].copy_from_slice(bytes);
            for m in &mut mask[..n] {
                *m = 0xff;
            }
            let [e0, e1, e2, e3, e4, e5, e6, e7] = exp;
            let [m0, m1, m2, m3, m4, m5, m6, m7] = mask;
            quote! {
                ::rubbo_jsonb::codec::match_key_u64(
                    cur,
                    end,
                    u64::from_ne_bytes([#e0, #e1, #e2, #e3, #e4, #e5, #e6, #e7]),
                    u64::from_ne_bytes([#m0, #m1, #m2, #m3, #m4, #m5, #m6, #m7]),
                )
            }
        }
        8 => {
            let [e0, e1, e2, e3, e4, e5, e6, e7] = [
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ];
            quote! {
                ::rubbo_jsonb::codec::match_key_u64_exact(
                    cur,
                    end,
                    u64::from_ne_bytes([#e0, #e1, #e2, #e3, #e4, #e5, #e6, #e7]),
                )
            }
        }
        9..=16 => {
            let [a0, a1, a2, a3, a4, a5, a6, a7] = [
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ];
            let tail = &bytes[n - 8..];
            let [b0, b1, b2, b3, b4, b5, b6, b7] = [
                tail[0], tail[1], tail[2], tail[3], tail[4], tail[5], tail[6], tail[7],
            ];
            quote! {
                ::rubbo_jsonb::codec::match_key_u64_overlap(
                    cur,
                    end,
                    u64::from_ne_bytes([#a0, #a1, #a2, #a3, #a4, #a5, #a6, #a7]),
                    u64::from_ne_bytes([#b0, #b1, #b2, #b3, #b4, #b5, #b6, #b7]),
                    #n,
                )
            }
        }
        _ => {
            quote! {
                ::rubbo_jsonb::codec::match_key_slice(cur, end, &[#(#bytes),*])
            }
        }
    }
}

struct ParsedField<'a> {
    ident: &'a Ident,
    ty: &'a Type,
    wire_name: String,
    wire_bytes: Vec<u8>,
    use_default: bool,
    skip_ser: bool,
    skip_de: bool,
}

fn expand_encode(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let name = &input.ident;
    let container = parse_container_attrs(&input.attrs)?;

    let data_struct = match &input.data {
        Data::Struct(s) => s,
        _ => {
            return Err(syn::Error::new_spanned(
                input,
                "JsonbEncode currently supports structs",
            ));
        }
    };

    let mut generics = input.generics.clone();
    for param in &mut generics.params {
        if let GenericParam::Type(tp) = param {
            tp.bounds
                .push(syn::parse_quote!(::rubbo_jsonb::codec::JsonbEncode));
        }
    }
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    match &data_struct.fields {
        Fields::Named(fields_named) => {
            let mut fields = Vec::new();
            for f in &fields_named.named {
                let attrs = parse_field_attrs(&f.attrs)?;
                let ident = f.ident.as_ref().unwrap();
                let raw_name = ident.to_string();
                let clean_name = raw_name.strip_prefix("r#").unwrap_or(&raw_name);
                let wire_name = attrs
                    .rename
                    .clone()
                    .unwrap_or_else(|| apply_rename_all(clean_name, container.rename_all.as_deref()));
                let wire_bytes = encode_jsonb_key_bytes(&wire_name);
                fields.push(ParsedField {
                    ident,
                    ty: &f.ty,
                    wire_name,
                    wire_bytes,
                    use_default: attrs.default || container.default_all,
                    skip_ser: attrs.skip || attrs.skip_serializing,
                    skip_de: attrs.skip || attrs.skip_deserializing,
                });
            }

            let ser_fields: Vec<&ParsedField> = fields.iter().filter(|f| !f.skip_ser).collect();

            // Compute fixed overhead (BC_OBJECT + all key wire bytes + BC_OBJECT_END)
            let mut key_bytes_total: usize = 2; // BC_OBJECT + BC_OBJECT_END
            for f in &ser_fields {
                key_bytes_total += f.wire_bytes.len();
            }

            let fixed_checks: Vec<TokenStream2> = ser_fields
                .iter()
                .map(|f| {
                    let ty = f.ty;
                    quote! { <#ty as ::rubbo_jsonb::codec::JsonbEncode>::IS_FIXED_SIZE }
                })
                .collect();

            let fixed_sizes: Vec<TokenStream2> = ser_fields
                .iter()
                .map(|f| {
                    let ty = f.ty;
                    quote! { <#ty as ::rubbo_jsonb::codec::JsonbEncode>::FIXED_MAX_SIZE }
                })
                .collect();

            let size_steps: Vec<TokenStream2> = ser_fields
                .iter()
                .map(|f| {
                    let ident = f.ident;
                    let ty = f.ty;
                    quote! {
                        if <#ty as ::rubbo_jsonb::codec::JsonbEncode>::IS_FIXED_SIZE {
                            total = total.wrapping_add(<#ty as ::rubbo_jsonb::codec::JsonbEncode>::FIXED_MAX_SIZE);
                        } else {
                            let fsz = ::rubbo_jsonb::codec::JsonbEncode::jsonb_checked_max_size(&self.#ident)?;
                            total = total.checked_add(fsz).ok_or_else(|| {
                                ::rubbo_jsonb::error::TinyError::unsupported("Encoded size overflow".to_string())
                            })?;
                        }
                    }
                })
                .collect();

            // Fuse BC_OBJECT into field 0's key bytes for one fewer store!
            let mut encode_steps = Vec::new();
            if ser_fields.is_empty() {
                encode_steps.push(quote! {
                    p = ::rubbo_jsonb::codec::write_u16_ne(
                        p,
                        u16::from_ne_bytes([::rubbo_jsonb::constants::BC_OBJECT, ::rubbo_jsonb::constants::BC_OBJECT_END]),
                    );
                });
            } else {
                for (idx, f) in ser_fields.iter().enumerate() {
                    let ident = f.ident;
                    let key_write = if idx == 0 {
                        let mut fused = Vec::with_capacity(1 + f.wire_bytes.len());
                        fused.push(BC_OBJECT);
                        fused.extend_from_slice(&f.wire_bytes);
                        emit_const_write(&fused)
                    } else {
                        emit_const_write(&f.wire_bytes)
                    };
                    encode_steps.push(quote! {
                        #key_write
                        p = ::rubbo_jsonb::codec::JsonbEncode::jsonb_encode_unchecked(&self.#ident, p);
                    });
                }
                encode_steps.push(quote! {
                    p = ::rubbo_jsonb::codec::write_u8(p, ::rubbo_jsonb::constants::BC_OBJECT_END);
                });
            }

            let is_fixed_expr = if fixed_checks.is_empty() {
                quote! { true }
            } else {
                quote! { #(#fixed_checks)&&* }
            };

            let fixed_max_expr = if fixed_sizes.is_empty() {
                quote! { #key_bytes_total }
            } else {
                quote! { #key_bytes_total #(+ #fixed_sizes)* }
            };

            Ok(quote! {
                impl #impl_generics ::rubbo_jsonb::codec::JsonbEncode for #name #ty_generics #where_clause {
                    const IS_FIXED_SIZE: bool = #is_fixed_expr;
                    const FIXED_MAX_SIZE: usize = #fixed_max_expr;

                    #[inline(always)]
                    fn jsonb_checked_max_size(&self) -> ::rubbo_jsonb::error::FastResult<usize> {
                        if Self::IS_FIXED_SIZE {
                            return Ok(Self::FIXED_MAX_SIZE);
                        }
                        let mut total: usize = #key_bytes_total;
                        #(#size_steps)*
                        Ok(total)
                    }

                    #[inline(always)]
                    unsafe fn jsonb_encode_unchecked(&self, mut p: *mut u8) -> *mut u8 {
                        unsafe {
                            #(#encode_steps)*
                            p
                        }
                    }
                }
            })
        }
        Fields::Unnamed(fields_unnamed) => {
            let count = fields_unnamed.unnamed.len();
            if count == 1 {
                let ty = &fields_unnamed.unnamed[0].ty;
                return Ok(quote! {
                    impl #impl_generics ::rubbo_jsonb::codec::JsonbEncode for #name #ty_generics #where_clause {
                        const IS_FIXED_SIZE: bool = <#ty as ::rubbo_jsonb::codec::JsonbEncode>::IS_FIXED_SIZE;
                        const FIXED_MAX_SIZE: usize = <#ty as ::rubbo_jsonb::codec::JsonbEncode>::FIXED_MAX_SIZE;

                        #[inline(always)]
                        fn jsonb_checked_max_size(&self) -> ::rubbo_jsonb::error::FastResult<usize> {
                            ::rubbo_jsonb::codec::JsonbEncode::jsonb_checked_max_size(&self.0)
                        }

                        #[inline(always)]
                        unsafe fn jsonb_encode_unchecked(&self, p: *mut u8) -> *mut u8 {
                            unsafe { ::rubbo_jsonb::codec::JsonbEncode::jsonb_encode_unchecked(&self.0, p) }
                        }
                    }
                });
            }
            let indices: Vec<syn::Index> = (0..count).map(syn::Index::from).collect();
            let tys: Vec<&Type> = fields_unnamed.unnamed.iter().map(|f| &f.ty).collect();
            let header_size: usize = if count <= 15 { 1 } else { 6 };
            Ok(quote! {
                impl #impl_generics ::rubbo_jsonb::codec::JsonbEncode for #name #ty_generics #where_clause {
                    const IS_FIXED_SIZE: bool = true #(&& <#tys as ::rubbo_jsonb::codec::JsonbEncode>::IS_FIXED_SIZE)*;
                    const FIXED_MAX_SIZE: usize = #header_size #(+ <#tys as ::rubbo_jsonb::codec::JsonbEncode>::FIXED_MAX_SIZE)*;

                    #[inline(always)]
                    fn jsonb_checked_max_size(&self) -> ::rubbo_jsonb::error::FastResult<usize> {
                        if Self::IS_FIXED_SIZE {
                            return Ok(Self::FIXED_MAX_SIZE);
                        }
                        let mut total: usize = #header_size;
                        #(
                            total = total.checked_add(
                                ::rubbo_jsonb::codec::JsonbEncode::jsonb_checked_max_size(&self.#indices)?
                            ).ok_or_else(|| {
                                ::rubbo_jsonb::error::TinyError::unsupported("Encoded size overflow".to_string())
                            })?;
                        )*
                        Ok(total)
                    }

                    #[inline(always)]
                    unsafe fn jsonb_encode_unchecked(&self, mut p: *mut u8) -> *mut u8 {
                        unsafe {
                            p = ::rubbo_jsonb::codec::write_array_header_unchecked(p, #count);
                            #(
                                p = ::rubbo_jsonb::codec::JsonbEncode::jsonb_encode_unchecked(&self.#indices, p);
                            )*
                            p
                        }
                    }
                }
            })
        }
        Fields::Unit => Ok(quote! {
            impl #impl_generics ::rubbo_jsonb::codec::JsonbEncode for #name #ty_generics #where_clause {
                const IS_FIXED_SIZE: bool = true;
                const FIXED_MAX_SIZE: usize = 1;

                #[inline(always)]
                fn jsonb_checked_max_size(&self) -> ::rubbo_jsonb::error::FastResult<usize> {
                    Ok(1)
                }

                #[inline(always)]
                unsafe fn jsonb_encode_unchecked(&self, p: *mut u8) -> *mut u8 {
                    unsafe { ::rubbo_jsonb::codec::write_u8(p, ::rubbo_jsonb::constants::BC_NULL) }
                }
            }
        }),
    }
}

fn build_decode_generics(generics: &Generics) -> (Generics, Lifetime) {
    let existing_lts: Vec<Lifetime> = generics
        .params
        .iter()
        .filter_map(|p| match p {
            GenericParam::Lifetime(lp) => Some(lp.lifetime.clone()),
            _ => None,
        })
        .collect();

    let mut out = generics.clone();
    let de_lt = if existing_lts.len() == 1 {
        existing_lts[0].clone()
    } else {
        let lt = Lifetime::new("'__jsonb_de", Span::call_site());
        let mut lp = LifetimeParam::new(lt.clone());
        for existing in &existing_lts {
            lp.bounds.push(existing.clone());
        }
        out.params.insert(0, GenericParam::Lifetime(lp));
        lt
    };

    for param in &mut out.params {
        if let GenericParam::Type(tp) = param {
            tp.bounds
                .push(syn::parse_quote!(::rubbo_jsonb::codec::JsonbDecode<#de_lt>));
        }
    }

    (out, de_lt)
}

fn expand_decode(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let name = &input.ident;
    let container = parse_container_attrs(&input.attrs)?;

    let data_struct = match &input.data {
        Data::Struct(s) => s,
        _ => {
            return Err(syn::Error::new_spanned(
                input,
                "JsonbDecode currently supports structs",
            ));
        }
    };

    let (de_generics, de_lt) = build_decode_generics(&input.generics);
    let (impl_generics, _, where_clause) = de_generics.split_for_impl();
    let (_, ty_generics, _) = input.generics.split_for_impl();

    match &data_struct.fields {
        Fields::Named(fields_named) => {
            let mut fields = Vec::new();
            for f in &fields_named.named {
                let attrs = parse_field_attrs(&f.attrs)?;
                let ident = f.ident.as_ref().unwrap();
                let raw_name = ident.to_string();
                let clean_name = raw_name.strip_prefix("r#").unwrap_or(&raw_name);
                let wire_name = attrs
                    .rename
                    .clone()
                    .unwrap_or_else(|| apply_rename_all(clean_name, container.rename_all.as_deref()));
                let wire_bytes = encode_jsonb_key_bytes(&wire_name);
                fields.push(ParsedField {
                    ident,
                    ty: &f.ty,
                    wire_name,
                    wire_bytes,
                    use_default: attrs.default || container.default_all,
                    skip_ser: attrs.skip || attrs.skip_serializing,
                    skip_de: attrs.skip || attrs.skip_deserializing,
                });
            }

            let fast_steps: Vec<TokenStream2> = fields
                .iter()
                .map(|f| {
                    let ident = f.ident;
                    let ty = f.ty;
                    if f.skip_de {
                        return quote! {
                            let #ident: #ty = ::core::default::Default::default();
                        };
                    }
                    let key_match = emit_key_match(&f.wire_bytes);
                    let wire_len = f.wire_bytes.len();
                    quote! {
                        if !unsafe { #key_match } {
                            r.exit_recursion();
                            return __jsonb_decode_slow::<#de_lt>(p, end, r);
                        }
                        cur = unsafe { cur.add(#wire_len) };
                        let #ident = match <#ty as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::jsonb_decode_cursor(&mut cur, end, r) {
                            Ok(v) => v,
                            Err(e) => {
                                r.exit_recursion();
                                return Err(e);
                            }
                        };
                    }
                })
                .collect();

            // Wait: if generic type params exist on the struct, an inner fn cannot capture outer generics,
            // so we emit an inlineable helper closure or associated method in a private helper trait / block!
            // Actually an `impl` method on `Self` has full access to all struct generics & lifetimes!
            let slow_var_idents: Vec<Ident> = fields
                .iter()
                .map(|f| format_ident!("__field_{}", f.ident))
                .collect();

            let slow_decls: Vec<TokenStream2> = fields
                .iter()
                .zip(slow_var_idents.iter())
                .map(|(f, var)| {
                    let ty = f.ty;
                    quote! { let mut #var: Option<#ty> = None; }
                })
                .collect();

            let slow_arms: Vec<TokenStream2> = fields
                .iter()
                .zip(slow_var_idents.iter())
                .filter(|(f, _)| !f.skip_de)
                .map(|(f, var)| {
                    let ty = f.ty;
                    let wire_name = &f.wire_name;
                    quote! {
                        #wire_name => {
                            let mut cp = r.cur;
                            let val = <#ty as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::jsonb_decode_cursor(&mut cp, end, r)?;
                            r.cur = cp;
                            #var = Some(val);
                        }
                    }
                })
                .collect();

            let slow_extracts: Vec<TokenStream2> = fields
                .iter()
                .zip(slow_var_idents.iter())
                .map(|(f, var)| {
                    let ident = f.ident;
                    let ty = f.ty;
                    let wire_name = &f.wire_name;
                    if f.skip_de || f.use_default {
                        quote! {
                            #ident: #var.unwrap_or_else(::core::default::Default::default)
                        }
                    } else {
                        quote! {
                            #ident: match #var {
                                Some(v) => v,
                                None => match <#ty as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::jsonb_missing_default() {
                                    Some(v) => v,
                                    None => {
                                        return Err(::rubbo_jsonb::error::TinyError::message(
                                            format!("missing field `{}`", #wire_name)
                                        ));
                                    }
                                },
                            }
                        }
                    }
                })
                .collect();

            let all_idents: Vec<&Ident> = fields.iter().map(|f| f.ident).collect();
            let may_recurse_checks: Vec<TokenStream2> = fields
                .iter()
                .filter(|f| !f.skip_de)
                .map(|f| {
                    let ty = f.ty;
                    quote! { <#ty as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::MAY_RECURSE }
                })
                .collect();
            let may_recurse_expr = if may_recurse_checks.is_empty() {
                quote! { false }
            } else {
                quote! { #(#may_recurse_checks)||* }
            };

            // Fuse BC_OBJECT into the very first non-skipped field's key comparison!
            let first_active_idx = fields.iter().position(|f| !f.skip_de);
            let mut fast_steps_fixed = Vec::new();

            if let Some(first_idx) = first_active_idx {
                for (idx, f) in fields.iter().enumerate() {
                    let ident = f.ident;
                    let ty = f.ty;
                    if f.skip_de {
                        fast_steps_fixed.push(quote! {
                            let #ident: #ty = ::core::default::Default::default();
                        });
                        continue;
                    }
                    if idx == first_idx {
                        let mut fused = Vec::with_capacity(1 + f.wire_bytes.len());
                        fused.push(BC_OBJECT);
                        fused.extend_from_slice(&f.wire_bytes);
                        let key_match = emit_key_match(&fused);
                        let fused_len = fused.len();
                        fast_steps_fixed.push(quote! {
                            if !unsafe { #key_match } {
                                if <Self as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::MAY_RECURSE {
                                    r.exit_recursion();
                                }
                                let (val, next_p) = <Self as __JsonbDecodeSlow<#de_lt>>::__jsonb_decode_slow(start, end, r)?;
                                *p = next_p;
                                return Ok(val);
                            }
                            cur = unsafe { cur.add(#fused_len) };
                            let #ident = match <#ty as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::jsonb_decode_cursor(&mut cur, end, r) {
                                Ok(v) => v,
                                Err(e) => {
                                    if <Self as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::MAY_RECURSE {
                                        r.exit_recursion();
                                    }
                                    return Err(e);
                                }
                            };
                        });
                    } else {
                        let key_match = emit_key_match(&f.wire_bytes);
                        let wire_len = f.wire_bytes.len();
                        fast_steps_fixed.push(quote! {
                            if !unsafe { #key_match } {
                                if <Self as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::MAY_RECURSE {
                                    r.exit_recursion();
                                }
                                let (val, next_p) = <Self as __JsonbDecodeSlow<#de_lt>>::__jsonb_decode_slow(start, end, r)?;
                                *p = next_p;
                                return Ok(val);
                            }
                            cur = unsafe { cur.add(#wire_len) };
                            let #ident = match <#ty as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::jsonb_decode_cursor(&mut cur, end, r) {
                                Ok(v) => v,
                                Err(e) => {
                                    if <Self as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::MAY_RECURSE {
                                        r.exit_recursion();
                                    }
                                    return Err(e);
                                }
                            };
                        });
                    }
                }
            } else {
                // Empty struct (or all fields skipped): match [BC_OBJECT, BC_OBJECT_END]
                let empty_match = emit_key_match(&[BC_OBJECT]);
                fast_steps_fixed.push(quote! {
                    if !unsafe { #empty_match } {
                        let (val, next_p) = <Self as __JsonbDecodeSlow<#de_lt>>::__jsonb_decode_slow(start, end, r)?;
                        *p = next_p;
                        return Ok(val);
                    }
                    cur = unsafe { cur.add(1) };
                });
                for f in &fields {
                    let ident = f.ident;
                    let ty = f.ty;
                    fast_steps_fixed.push(quote! {
                        let #ident: #ty = ::core::default::Default::default();
                    });
                }
            }
            let _ = fast_steps;

            Ok(quote! {
                const _: () = {
                    trait __JsonbDecodeSlow<#de_lt>: Sized {
                        fn __jsonb_decode_slow(
                            start: *const u8,
                            end: *const u8,
                            r: &mut ::rubbo_jsonb::codec::Reader<#de_lt>,
                        ) -> ::rubbo_jsonb::error::FastResult<(Self, *const u8)>;
                    }

                    impl #impl_generics __JsonbDecodeSlow<#de_lt> for #name #ty_generics #where_clause {
                        #[cold]
                        #[inline(never)]
                        fn __jsonb_decode_slow(
                            start: *const u8,
                            end: *const u8,
                            r: &mut ::rubbo_jsonb::codec::Reader<#de_lt>,
                        ) -> ::rubbo_jsonb::error::FastResult<(Self, *const u8)> {
                            r.cur = start;
                            r.expect_object_start()?;
                            r.enter_recursion()?;
                            #(#slow_decls)*
                            let loop_res: ::rubbo_jsonb::error::FastResult<()> = (|| {
                                while !r.consume_object_end()? {
                                    let key = r.read_object_key()?;
                                    match key.as_ref() {
                                        #(#slow_arms)*
                                        _ => {
                                            r.skip_value()?;
                                        }
                                    }
                                }
                                Ok(())
                            })();
                            r.exit_recursion();
                            let end_p = r.cur;
                            loop_res?;
                            Ok((
                                Self {
                                    #(#slow_extracts),*
                                },
                                end_p,
                            ))
                        }
                    }

                    impl #impl_generics ::rubbo_jsonb::codec::JsonbDecode<#de_lt> for #name #ty_generics #where_clause {
                        const MAY_RECURSE: bool = #may_recurse_expr;

                        #[inline(always)]
                        fn jsonb_decode_cursor(
                            p: &mut *const u8,
                            end: *const u8,
                            r: &mut ::rubbo_jsonb::codec::Reader<#de_lt>,
                        ) -> ::rubbo_jsonb::error::FastResult<Self> {
                            let start = *p;
                            if <Self as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::MAY_RECURSE {
                                r.enter_recursion()?;
                            }
                            let mut cur = start;
                            #(#fast_steps_fixed)*
                            if cur >= end || unsafe { *cur } != ::rubbo_jsonb::constants::BC_OBJECT_END {
                                if <Self as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::MAY_RECURSE {
                                    r.exit_recursion();
                                }
                                let (val, next_p) = <Self as __JsonbDecodeSlow<#de_lt>>::__jsonb_decode_slow(start, end, r)?;
                                *p = next_p;
                                return Ok(val);
                            }
                            *p = unsafe { cur.add(1) };
                            if <Self as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::MAY_RECURSE {
                                r.exit_recursion();
                            }
                            Ok(Self {
                                #(#all_idents),*
                            })
                        }
                    }
                };
            })
        }
        Fields::Unnamed(fields_unnamed) => {
            let count = fields_unnamed.unnamed.len();
            if count == 1 {
                let ty = &fields_unnamed.unnamed[0].ty;
                return Ok(quote! {
                    impl #impl_generics ::rubbo_jsonb::codec::JsonbDecode<#de_lt> for #name #ty_generics #where_clause {
                        #[inline(always)]
                        fn jsonb_decode_cursor(
                            p: &mut *const u8,
                            end: *const u8,
                            r: &mut ::rubbo_jsonb::codec::Reader<#de_lt>,
                        ) -> ::rubbo_jsonb::error::FastResult<Self> {
                            let v = <#ty as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::jsonb_decode_cursor(p, end, r)?;
                            Ok(Self(v))
                        }
                    }
                });
            }
            let tys: Vec<&Type> = fields_unnamed.unnamed.iter().map(|f| &f.ty).collect();
            let vars: Vec<Ident> = (0..count).map(|i| format_ident!("__v{}", i)).collect();
            Ok(quote! {
                impl #impl_generics ::rubbo_jsonb::codec::JsonbDecode<#de_lt> for #name #ty_generics #where_clause {
                    #[inline(always)]
                    fn jsonb_decode_cursor(
                        p: &mut *const u8,
                        end: *const u8,
                        r: &mut ::rubbo_jsonb::codec::Reader<#de_lt>,
                    ) -> ::rubbo_jsonb::error::FastResult<Self> {
                        r.cur = *p;
                        if r.peek()? == ::rubbo_jsonb::constants::BC_TYPED_ANY {
                            r.skip_typed_any()?;
                        }
                        let b = r.next_byte()?;
                        let len = {
                            let fix = b.wrapping_sub(::rubbo_jsonb::constants::BC_ARRAY_FIX_0);
                            if fix <= 15 {
                                fix as usize
                            } else if b == ::rubbo_jsonb::constants::BC_ARRAY {
                                r.read_len()?
                            } else {
                                return Err(::rubbo_jsonb::error::TinyError::syntax());
                            }
                        };
                        if len != #count {
                            return Err(::rubbo_jsonb::error::TinyError::syntax());
                        }
                        r.enter_recursion()?;
                        let mut cur = r.cur;
                        let res = (|| {
                            #(
                                let #vars = <#tys as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::jsonb_decode_cursor(&mut cur, end, r)?;
                            )*
                            Ok(Self(#(#vars),*))
                        })();
                        r.exit_recursion();
                        *p = cur;
                        r.cur = cur;
                        res
                    }
                }
            })
        }
        Fields::Unit => Ok(quote! {
            impl #impl_generics ::rubbo_jsonb::codec::JsonbDecode<#de_lt> for #name #ty_generics #where_clause {
                #[inline(always)]
                fn jsonb_decode_cursor(
                    p: &mut *const u8,
                    end: *const u8,
                    r: &mut ::rubbo_jsonb::codec::Reader<#de_lt>,
                ) -> ::rubbo_jsonb::error::FastResult<Self> {
                    <() as ::rubbo_jsonb::codec::JsonbDecode<#de_lt>>::jsonb_decode_cursor(p, end, r)?;
                    Ok(Self)
                }
            }
        }),
    }
}
