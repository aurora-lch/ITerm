use std::sync::LazyLock;

use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};
use unic_langid::LanguageIdentifier;

const ENGLISH: &[&str] = &[
    include_str!("../locales/en/main.ftl"),
    include_str!("../locales/en/connection.ftl"),
    include_str!("../locales/en/files.ftl"),
    include_str!("../locales/en/transfers-backend.ftl"),
];
const SIMPLIFIED_CHINESE: &[&str] = &[
    include_str!("../locales/zh-Hans/main.ftl"),
    include_str!("../locales/zh-Hans/connection.ftl"),
    include_str!("../locales/zh-Hans/files.ftl"),
    include_str!("../locales/zh-Hans/transfers-backend.ftl"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Language {
    English,
    SimplifiedChinese,
}

impl Language {
    fn select(preferences: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        preferences
            .into_iter()
            .find_map(|tag| {
                // Unicode and private-use extensions do not affect the UI script.
                let subtags: Vec<_> = tag
                    .as_ref()
                    .split(['-', '_'])
                    .take_while(|s| s.len() != 1)
                    .collect();
                let mut locale: LanguageIdentifier = subtags.join("-").parse().ok()?;
                let language = locale.language;
                locale.maximize();
                match (language.as_str(), locale.script?.as_str()) {
                    ("en", "Latn") => Some(Self::English),
                    ("zh", "Hans") => Some(Self::SimplifiedChinese),
                    _ => None,
                }
            })
            .unwrap_or(Self::English)
    }
}

static LANGUAGE: LazyLock<Language> = LazyLock::new(|| {
    if cfg!(test) {
        Language::English
    } else {
        Language::select(sys_locale::get_locales())
    }
});

pub(crate) fn component_locale() -> &'static str {
    match *LANGUAGE {
        Language::English => "en",
        Language::SimplifiedChinese => "zh-CN",
    }
}

type Bundle = FluentBundle<FluentResource>;

fn bundle(tag: &str, sources: &[&str]) -> Bundle {
    let mut bundle = Bundle::new_concurrent(vec![tag.parse().expect("valid bundled language tag")]);
    // Both UI languages are LTR. Keep interpolated paths, fingerprints and diagnostics verbatim.
    bundle.set_use_isolating(false);
    for source in sources {
        let resource =
            FluentResource::try_new((*source).to_owned()).expect("valid Fluent resource");
        bundle
            .add_resource(resource)
            .expect("unique Fluent message IDs");
    }
    bundle
}

struct Catalogs {
    english: Bundle,
    selected: Option<Bundle>,
}

impl Catalogs {
    fn format(&self, id: &str, args: Option<&FluentArgs<'_>>) -> String {
        self.selected
            .iter()
            .chain([&self.english])
            .find_map(|bundle| {
                let pattern = bundle.get_message(id)?.value()?;
                let mut errors = Vec::new();
                let value = bundle.format_pattern(pattern, args, &mut errors);
                errors.is_empty().then(|| value.into_owned())
            })
            .unwrap_or_else(|| id.to_owned())
    }
}

static CATALOGS: LazyLock<Catalogs> = LazyLock::new(|| Catalogs {
    english: bundle("en", ENGLISH),
    selected: (*LANGUAGE == Language::SimplifiedChinese)
        .then(|| bundle("zh-Hans", SIMPLIFIED_CHINESE)),
});

pub(crate) fn tr(id: &str) -> String {
    CATALOGS.format(id, None)
}

pub(crate) fn tr_args(id: &str, args: &[(&str, &str)]) -> String {
    CATALOGS.format(id, Some(&FluentArgs::from_iter(args.iter().copied())))
}

pub(crate) fn tr_count(id: &str, count: u64, args: &[(&str, &str)]) -> String {
    let mut args = FluentArgs::from_iter(args.iter().copied());
    args.set("count", count);
    CATALOGS.format(id, Some(&args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_first_supported_language_and_script() {
        for (preferences, expected) in [
            (vec!["fr-FR", "zh-CN", "en-GB"], Language::SimplifiedChinese),
            (vec!["zh-SG"], Language::SimplifiedChinese),
            (vec!["zh-Hans-TW"], Language::SimplifiedChinese),
            (vec!["zh"], Language::SimplifiedChinese),
            (vec!["zh-CN-u-nu-latn"], Language::SimplifiedChinese),
            (
                vec!["zh-Hant-CN", "zh-TW", "zh-HK", "zh-MO"],
                Language::English,
            ),
            (vec!["zh-TW", "zh-Hans"], Language::SimplifiedChinese),
            (vec!["en-AU", "zh-CN"], Language::English),
            (vec!["en-Shaw", "zh-CN"], Language::SimplifiedChinese),
            (vec!["unknown!", "ja-JP"], Language::English),
            (vec![], Language::English),
        ] {
            assert_eq!(
                Language::select(preferences.iter().copied()),
                expected,
                "{preferences:?}"
            );
        }
    }

    #[test]
    fn missing_translation_uses_english_with_original_arguments() {
        let catalogs = Catalogs {
            english: bundle("en", &["open = Open { $path }"]),
            selected: Some(bundle("zh-Hans", &["close = 关闭"])),
        };
        let args = FluentArgs::from_iter([("path", "/资料/{a}.txt")]);
        assert_eq!(catalogs.format("open", Some(&args)), "Open /资料/{a}.txt");
        assert_eq!(catalogs.format("close", None), "关闭");
    }

    #[test]
    fn upload_counts_and_filenames_are_formatted_in_the_selected_language() {
        let english = Catalogs {
            english: bundle("en", ENGLISH),
            selected: None,
        };
        let mut args = FluentArgs::new();
        args.set("name", "资料/{a}.bin");
        args.set("count", 1);
        assert_eq!(
            english.format("files-uploaded", Some(&args)),
            "Uploaded 资料/{a}.bin (1 byte)."
        );
        args.set("count", 2);
        assert_eq!(
            english.format("files-uploaded", Some(&args)),
            "Uploaded 资料/{a}.bin (2 bytes)."
        );

        let chinese = Catalogs {
            selected: Some(bundle("zh-Hans", SIMPLIFIED_CHINESE)),
            ..english
        };
        assert_eq!(
            chinese.format("files-uploaded", Some(&args)),
            "已上传 资料/{a}.bin（2 字节）。"
        );
    }
}
