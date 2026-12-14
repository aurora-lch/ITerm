// The GPUI host supplies its packaged catalog. Static-library clients use the same
// entries embedded in the binary, including when launched inside an iOS sandbox.
use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};
use std::sync::{LazyLock, OnceLock};
use unic_langid::LanguageIdentifier;

type Localizer = fn(&str, &[(&str, &str)]) -> String;
static HOST: OnceLock<Localizer> = OnceLock::new();

pub fn set_file_localizer(format: Localizer) {
    let _ = HOST.set(format);
}

struct Locale {
    tag: &'static str,
    script: &'static str,
    catalogs: [&'static str; 3],
}

macro_rules! locale {
    ($tag:literal, $script:literal) => {
        Locale {
            tag: $tag,
            script: $script,
            catalogs: [
                include_str!(concat!(
                    "../../../apps/desktop-gpui/locales/",
                    $tag,
                    "/main.ftl"
                )),
                include_str!(concat!(
                    "../../../apps/desktop-gpui/locales/",
                    $tag,
                    "/files.ftl"
                )),
                include_str!(concat!(
                    "../../../apps/desktop-gpui/locales/",
                    $tag,
                    "/transfers-backend.ftl"
                )),
            ],
        }
    };
}

const ENGLISH: Locale = locale!("en", "Latn");
const LOCALES: &[Locale] = &[
    ENGLISH,
    locale!("de", "Latn"),
    locale!("es", "Latn"),
    locale!("fr", "Latn"),
    locale!("ja", "Jpan"),
    locale!("ko", "Kore"),
    locale!("zh-Hans", "Hans"),
    locale!("zh-Hant", "Hant"),
];

fn preferred_locale(preferences: impl IntoIterator<Item = impl AsRef<str>>) -> &'static Locale {
    preferences
        .into_iter()
        .find_map(|tag| {
            // Unicode and private-use extensions do not affect the UI language or script.
            let subtags: Vec<_> = tag
                .as_ref()
                .split(['-', '_'])
                .take_while(|s| s.len() != 1)
                .collect();
            let mut id: LanguageIdentifier = subtags.join("-").parse().ok()?;
            let language = id.language;
            id.maximize();
            let script = id.script?;
            LOCALES.iter().find(|locale| {
                locale.tag.split('-').next() == Some(language.as_str())
                    && locale.script == script.as_str()
            })
        })
        .unwrap_or(&ENGLISH)
}

static SYSTEM_LOCALE: LazyLock<&Locale> = LazyLock::new(|| {
    if cfg!(test) {
        &ENGLISH
    } else {
        preferred_locale(sys_locale::get_locales())
    }
});

/// Language tags for the catalogs embedded in the file backend.
pub fn supported_locales() -> impl Iterator<Item = &'static str> {
    LOCALES.iter().map(|locale| locale.tag)
}

/// The app catalog matching the system's preferred UI languages.
pub fn ui_locale() -> &'static str {
    SYSTEM_LOCALE.tag
}

static BUNDLE: LazyLock<FluentBundle<FluentResource>> = LazyLock::new(|| {
    let locale = *SYSTEM_LOCALE;
    let mut bundle = FluentBundle::new_concurrent(vec![locale.tag.parse().unwrap()]);
    bundle.set_use_isolating(false);
    for catalog in locale.catalogs {
        bundle
            .add_resource(FluentResource::try_new(catalog.to_owned()).expect("valid file catalog"))
            .unwrap();
    }
    bundle
});

pub(crate) fn tr(id: &str) -> String {
    tr_args(id, &[])
}

pub(crate) fn tr_args(id: &str, args: &[(&str, &str)]) -> String {
    if let Some(format) = HOST.get() {
        return format(id, args);
    }
    let Some(pattern) = BUNDLE.get_message(id).and_then(|message| message.value()) else {
        return id.to_owned();
    };
    BUNDLE
        .format_pattern(
            pattern,
            Some(&FluentArgs::from_iter(args.iter().copied())),
            &mut Vec::new(),
        )
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_first_supported_language_and_script() {
        for (preferences, expected) in [
            (vec!["fr-CA", "zh-CN", "en-GB"], "fr"),
            (vec!["it-IT", "es-419"], "es"),
            (vec!["de_AT"], "de"),
            (vec!["ja-JP"], "ja"),
            (vec!["ko-KR"], "ko"),
            (vec!["zh"], "zh-Hans"),
            (vec!["zh-SG"], "zh-Hans"),
            (vec!["zh-Hans-TW"], "zh-Hans"),
            (vec!["zh-CN-u-nu-latn"], "zh-Hans"),
            (vec!["zh-Hant-CN"], "zh-Hant"),
            (vec!["zh_TW", "zh-Hans"], "zh-Hant"),
            (vec!["zh-HK"], "zh-Hant"),
            (vec!["zh-MO"], "zh-Hant"),
            (vec!["en-AU", "zh-CN"], "en"),
            (vec!["en-Shaw", "ja-Latn", "zh-CN"], "zh-Hans"),
            (vec!["unknown!", "it"], "en"),
            (vec![], "en"),
        ] {
            assert_eq!(
                preferred_locale(&preferences).tag,
                expected,
                "{preferences:?}"
            );
        }
    }
}
