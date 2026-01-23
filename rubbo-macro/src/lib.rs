use proc_macro::TokenStream;

mod args;
mod utils;
mod service;
mod service_impl;
mod reference;

#[proc_macro_attribute]
pub fn service(args: TokenStream, input: TokenStream) -> TokenStream {
    service::expand(args, input)
}

#[proc_macro_attribute]
pub fn service_impl(args: TokenStream, input: TokenStream) -> TokenStream {
    service_impl::expand(args, input)
}

#[proc_macro_attribute]
pub fn reference(args: TokenStream, input: TokenStream) -> TokenStream {
    reference::expand(args, input)
}
