use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, ItemTrait};
use crate::args::ServiceArgs;
use crate::utils::{to_camel_case, get_java_signature};

pub fn expand(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args as ServiceArgs);
    let mut item = parse_macro_input!(input as ItemTrait);
    
    let trait_name = &item.ident;
    let trait_name_str = trait_name.to_string();
    
    // Default values
    let group = args.group.unwrap_or_else(|| "".to_string());
    let version = args.version.unwrap_or_else(|| "".to_string());
    let interface_name = args.name.unwrap_or_else(|| trait_name_str.clone());
    let timeout = args.timeout;

    let proxy_name = syn::Ident::new(&format!("{}Proxy", trait_name), trait_name.span());

    // Generate methods for Proxy
    let mut proxy_methods = Vec::new();
    
    // We need to iterate over the items to generate proxy methods AND update the trait definition
    for trait_item in &mut item.items {
        if let syn::TraitItem::Fn(method) = trait_item {
            let method_name = &method.sig.ident;
            let method_name_str = method_name.to_string();
            let camel_case_name = to_camel_case(&method_name_str);
            
            let inputs = &mut method.sig.inputs;
            let original_output = &method.sig.output;
            
            // Capture original return type for proxy generation
            let original_return_type = match original_output {
                syn::ReturnType::Default => quote! { () },
                syn::ReturnType::Type(_, ty) => quote! { #ty },
            };

            // Modify trait method signature to return Result
            match &mut method.sig.output {
                syn::ReturnType::Default => {
                    method.sig.output = syn::parse_quote!(-> rubbo_core::Result<()>);
                },
                syn::ReturnType::Type(_, ty) => {
                    method.sig.output = syn::parse_quote!(-> rubbo_core::Result<#ty>);
                }
            }
            
            // Invoke logic with timeout
            let invoke_block = if let Some(ms) = timeout {
                quote! {
                    let invoke_fut = self.invoker.invoke(req);
                    let resp = match tokio::time::timeout(std::time::Duration::from_millis(#ms), invoke_fut).await {
                        Ok(res) => res.map_err(|e| rubbo_core::Error::Rpc(e.to_string()))?,
                        Err(_) => return Err(rubbo_core::Error::Timeout(format!("RPC timeout after {}ms", #ms))),
                    };
                }
            } else {
                quote! {
                    let resp = self.invoker.invoke(req).await.map_err(|e| rubbo_core::Error::Rpc(e.to_string()))?;
                }
            };
            
            // Collect argument names and types
            let mut args_pats = Vec::new();
            let mut args_types = Vec::new();
            let mut args_java_types = Vec::new();

            for input in inputs.iter_mut().skip(1) { // Skip &self
                match input {
                    syn::FnArg::Typed(pat_type) => {
                        // Extract attributes
                        let mut java_type = None;
                        let mut keep_attrs = Vec::new();
                        
                        for attr in &pat_type.attrs {
                            if attr.path().is_ident("rubbo") {
                                // Parse #[rubbo(type = "value")]
                                let _ = attr.parse_nested_meta(|meta| {
                                    if meta.path.is_ident("type") {
                                        let value = meta.value()?;
                                        let s: syn::LitStr = value.parse()?;
                                        java_type = Some(s.value());
                                        Ok(())
                                    } else {
                                        Err(meta.error("unsupported attribute"))
                                    }
                                });
                            } else {
                                keep_attrs.push(attr.clone());
                            }
                        }
                        pat_type.attrs = keep_attrs;

                        args_pats.push(pat_type.pat.clone()); // Clone pat because we are borrowing mutable inputs
                        args_types.push(pat_type.ty.clone()); // Clone ty
                        args_java_types.push(java_type);
                    },
                    _ => panic!("Method {} must have typed arguments", method_name_str),
                }
            }
            
            // Generate arg_types string
            let package_name = if let Some(idx) = interface_name.rfind('.') {
                &interface_name[0..idx]
            } else {
                ""
            };
            let mut signature_string = String::new();
            for (i, ty) in args_types.iter().enumerate() {
                 if let Some(java_type) = &args_java_types[i] {
                     // Use manually specified type
                     if java_type.starts_with("L") && java_type.ends_with(";") {
                         signature_string.push_str(java_type);
                     } else {
                         // Convert class name to signature
                         let path = java_type.replace('.', "/");
                         signature_string.push_str(&format!("L{};", path));
                     }
                 } else {
                     signature_string.push_str(&get_java_signature(ty, package_name));
                 }
            }

            // Generate serialization logic for each argument
            let args_serialization = args_pats.iter().map(|pat| {
                quote! {
                    let arg_bytes = serializer.serialize(&#pat)
                         .map_err(|e| rubbo_core::Error::Serialization(serde_json::Error::custom(e.to_string())))?;
                    args_vec.push(arg_bytes);
                }
            });

            proxy_methods.push(quote! {
               async fn #method_name(&self, #(#args_pats: #args_types),*) -> rubbo_core::Result<#original_return_type> {
                   use serde::ser::Error as _;
                   
                   // 1. Serialize args
                   let url = self.invoker.url();
                   let serialization_name = url.get_param("serialization")
                       .map(|s| s.as_str())
                       .unwrap_or("fastjson");

                   let serializer = rubbo::rubbo_serialization::get_serializer(serialization_name)
                        .ok_or_else(|| rubbo_core::Error::Serialization(serde_json::Error::custom(format!("Serializer not found: {}", serialization_name))))?;
                   
                   let mut args_vec = Vec::new();
                   #(#args_serialization)*

                   // 2. Build Request
                   let mut req = rubbo_core::Request::new(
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
                        return Err(rubbo_core::Error::Rpc(exc));
                    }
                    
                    if std::any::TypeId::of::<#original_return_type>() == std::any::TypeId::of::<()>() {
                        return Ok(unsafe { std::mem::transmute_copy(&()) });
                    }

                    let value = resp.value.as_ref().ok_or_else(|| rubbo_core::Error::Rpc("Response value is empty".to_string()))?;
                    let result: #original_return_type = serializer.deserialize(value)
                        .map_err(|e| rubbo_core::Error::Serialization(serde_json::Error::custom(e.to_string())))?;
                       
                    Ok(result)
                }
            });
        }
    }

    let timeout_val = match timeout {
        Some(t) => quote! { Some(#t) },
        None => quote! { None },
    };

    let expanded = quote! {
        #[async_trait::async_trait]
        #item // Modified trait (now returns Result)
        
        pub struct #proxy_name {
            pub invoker: std::sync::Arc<Box<dyn rubbo_core::Invoker>>,
        }
        
        #[async_trait::async_trait]
        impl #trait_name for #proxy_name {
            #(#proxy_methods)*
        }
        
        impl rubbo_core::RubboReference for dyn #trait_name {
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
            fn create_stub(invoker: std::sync::Arc<Box<dyn rubbo_core::Invoker>>) -> std::sync::Arc<Self> {
                std::sync::Arc::new(#proxy_name { invoker })
            }
        }
    };
    
    TokenStream::from(expanded)
}
