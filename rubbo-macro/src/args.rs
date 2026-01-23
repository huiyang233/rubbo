use syn::{parse::Parse, parse::ParseStream, Result, Token, Meta, punctuated::Punctuated};

pub struct ServiceArgs {
    pub group: Option<String>,
    pub version: Option<String>,
    pub name: Option<String>,
    pub timeout: Option<u64>,
}

impl Parse for ServiceArgs {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut group = None;
        let mut version = None;
        let mut name = None;
        let mut timeout = None;

        let vars = Punctuated::<Meta, Token![,]>::parse_terminated(input)?;
        for var in vars {
            if let Meta::NameValue(nv) = var {
                if nv.path.is_ident("group") {
                    if let syn::Expr::Lit(expr_lit) = nv.value {
                        if let syn::Lit::Str(lit) = expr_lit.lit {
                            group = Some(lit.value());
                        }
                    }
                } else if nv.path.is_ident("version") {
                    if let syn::Expr::Lit(expr_lit) = nv.value {
                        if let syn::Lit::Str(lit) = expr_lit.lit {
                            version = Some(lit.value());
                        }
                    }
                } else if nv.path.is_ident("name") || nv.path.is_ident("interface_name") {
                    if let syn::Expr::Lit(expr_lit) = nv.value {
                        if let syn::Lit::Str(lit) = expr_lit.lit {
                            name = Some(lit.value());
                        }
                    }
                } else if nv.path.is_ident("timeout") {
                    if let syn::Expr::Lit(expr_lit) = nv.value {
                        if let syn::Lit::Int(lit) = expr_lit.lit {
                            timeout = Some(lit.base10_parse::<u64>().unwrap());
                        }
                    }
                }
            }
        }
        Ok(ServiceArgs { group, version, name, timeout })
    }
}
