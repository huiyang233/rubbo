use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, ItemTrait};
use crate::args::ServiceArgs;
use crate::utils::is_result_type;

pub fn expand(args: TokenStream, input: TokenStream) -> TokenStream {
    let _args = parse_macro_input!(args as ServiceArgs);
    let mut item = parse_macro_input!(input as ItemTrait);

    // Ensure trait method signatures return rubbo Result<T> (unless user already returned Result<...>)
    for trait_item in &mut item.items {
        if let syn::TraitItem::Fn(method) = trait_item {
            match &mut method.sig.output {
                syn::ReturnType::Default => {
                    method.sig.output = syn::parse_quote!(-> ::rubbo::__private::rubbo_core::Result<()>);
                }
                syn::ReturnType::Type(_, ty) => {
                    if !is_result_type(ty) {
                        method.sig.output =
                            syn::parse_quote!(-> ::rubbo::__private::rubbo_core::Result<#ty>);
                    }
                }
            }
        }
    }

    let expanded = quote! {
        #[::rubbo::__private::async_trait::async_trait]
        #item
    };
    TokenStream::from(expanded)
}
