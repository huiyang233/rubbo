use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, ItemImpl};
use crate::args::ServiceArgs;
use crate::utils::to_camel_case;

pub fn expand(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args as ServiceArgs);
    let mut item = parse_macro_input!(input as ItemImpl);
    // Default values
    let group = args.group.unwrap_or_else(|| "".to_string());
    let version = args.version.unwrap_or_else(|| "".to_string());
    
    // If name is not provided, try to use the trait name (last segment)
    let trait_path = item.trait_.clone().expect("Must be an impl Trait for Struct").1;
    let service_name = args.name.unwrap_or_else(|| {
        trait_path.segments.last().unwrap().ident.to_string()
    });
    
    let struct_type = &item.self_ty;

    // Get struct name for wrapper naming
    let struct_name_ident = if let syn::Type::Path(p) = &**struct_type {
         &p.path.segments.last().unwrap().ident
    } else {
        panic!("Unsupported struct type for service_impl");
    };

    let wrapper_name = syn::Ident::new(&format!("{}Invoker", struct_name_ident), struct_name_ident.span());

    // Generate match arms for methods AND modify the impl items to return Result
    let mut method_arms = Vec::new();
    let mut method_names = Vec::new();
    
    // We iterate over a clone of items to generate arms, but we modify the original `item` in place
    // Actually we can iterate over `item.items` mutably, but we need to generate arms too.
    // Let's modify first, then generate arms from the modified structure (knowing it returns Result).
    
    for impl_item in &mut item.items {
        if let syn::ImplItem::Fn(method) = impl_item {
            let method_name = &method.sig.ident;
            let method_name_str = method_name.to_string();
            let camel_case_name = to_camel_case(&method_name_str);
            
            // Collect method names
            if method_name_str != camel_case_name {
                 method_names.push(method_name_str.clone());
                 method_names.push(camel_case_name.clone());
            } else {
                 method_names.push(method_name_str.clone());
            }

            let inputs = &method.sig.inputs;
            
            // Modify return type and body
            match &mut method.sig.output {
                syn::ReturnType::Default => {
                    method.sig.output = syn::parse_quote!(-> rubbo_core::Result<()>);
                },
                syn::ReturnType::Type(_, ty) => {
                    method.sig.output = syn::parse_quote!(-> rubbo_core::Result<#ty>);
                }
            }
            
            let original_block = &method.block;
            method.block = syn::parse_quote!({
                let res = #original_block;
                Ok(res)
            });

            // Generate Invoker logic
            
            // Collect argument types
            let mut args_types = Vec::new();
            for input in inputs.iter().skip(1) {
                match input {
                    syn::FnArg::Typed(pat_type) => {
                        args_types.push(&pat_type.ty);
                    },
                    _ => panic!("Method {} must have typed arguments", method_name_str),
                }
            }
            
            let args_count = args_types.len();
            let args_indices: Vec<usize> = (0..args_count).collect();
            
            // Generate deserialization logic
            let args_deserialization = args_types.iter().zip(args_indices.iter()).map(|(ty, i)| {
                let var_name = syn::Ident::new(&format!("arg_{}", i), proc_macro2::Span::call_site());
                quote! {
                    let #var_name: #ty = serializer.deserialize(&req.args[#i])
                         .map_err(|e| rubbo_core::Error::Serialization(serde_json::Error::custom(e.to_string())))?;
                }
            });
            
            let args_vars: Vec<syn::Ident> = (0..args_count)
                .map(|i| syn::Ident::new(&format!("arg_{}", i), proc_macro2::Span::call_site()))
                .collect();

             method_arms.push(quote! {
                 #method_name_str | #camel_case_name => {
                     // Determine serialization from request context or default to fastjson
                     let serialization_name = req.context.attachments.get("serialization")
                         .map(|s| s.as_str())
                         .unwrap_or("fastjson");
                     
                     let serializer = rubbo::rubbo_serialization::get_serializer(serialization_name)
                          .ok_or_else(|| rubbo_core::Error::Serialization(serde_json::Error::custom(format!("Unsupported serialization: {}", serialization_name))))?;
                      
                      use serde::ser::Error as SerError; // For custom error mapping
                      
                      if req.args.len() < #args_count {
                          return Ok(rubbo_core::Response::error(format!("Invalid argument count: expected {}, got {}", #args_count, req.args.len())));
                      }
                      
                      #(#args_deserialization)*
                      
                      // Call the method, which now returns Result<T>
                      let result_val = self.inner.#method_name(#(#args_vars),*).await;
                      
                      match result_val {
                          Ok(val) => {
                              let reply_bytes = serializer.serialize(&val)
                                  .map_err(|e| rubbo_core::Error::Serialization(serde_json::Error::custom(e.to_string())))?;
                              Ok(rubbo_core::Response::ok(reply_bytes))
                          },
                          Err(e) => {
                              Ok(rubbo_core::Response::error(e.to_string()))
                          }
                      }
                 }
             });
        }
    }
    
    // Helper to generate method names list
    let methods_list = method_names.join(",");

    let expanded = quote! {
        #[async_trait::async_trait]
        #item
        
        pub struct #wrapper_name {
            inner: #struct_name_ident,
            url: rubbo_core::Url,
        }
        
        #[async_trait::async_trait]
        impl rubbo_core::Invoker for #wrapper_name {
            async fn invoke(&self, req: rubbo_core::Request) -> rubbo_core::Result<rubbo_core::Response> {
                let method_name = req.method_name.as_str();
                match method_name {
                    #(#method_arms)*
                    _ => Ok(rubbo_core::Response::error(format!("Method {} not found", method_name))),
                }
            }
            
            fn url(&self) -> &rubbo_core::Url {
                &self.url
            }
        }
        
        impl rubbo_core::RubboService for #struct_name_ident {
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
            fn to_invoker(self: Box<Self>, url: rubbo_core::Url) -> std::sync::Arc<Box<dyn rubbo_core::Invoker>> {
                std::sync::Arc::new(Box::new(#wrapper_name {
                    inner: *self,
                    url,
                }))
            }
        }
    };
    
    TokenStream::from(expanded)
}
