//! `#[boxed_async]`: compile an async fn's body only in the crate that
//! defines it.
//!
//! In an optimized build rustc compiles an async fn's body (a coroutine,
//! which it treats like a closure) in every crate that awaits it, like an
//! `#[inline]` function, and the copy awaits the fn's callees, whose bodies
//! get copied as well. The desktop app's root crate awaits the middle crates'
//! commands and services, and so recompiled about half of their async code:
//! a third of its release build, on the critical path of the macOS runners.
//!
//! The attribute keeps the fn's signature and turns it into a shell around a
//! boxed future made in its own crate:
//!
//! ```ignore
//! pub async fn foo(a: &A, b: B) -> R { __foo_boxed(a, b).await }
//!
//! #[inline(never)]
//! fn __foo_boxed<'__boxed, '__boxed_l0: '__boxed>(a: &'__boxed_l0 A, b: B)
//!     -> Pin<Box<dyn Future<Output = R> + Send + '__boxed>>
//! {
//!     Box::pin(__foo_impl(a, b))
//! }
//!
//! async fn __foo_impl(a: &A, b: B) -> R { /* the original body */ }
//! ```
//!
//! Another crate awaiting `foo` compiles only the shell; it links to
//! `__foo_boxed` and polls the body through the box's vtable. The cost is one
//! allocation per call, so it suits commands and services, not hot loops.
//! `#[boxed_async(?Send)]` drops the `Send` bound for a future that is not
//! `Send`.
//!
//! Callers don't change, `#[tauri::command]` (above it) sees the same async
//! fn, and `#[tracing::instrument]` and lint attributes move to the body. Not
//! for generic fns (each instantiating crate compiles those anyway) or a
//! return type that borrows from the arguments.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote, ToTokens};
use syn::parse::{Parse, ParseStream};
use syn::visit::{self, Visit};
use syn::visit_mut::{self, VisitMut};
use syn::{
    parse_macro_input, parse_quote, Attribute, FnArg, GenericParam, ItemFn, Lifetime, Meta, Pat,
    PatIdent, ReturnType, Type,
};

struct Args {
    send: bool,
}

impl Parse for Args {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.is_empty() {
            return Ok(Args { send: true });
        }
        input.parse::<syn::Token![?]>()?;
        let ident: syn::Ident = input.parse()?;
        if ident != "Send" {
            return Err(syn::Error::new(ident.span(), "expected `?Send`"));
        }
        Ok(Args { send: false })
    }
}

#[proc_macro_attribute]
pub fn boxed_async(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = parse_macro_input!(attr as Args);
    let item = parse_macro_input!(item as ItemFn);
    match expand(args, item) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn error(tokens: impl ToTokens, message: &str) -> syn::Error {
    syn::Error::new_spanned(tokens, format!("#[boxed_async]: {message}"))
}

fn expand(args: Args, item: ItemFn) -> syn::Result<TokenStream2> {
    let ItemFn {
        attrs,
        vis,
        sig,
        block,
    } = item;
    if sig.asyncness.is_none() {
        return Err(error(sig.fn_token, "expects an `async fn`"));
    }
    if sig.constness.is_some() || sig.unsafety.is_some() || sig.abi.is_some() {
        return Err(error(&sig, "expects a plain `async fn`"));
    }
    if let Some(variadic) = &sig.variadic {
        return Err(error(variadic, "expects a plain `async fn`"));
    }
    for param in &sig.generics.params {
        if !matches!(param, GenericParam::Lifetime(_)) {
            return Err(error(
                param,
                "a generic fn is compiled in every crate that instantiates it anyway",
            ));
        }
    }
    for input in &sig.inputs {
        if let FnArg::Typed(typed) = input {
            if has_impl_trait(&typed.ty) {
                return Err(error(
                    &typed.ty,
                    "an `impl Trait` argument makes the fn generic",
                ));
            }
        }
    }
    let output: Type = match &sig.output {
        ReturnType::Default => parse_quote!(()),
        ReturnType::Type(_, ty) => {
            if has_impl_trait(ty) || has_elided_lifetime(ty) {
                return Err(error(
                    ty,
                    "the return type can't be `impl Trait` or borrow from the arguments",
                ));
            }
            (**ty).clone()
        }
    };

    let name = &sig.ident;
    let boxed_name = format_ident!("__{}_boxed", name);
    let impl_name = format_ident!("__{}_impl", name);
    let is_method = matches!(sig.inputs.first(), Some(FnArg::Receiver(_)));

    // The shell's and the boxed fn's arguments are plain identifiers; the
    // body's fn keeps the original patterns. The boxed fn gives each elided
    // lifetime its own name, all outliving `'__boxed`, the future's lifetime.
    let boxed_lifetime = Lifetime::new("'__boxed", Span::call_site());
    let mut fresh = FreshLifetimes::default();
    let mut shell_sig = sig.clone();
    let mut boxed_inputs: Vec<FnArg> = Vec::new();
    let mut call_args: Vec<TokenStream2> = Vec::new();
    for (index, input) in shell_sig.inputs.iter_mut().enumerate() {
        match input {
            FnArg::Receiver(receiver) => {
                receiver.attrs.clear();
                if receiver.reference.is_none() {
                    // `mut self`: the shell only passes it on.
                    receiver.mutability = None;
                }
                let mut boxed = receiver.clone();
                if boxed.colon_token.is_none() {
                    if let Some((_, lifetime)) = &mut boxed.reference {
                        let named = match lifetime {
                            Some(lt) if lt.ident != "_" => lt.clone(),
                            _ => fresh.next(),
                        };
                        let mutability = &boxed.mutability;
                        *boxed.ty = parse_quote!(& #named #mutability Self);
                        *lifetime = Some(named);
                    }
                } else {
                    fresh.visit_type_mut(&mut boxed.ty);
                }
                boxed_inputs.push(FnArg::Receiver(boxed));
                call_args.push(quote!(self));
            }
            FnArg::Typed(typed) => {
                let ident = match &*typed.pat {
                    Pat::Ident(PatIdent {
                        ident,
                        by_ref: None,
                        subpat: None,
                        ..
                    }) => ident.clone(),
                    _ => format_ident!("__arg{}", index),
                };
                typed.attrs.clear();
                *typed.pat = parse_quote!(#ident);
                let mut ty = (*typed.ty).clone();
                fresh.visit_type_mut(&mut ty);
                boxed_inputs.push(parse_quote!(#ident: #ty));
                call_args.push(quote!(#ident));
            }
        }
    }

    let original_lifetimes: Vec<&Lifetime> =
        sig.generics.lifetimes().map(|lt| &lt.lifetime).collect();
    let fresh_lifetimes = &fresh.names;
    let lifetime_params = &sig.generics.params;
    let where_predicates = sig
        .generics
        .where_clause
        .iter()
        .flat_map(|w| w.predicates.iter());
    let self_bound = is_method.then(|| quote!(Self: #boxed_lifetime,));
    let send = args.send.then(|| quote!(+ ::core::marker::Send));

    // Attributes: the interface (docs, `#[must_use]`, anything unknown) stays
    // on the shell; `#[instrument]` goes with the body; lint levels go on the
    // body as written and on the other two as `allow`.
    let mut shell_attrs: Vec<Attribute> = Vec::new();
    let mut body_attrs: Vec<Attribute> = Vec::new();
    let mut lint_allows: Vec<Attribute> = Vec::new();
    for attr in attrs {
        let path = attr.path();
        let last = path.segments.last().map(|s| s.ident.to_string());
        match last.as_deref() {
            Some("instrument") => body_attrs.push(attr),
            Some("allow" | "expect" | "warn" | "deny" | "forbid") if path.segments.len() == 1 => {
                if let Meta::List(list) = &attr.meta {
                    let lints = &list.tokens;
                    lint_allows.push(parse_quote!(#[allow(#lints)]));
                }
                body_attrs.push(attr);
            }
            _ => shell_attrs.push(attr),
        }
    }

    let callee = |name: &syn::Ident| {
        if is_method {
            quote!(Self::#name)
        } else {
            quote!(#name)
        }
    };
    let call_boxed = callee(&boxed_name);
    let call_impl = callee(&impl_name);

    let mut impl_sig = sig.clone();
    impl_sig.ident = impl_name.clone();

    Ok(quote! {
        #(#shell_attrs)*
        #(#lint_allows)*
        #vis #shell_sig {
            #call_boxed(#(#call_args),*).await
        }

        #[doc(hidden)]
        #[inline(never)]
        #[allow(
            clippy::type_complexity,
            clippy::needless_lifetimes,
            clippy::extra_unused_lifetimes
        )]
        #(#lint_allows)*
        fn #boxed_name<#boxed_lifetime, #(#fresh_lifetimes,)* #lifetime_params>(
            #(#boxed_inputs),*
        ) -> ::core::pin::Pin<
            ::std::boxed::Box<
                dyn ::core::future::Future<Output = #output> #send + #boxed_lifetime
            >
        >
        where
            #(#fresh_lifetimes: #boxed_lifetime,)*
            #(#original_lifetimes: #boxed_lifetime,)*
            #self_bound
            #(#where_predicates,)*
        {
            ::std::boxed::Box::pin(#call_impl(#(#call_args),*))
        }

        #[doc(hidden)]
        #(#body_attrs)*
        #impl_sig #block
    })
}

/// Names each elided lifetime (`&T`, `'_`) `'__boxed_l0`, `'__boxed_l1`, ….
/// Leaves fn-pointer types and `Fn(…)` bounds alone: their elided lifetimes
/// are higher-ranked, not the caller's.
#[derive(Default)]
struct FreshLifetimes {
    names: Vec<Lifetime>,
}

impl FreshLifetimes {
    fn next(&mut self) -> Lifetime {
        let lifetime = Lifetime::new(
            &format!("'__boxed_l{}", self.names.len()),
            Span::call_site(),
        );
        self.names.push(lifetime.clone());
        lifetime
    }
}

impl VisitMut for FreshLifetimes {
    fn visit_type_reference_mut(&mut self, reference: &mut syn::TypeReference) {
        if reference.lifetime.is_none() {
            reference.lifetime = Some(self.next());
        }
        visit_mut::visit_type_reference_mut(self, reference);
    }

    fn visit_lifetime_mut(&mut self, lifetime: &mut Lifetime) {
        if lifetime.ident == "_" {
            *lifetime = self.next();
        }
    }

    fn visit_type_bare_fn_mut(&mut self, _: &mut syn::TypeBareFn) {}

    fn visit_parenthesized_generic_arguments_mut(
        &mut self,
        _: &mut syn::ParenthesizedGenericArguments,
    ) {
    }
}

fn has_impl_trait(ty: &Type) -> bool {
    struct Finder(bool);
    impl<'ast> Visit<'ast> for Finder {
        fn visit_type_impl_trait(&mut self, _: &'ast syn::TypeImplTrait) {
            self.0 = true;
        }
    }
    let mut finder = Finder(false);
    finder.visit_type(ty);
    finder.0
}

fn has_elided_lifetime(ty: &Type) -> bool {
    struct Finder(bool);
    impl<'ast> Visit<'ast> for Finder {
        fn visit_type_reference(&mut self, reference: &'ast syn::TypeReference) {
            if reference.lifetime.is_none() {
                self.0 = true;
            }
            visit::visit_type_reference(self, reference);
        }
        fn visit_lifetime(&mut self, lifetime: &'ast Lifetime) {
            if lifetime.ident == "_" {
                self.0 = true;
            }
        }
        fn visit_type_bare_fn(&mut self, _: &'ast syn::TypeBareFn) {}
        fn visit_parenthesized_generic_arguments(
            &mut self,
            _: &'ast syn::ParenthesizedGenericArguments,
        ) {
        }
    }
    let mut finder = Finder(false);
    finder.visit_type(ty);
    finder.0
}
