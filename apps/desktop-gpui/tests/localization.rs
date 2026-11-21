use std::collections::{BTreeMap, BTreeSet};

use fluent_bundle::{FluentArgs, FluentBundle, FluentResource};
use fluent_syntax::ast::{Entry, Expression, InlineExpression, Pattern, PatternElement};

const ENGLISH: &str = concat!(
    include_str!("../locales/en/connection.ftl"),
    "\n",
    include_str!("../locales/en/files.ftl"),
    "\n",
    include_str!("../locales/en/transfers-backend.ftl"),
    "\n",
    include_str!("../locales/en/main.ftl")
);
const CHINESE: &str = concat!(
    include_str!("../locales/zh-Hans/connection.ftl"),
    "\n",
    include_str!("../locales/zh-Hans/files.ftl"),
    "\n",
    include_str!("../locales/zh-Hans/transfers-backend.ftl"),
    "\n",
    include_str!("../locales/zh-Hans/main.ftl")
);

fn bundle(locale: &str, source: &'static str) -> FluentBundle<FluentResource> {
    let mut bundle = FluentBundle::new(vec![locale.parse().unwrap()]);
    bundle.set_use_isolating(false);
    bundle
        .add_resource(FluentResource::try_new(source.to_owned()).unwrap())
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

#[test]
fn desktop_translations_preserve_all_message_ids_and_arguments() {
    assert_eq!(message_arguments(ENGLISH), message_arguments(CHINESE));
}

#[test]
fn transfer_messages_preserve_filenames_and_format_byte_counts() {
    let name = "资料 {草稿}.txt";
    for (locale, source, count, bytes) in [
        ("en", ENGLISH, 1, "1 byte)"),
        ("en", ENGLISH, 2, "2 bytes)"),
        ("zh-Hans", CHINESE, 1, "1 字节"),
        ("zh-Hans", CHINESE, 2, "2 字节"),
    ] {
        let messages = bundle(locale, source);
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
    let desktop = bundle("en", ENGLISH);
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
