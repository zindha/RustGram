use proc_macro::TokenStream;

/// Keeps backend functions usable as ordinary Rust while the UI is native.
#[proc_macro_attribute]
pub fn command(_attribute: TokenStream, item: TokenStream) -> TokenStream {
    item
}
