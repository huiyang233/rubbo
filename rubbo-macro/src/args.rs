use syn::{parse::Parse, parse::ParseStream, Error, Meta, Result, Token, punctuated::Punctuated};

pub struct ServiceArgs {
    pub group: Option<String>,
    pub version: Option<String>,
    pub interface_name: Option<String>,
    pub timeout: Option<u64>,
}

impl Parse for ServiceArgs {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut group = None;
        let mut version = None;
        let mut interface_name = None;
        let mut timeout = None;

        let vars = Punctuated::<Meta, Token![,]>::parse_terminated(input)?;
        for var in vars {
            match var {
                Meta::NameValue(nv) => {
                    if nv.path.is_ident("group") {
                        if group.is_some() {
                            return Err(Error::new_spanned(nv.path, "Duplicate `group` attribute"));
                        }
                        if let syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(lit), .. }) = nv.value {
                            group = Some(lit.value());
                        } else {
                            return Err(Error::new_spanned(nv.value, "`group` must be a string literal"));
                        }
                    } else if nv.path.is_ident("version") {
                        if version.is_some() {
                            return Err(Error::new_spanned(nv.path, "Duplicate `version` attribute"));
                        }
                        if let syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(lit), .. }) = nv.value {
                            version = Some(lit.value());
                        } else {
                            return Err(Error::new_spanned(nv.value, "`version` must be a string literal"));
                        }
                    } else if nv.path.is_ident("interface_name") {
                        if interface_name.is_some() {
                            return Err(Error::new_spanned(nv.path, "Duplicate `interface_name` attribute"));
                        }
                        if let syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(lit), .. }) = nv.value {
                            interface_name = Some(lit.value());
                        } else {
                            return Err(Error::new_spanned(nv.value, "`interface_name` must be a string literal"));
                        }
                    } else if nv.path.is_ident("timeout") {
                        if timeout.is_some() {
                            return Err(Error::new_spanned(nv.path, "Duplicate `timeout` attribute"));
                        }
                        if let syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Int(lit), .. }) = nv.value {
                            timeout = Some(lit.base10_parse::<u64>()?);
                        } else {
                            return Err(Error::new_spanned(nv.value, "`timeout` must be an integer literal (ms)"));
                        }
                    } else {
                        return Err(Error::new_spanned(
                            nv.path,
                            "Unknown attribute argument; only `interface_name`, `group`, `version`, and `timeout` are supported",
                        ));
                    }
                }
                other => {
                    return Err(Error::new_spanned(other, "Expected key = value attribute argument"));
                }
            }
        }
        Ok(ServiceArgs {
            group,
            version,
            interface_name,
            timeout,
        })
    }
}
