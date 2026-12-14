use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use fluent_bundle::{FluentArgs, FluentBundle, FluentResource};
use fluent_syntax::ast::{Entry, Expression, InlineExpression, Pattern, PatternElement};

#[path = "../src/i18n/locale_files.rs"]
mod locale_files;

fn source(locale: &str) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("locales")
        .join(locale);
    locale_files::CATALOG_FILES
        .map(|name| {
            let path = dir.join(name);
            fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        })
        .join("\n")
}

fn bundle(locale: &str) -> FluentBundle<FluentResource> {
    let mut bundle = FluentBundle::new(vec![locale.parse().unwrap()]);
    bundle.set_use_isolating(false);
    bundle
        .add_resource(FluentResource::try_new(source(locale)).unwrap())
        .unwrap();
    bundle
}

fn pattern_arguments<'a>(pattern: &Pattern<&'a str>, names: &mut BTreeSet<&'a str>) {
    for element in &pattern.elements {
        if let PatternElement::Placeable { expression } = element {
            expression_arguments(expression, names);
        }
    }
}

fn expression_arguments<'a>(expression: &Expression<&'a str>, names: &mut BTreeSet<&'a str>) {
    match expression {
        Expression::Inline(inline) => inline_arguments(inline, names),
        Expression::Select { selector, variants } => {
            inline_arguments(selector, names);
            for variant in variants {
                pattern_arguments(&variant.value, names);
            }
        }
    }
}

fn inline_arguments<'a>(inline: &InlineExpression<&'a str>, names: &mut BTreeSet<&'a str>) {
    match inline {
        InlineExpression::VariableReference { id } => {
            names.insert(id.name);
        }
        InlineExpression::Placeable { expression } => expression_arguments(expression, names),
        InlineExpression::FunctionReference { arguments, .. }
        | InlineExpression::TermReference {
            arguments: Some(arguments),
            ..
        } => {
            for arg in arguments
                .positional
                .iter()
                .chain(arguments.named.iter().map(|arg| &arg.value))
            {
                inline_arguments(arg, names);
            }
        }
        _ => {}
    }
}

fn message_arguments(source: &str) -> BTreeMap<&str, BTreeSet<&str>> {
    let resource = fluent_syntax::parser::parse(source).unwrap();
    let mut messages = BTreeMap::new();
    for entry in resource.body {
        let Entry::Message(message) = entry else {
            continue;
        };
        let id = message.id.name;
        let mut names = BTreeSet::new();
        pattern_arguments(
            &message.value.expect("UI message needs a value"),
            &mut names,
        );
        assert!(
            messages.insert(id, names).is_none(),
            "Duplicate message {id}"
        );
    }
    messages
}

fn desktop_locales() -> BTreeSet<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
    fs::read_dir(dir)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect()
}

#[test]
fn language_picker_offers_every_desktop_catalog_once() {
    let tags: BTreeSet<_> = locale_files::LANGUAGES
        .iter()
        .map(|&(tag, name)| {
            assert!(!name.trim().is_empty(), "Missing language name for {tag}");
            tag.to_owned()
        })
        .collect();
    assert_eq!(tags.len(), locale_files::LANGUAGES.len());
    assert_eq!(tags, desktop_locales());
    let embedded: BTreeSet<_> = iterm_files::supported_locales()
        .map(str::to_owned)
        .collect();
    assert_eq!(tags, embedded);
}

#[test]
fn desktop_translations_preserve_all_message_ids_and_arguments() {
    let english = source("en");
    let expected = message_arguments(&english);
    for locale in desktop_locales() {
        assert_eq!(message_arguments(&source(&locale)), expected, "{locale}");
    }
}

#[test]
fn transfer_messages_preserve_filenames_and_format_byte_counts() {
    let name = "资料 {草稿}.txt";
    for (locale, count, bytes) in [
        ("en", 1, "1 byte)"),
        ("en", 2, "2 bytes)"),
        ("zh-Hans", 1, "1 字节"),
        ("zh-Hans", 2, "2 字节"),
        ("zh-Hant", 2, "2 位元組"),
        ("de", 2, "2 Byte)"),
        ("es", 1, "1 byte)"),
        ("es", 2, "2 bytes)"),
        ("fr", 0, "0 octet)"),
        ("fr", 1, "1 octet)"),
        ("fr", 2, "2 octets)"),
        ("ja", 2, "2 バイト"),
        ("ko", 2, "2바이트"),
    ] {
        let messages = bundle(locale);
        let mut args = FluentArgs::new();
        args.set("name", name);
        args.set("count", count);
        for id in ["files-uploaded", "files-downloaded"] {
            let pattern = messages.get_message(id).unwrap().value().unwrap();
            let mut errors = Vec::new();
            let text = messages.format_pattern(pattern, Some(&args), &mut errors);
            assert!(
                errors.is_empty() && text.contains(name) && text.contains(bytes),
                "{locale}/{id}: {text}"
            );
        }
    }
}

#[test]
fn desktop_supports_the_shared_ssh_messages() {
    let desktop = bundle("en");
    for key in [
        "connection-connect",
        "connection-connecting",
        "connection-host",
        "connection-port",
        "session-ended",
        "connection-fingerprint",
        "connection-username",
        "connection-password",
        "error-host-key",
        "error-host-key-help",
        "error-authentication",
        "error-timeout",
        "error-connection",
    ] {
        let pattern = desktop
            .get_message(key)
            .unwrap_or_else(|| panic!("Missing GPUI {key}"))
            .value()
            .unwrap();
        let mut errors = Vec::new();
        let text = desktop.format_pattern(pattern, None, &mut errors);
        assert!(
            errors.is_empty() && !text.trim().is_empty(),
            "Invalid GPUI {key}"
        );
    }
}
