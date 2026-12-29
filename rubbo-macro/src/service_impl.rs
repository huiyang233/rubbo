use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, Error, ItemImpl};
use crate::args::ServiceArgs;
use crate::utils::{is_result_type, to_camel_case};

pub fn expand(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args as ServiceArgs);
    let mut item = parse_macro_input!(input as ItemImpl);

    if args.timeout.is_some() {
        return Error::new_spanned(&item, "`timeout` is only supported on #[rubbo::reference], not #[rubbo::service_impl]")
            .to_compile_error()
            .into();
    }

    let group = args.group.unwrap_or_default();
    let version = args.version.unwrap_or_default();

    let Some((_, trait_path, _)) = item.trait_.clone() else {
        return Error::new_spanned(&item, "#[service_impl] must be applied to `impl Trait for Struct`")
            .to_compile_error()
            .into();
    };
    let Some(trait_ident) = trait_path.segments.last().map(|s| &s.ident) else {
        return Error::new_spanned(&trait_path, "Invalid trait path")
            .to_compile_error()
            .into();
    };
    let service_name = args.interface_name.unwrap_or_else(|| trait_ident.to_string());

    let struct_type = &item.self_ty;
    let struct_name_ident = match &**struct_type {
        syn::Type::Path(p) if !p.path.segments.is_empty() => &p.path.segments.last().unwrap().ident,
        _ => {
            return Error::new_spanned(struct_type, "Unsupported target type for #[service_impl]")
                .to_compile_error()
                .into();
        }
    };

    // Unique private wrapper name per (Struct, Trait) pair to prevent collisions
    let wrapper_name = syn::Ident::new(
        &format!("__{}{}Invoker", struct_name_ident, trait_ident),
        struct_name_ident.span(),
    );

    let mut method_arms = Vec::new();
    let mut method_names = Vec::new();

    for impl_item in &mut item.items {
        if let syn::ImplItem::Fn(method) = impl_item {
            let method_name = &method.sig.ident;
            let method_name_str = method_name.to_string();
            let camel_case_name = to_camel_case(&method_name_str);

            if method_name_str != camel_case_name {
                method_names.push(method_name_str.clone());
                method_names.push(camel_case_name.clone());
            } else {
                method_names.push(method_name_str.clone());
            }

            let inputs = &method.sig.inputs;

            // Preserve native Result<T> return types so users can use `?` and return business errors;
            // otherwise wrap plain return values in Ok(res) for ergonomic/legacy compatibility.
            let already_result = match &method.sig.output {
                syn::ReturnType::Default => false,
                syn::ReturnType::Type(_, ty) => is_result_type(ty),
            };

            if !already_result {
                match &mut method.sig.output {
                    syn::ReturnType::Default => {
                        method.sig.output =
                            syn::parse_quote!(-> ::rubbo::__private::rubbo_core::Result<()>);
                    }
                    syn::ReturnType::Type(_, ty) => {
                        method.sig.output =
                            syn::parse_quote!(-> ::rubbo::__private::rubbo_core::Result<#ty>);
                    }
                }
                let original_block = &method.block;
                method.block = syn::parse_quote!({
                    let res = #original_block;
                    Ok(res)
                });
            }

            let mut args_types = Vec::new();
            for input in inputs.iter().skip(1) {
                match input {
                    syn::FnArg::Typed(pat_type) => {
                        args_types.push(&pat_type.ty);
                    }
                    other => {
                        return Error::new_spanned(other, "Service method arguments must be typed")
                            .to_compile_error()
                            .into();
                    }
                }
            }

            let args_count = args_types.len();
            let args_indices: Vec<usize> = (0..args_count).collect();

            let args_deserialization = args_types.iter().zip(args_indices.iter()).map(|(ty, i)| {
                let var_name =
                    syn::Ident::new(&format!("arg_{}", i), proc_macro2::Span::call_site());
                quote! {
                    let #var_name: #ty = serializer.deserialize(&req.args[#i])
                        .map_err(|e| ::rubbo::__private::rubbo_core::Error::Serialization(e.to_string()))?;
                }
            });

            let args_vars: Vec<syn::Ident> = (0..args_count)
                .map(|i| syn::Ident::new(&format!("arg_{}", i), proc_macro2::Span::call_site()))
                .collect();

            method_arms.push(quote! {
                #method_name_str | #camel_case_name => {
                    let serialization_name = req.context.attachments.get("serialization")
                        .map(|s| s.as_str())
                        .unwrap_or("fastjson");

                    let serializer = ::rubbo::__private::rubbo_serialization::get_serializer(serialization_name)
                        .ok_or_else(|| ::rubbo::__private::rubbo_core::Error::Serialization(
                            format!("Unsupported serialization: {}", serialization_name)
                        ))?;

                    if req.args.len() < #args_count {
                        return Ok(::rubbo::__private::rubbo_core::Response::error(format!(
                            "Invalid argument count: expected {}, got {}",
                            #args_count,
                            req.args.len()
                        )));
                    }

                    #(#args_deserialization)*

                    let result_val = self.inner.#method_name(#(#args_vars),*).await;

                    match result_val {
                        Ok(val) => {
                            let reply_bytes = serializer.serialize(&val)
                                .map_err(|e| ::rubbo::__private::rubbo_core::Error::Serialization(e.to_string()))?;
                            Ok(::rubbo::__private::rubbo_core::Response::ok(reply_bytes))
                        }
                        Err(e) => {
                            Ok(::rubbo::__private::rubbo_core::Response::error(e.to_string()))
                        }
                    }
                }
            });
        }
    }

    let methods_list = method_names.join(",");

    let expanded = quote! {
        #[::rubbo::__private::async_trait::async_trait]
        #item

        #[doc(hidden)]
        struct #wrapper_name {
            inner: #struct_name_ident,
            url: ::rubbo::__private::rubbo_core::Url,
        }

        #[::rubbo::__private::async_trait::async_trait]
        impl ::rubbo::__private::rubbo_core::Invoker for #wrapper_name {
            async fn invoke(
                &self,
                req: ::rubbo::__private::rubbo_core::Request,
            ) -> ::rubbo::__private::rubbo_core::Result<::rubbo::__private::rubbo_core::Response> {
                let method_name = req.method_name.as_str();
                match method_name {
                    #(#method_arms)*
                    _ => Ok(::rubbo::__private::rubbo_core::Response::error(
                        format!("Method {} not found", method_name)
                    )),
                }
            }

            fn url(&self) -> &::rubbo::__private::rubbo_core::Url {
                &self.url
            }
        }

        impl ::rubbo::__private::rubbo_core::RubboService for #struct_name_ident {
            fn interface_name(&self) -> String {
                #service_name.to_string()
            }
            fn group(&self) -> String {
                #group.to_string()
            }
            fn version(&self) -> String {
                #version.to_string()
            }
            fn methods(&self) -> String {
                #methods_list.to_string()
            }
            fn to_invoker(
                self: Box<Self>,
                url: ::rubbo::__private::rubbo_core::Url,
            ) -> std::sync::Arc<dyn ::rubbo::__private::rubbo_core::Invoker> {
                std::sync::Arc::new(#wrapper_name {
                    inner: *self,
                    url,
                })
            }
        }
    };

    TokenStream::from(expanded)
}
