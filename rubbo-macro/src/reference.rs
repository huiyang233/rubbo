use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, Error, ItemTrait};
use crate::args::ServiceArgs;
use crate::utils::{extract_result_ok_type, get_java_signature, is_result_type, is_unit_type, to_camel_case};

pub fn expand(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args as ServiceArgs);
    let mut item = parse_macro_input!(input as ItemTrait);

    let trait_name = &item.ident;
    let trait_name_str = trait_name.to_string();

    // Ensure generated reference traits are `Send + Sync` so `Arc<dyn Trait>` works in `tokio::spawn`
    let has_send = item.supertraits.iter().any(|b| quote!(#b).to_string() == "Send");
    let has_sync = item.supertraits.iter().any(|b| quote!(#b).to_string() == "Sync");
    if !has_send {
        item.supertraits.push(syn::parse_quote!(Send));
    }
    if !has_sync {
        item.supertraits.push(syn::parse_quote!(Sync));
    }

    let group = args.group.unwrap_or_default();
    let version = args.version.unwrap_or_default();
    let interface_name = args.interface_name.unwrap_or_else(|| trait_name_str.clone());
    let timeout = args.timeout;

    let proxy_name = syn::Ident::new(&format!("{}Proxy", trait_name), trait_name.span());

    let mut proxy_methods = Vec::new();

    for trait_item in &mut item.items {
        if let syn::TraitItem::Fn(method) = trait_item {
            let method_name = &method.sig.ident;
            let method_name_str = method_name.to_string();
            let camel_case_name = to_camel_case(&method_name_str);

            let inputs = &mut method.sig.inputs;

            // Determine inner return type and whether it is `()` at compile time (no unsafe needed)
            let (inner_return_type, returns_unit) = match &method.sig.output {
                syn::ReturnType::Default => (quote! { () }, true),
                syn::ReturnType::Type(_, ty) => {
                    if let Some(ok_ty) = extract_result_ok_type(ty) {
                        (quote! { #ok_ty }, is_unit_type(ok_ty))
                    } else {
                        (quote! { #ty }, is_unit_type(ty))
                    }
                }
            };

            // Modify trait method signature to return rubbo Result<T> if not already Result
            match &mut method.sig.output {
                syn::ReturnType::Default => {
                    method.sig.output =
                        syn::parse_quote!(-> ::rubbo::__private::rubbo_core::Result<()>);
                }
                syn::ReturnType::Type(_, ty) => {
                    if !is_result_type(ty) {
                        method.sig.output =
                            syn::parse_quote!(-> ::rubbo::__private::rubbo_core::Result<#ty>);
                    }
                }
            }

            let invoke_block = if let Some(ms) = timeout {
                quote! {
                    let invoke_fut = self.invoker.invoke(req);
                    let resp = match ::rubbo::__private::tokio::time::timeout(
                        std::time::Duration::from_millis(#ms),
                        invoke_fut
                    ).await {
                        Ok(res) => res?,
                        Err(_) => return Err(::rubbo::__private::rubbo_core::Error::Timeout(
                            format!("RPC timeout after {}ms", #ms)
                        )),
                    };
                }
            } else {
                quote! {
                    let resp = self.invoker.invoke(req).await?;
                }
            };

            let mut args_pats = Vec::new();
            let mut args_types = Vec::new();
            let mut args_java_types = Vec::new();

            for input in inputs.iter_mut().skip(1) {
                match input {
                    syn::FnArg::Typed(pat_type) => {
                        let mut java_type = None;
                        let mut keep_attrs = Vec::new();

                        for attr in &pat_type.attrs {
                            if attr.path().is_ident("rubbo") {
                                if let Err(e) = attr.parse_nested_meta(|meta| {
                                    if meta.path.is_ident("type") {
                                        let value = meta.value()?;
                                        let s: syn::LitStr = value.parse()?;
                                        java_type = Some(s.value());
                                        Ok(())
                                    } else {
                                        Err(meta.error("unsupported #[rubbo(...)] attribute"))
                                    }
                                }) {
                                    return e.to_compile_error().into();
                                }
                            } else {
                                keep_attrs.push(attr.clone());
                            }
                        }
                        pat_type.attrs = keep_attrs;

                        args_pats.push(pat_type.pat.clone());
                        args_types.push(pat_type.ty.clone());
                        args_java_types.push(java_type);
                    }
                    other => {
                        return Error::new_spanned(other, "Method arguments must be typed")
                            .to_compile_error()
                            .into();
                    }
                }
            }

            let package_name = if let Some(idx) = interface_name.rfind('.') {
                &interface_name[0..idx]
            } else {
                ""
            };
            let mut signature_string = String::new();
            for (i, ty) in args_types.iter().enumerate() {
                if let Some(java_type) = &args_java_types[i] {
                    if java_type.starts_with('L') && java_type.ends_with(';') {
                        signature_string.push_str(java_type);
                    } else {
                        let path = java_type.replace('.', "/");
                        signature_string.push_str(&format!("L{};", path));
                    }
                } else {
                    signature_string.push_str(&get_java_signature(ty, package_name));
                }
            }

            let args_count = args_pats.len();
            let args_serialization = args_pats.iter().map(|pat| {
                quote! {
                    let arg_bytes = serializer.serialize(&#pat)
                        .map_err(|e| ::rubbo::__private::rubbo_core::Error::Serialization(e.to_string()))?;
                    args_vec.push(::rubbo::__private::bytes::Bytes::from(arg_bytes));
                }
            });

            let decode_return = if returns_unit {
                quote! { Ok(()) }
            } else {
                quote! {
                    let value = resp.value.as_ref().ok_or_else(|| {
                        ::rubbo::__private::rubbo_core::Error::Rpc("Response value is empty".to_string())
                    })?;
                    let result: #inner_return_type = serializer.deserialize(value)
                        .map_err(|e| ::rubbo::__private::rubbo_core::Error::Serialization(e.to_string()))?;
                    Ok(result)
                }
            };

            proxy_methods.push(quote! {
                async fn #method_name(
                    &self,
                    #(#args_pats: #args_types),*
                ) -> ::rubbo::__private::rubbo_core::Result<#inner_return_type> {
                    let url = self.invoker.url();
                    let serialization_name = url.get_param("serialization")
                        .map(|s| s.as_str())
                        .unwrap_or("fastjson");

                    let serializer = ::rubbo::__private::rubbo_serialization::get_serializer(serialization_name)
                        .ok_or_else(|| ::rubbo::__private::rubbo_core::Error::Serialization(
                            format!("Serializer not found: {}", serialization_name)
                        ))?;

                    let mut args_vec = Vec::with_capacity(#args_count);
                    #(#args_serialization)*

                    let mut req = ::rubbo::__private::rubbo_core::Request::new(
                        #camel_case_name.to_string(),
                    );
                    req.service_name = #interface_name.to_string();
                    req.version = #version.to_string();
                    req.arg_types = #signature_string.to_string();
                    req.args = args_vec;

                    req.context.attachments.insert("serialization".to_string(), serialization_name.to_string());
                    req.context.attachments.insert("path".to_string(), #interface_name.to_string());
                    req.context.attachments.insert("group".to_string(), #group.to_string());
                    req.context.attachments.insert("version".to_string(), #version.to_string());

                    #invoke_block

                    if let Some(exc) = resp.exception {
                        return Err(::rubbo::__private::rubbo_core::Error::Rpc(exc));
                    }

                    #decode_return
                }
            });
        }
    }

    let timeout_val = match timeout {
        Some(t) => quote! { Some(#t) },
        None => quote! { None },
    };

    let expanded = quote! {
        #[::rubbo::__private::async_trait::async_trait]
        #item

        pub struct #proxy_name {
            pub invoker: std::sync::Arc<dyn ::rubbo::__private::rubbo_core::Invoker>,
        }

        #[::rubbo::__private::async_trait::async_trait]
        impl #trait_name for #proxy_name {
            #(#proxy_methods)*
        }

        impl ::rubbo::__private::rubbo_core::RubboReference for dyn #trait_name {
            const SERVICE_KEY: &'static str = concat!(#interface_name, ":", #group, ":", #version);
            fn interface_name() -> &'static str {
                #interface_name
            }
            fn group() -> &'static str {
                #group
            }
            fn version() -> &'static str {
                #version
            }
            fn timeout() -> Option<u64> {
                #timeout_val
            }
            fn create_stub(
                invoker: std::sync::Arc<dyn ::rubbo::__private::rubbo_core::Invoker>,
            ) -> std::sync::Arc<Self> {
                std::sync::Arc::new(#proxy_name { invoker })
            }
        }
    };

    TokenStream::from(expanded)
}
