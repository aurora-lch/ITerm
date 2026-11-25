use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};
use unic_langid::LanguageIdentifier;

mod locale_files;

fn packaged_locales(executable: &Path) -> PathBuf {
    let dir = executable
        .parent()
        .expect("executable has a parent directory");
    if cfg!(target_os = "macos") && dir.ends_with("Contents/MacOS") {
        return dir.with_file_name("Resources").join("locales");
    }
    dir.join("locales")
}

fn locales_dir() -> PathBuf {
    let packaged = packaged_locales(&env::current_exe().expect("locate ITerm executable"));
    // For an unpackaged cargo run or cargo test, Cargo supplies the source directory.
    if !packaged.is_dir()
        && env::var("CARGO_PKG_NAME").as_deref() == Ok(env!("CARGO_PKG_NAME"))
        && let Some(manifest) = env::var_os("CARGO_MANIFEST_DIR")
    {
        return PathBuf::from(manifest).join("locales");
    }
    packaged
}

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

fn load_bundle(locales: &Path, tag: &str) -> Bundle {
    let mut bundle = Bundle::new_concurrent(vec![tag.parse().expect("valid bundled language tag")]);
    // Both UI languages are LTR. Keep interpolated paths, fingerprints and diagnostics verbatim.
    bundle.set_use_isolating(false);
    let directory = locales.join(tag);
    for name in locale_files::CATALOG_FILES {
        let path = directory.join(name);
        if let Err(error) = add_file(&mut bundle, &path) {
            eprintln!("Could not load {}: {error}", path.display());
        }
    }
    bundle
}

fn add_file(bundle: &mut Bundle, path: &Path) -> io::Result<()> {
    let source = fs::read_to_string(path)?;
    let resource = FluentResource::try_new(source)
        .map_err(|(_, errors)| io::Error::new(io::ErrorKind::InvalidData, format!("{errors:?}")))?;
    bundle
        .add_resource(resource)
        .map_err(|errors| io::Error::new(io::ErrorKind::InvalidData, format!("{errors:?}")))
}

struct Catalogs {
    english: Bundle,
    selected: Option<Bundle>,
}

impl Catalogs {
    fn load(locales: &Path, language: Language) -> Self {
        Self {
            english: load_bundle(locales, "en"),
            selected: (language == Language::SimplifiedChinese)
                .then(|| load_bundle(locales, "zh-Hans")),
        }
    }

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

static CATALOGS: LazyLock<Catalogs> = LazyLock::new(|| Catalogs::load(&locales_dir(), *LANGUAGE));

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
        let app = tempfile::tempdir().unwrap();
        let (executable, locales) = if cfg!(target_os = "macos") {
            (
                app.path().join("ITerm.app/Contents/MacOS/desktop-gpui"),
                app.path().join("ITerm.app/Contents/Resources/locales"),
            )
        } else {
            (app.path().join("desktop-gpui"), app.path().join("locales"))
        };
        for tag in ["en", "zh-Hans"] {
            fs::create_dir_all(locales.join(tag)).unwrap();
        }
        fs::write(locales.join("en/files.ftl"), "open = Open { $path }").unwrap();
        fs::write(locales.join("zh-Hans/main.ftl"), "close = 关闭").unwrap();
        let catalogs = Catalogs::load(&packaged_locales(&executable), Language::SimplifiedChinese);
        let args = FluentArgs::from_iter([("path", "/资料/{a}.txt")]);
        assert_eq!(catalogs.format("open", Some(&args)), "Open /资料/{a}.txt");
        assert_eq!(catalogs.format("close", None), "关闭");
    }

    #[test]
    fn upload_counts_and_filenames_are_formatted_in_the_selected_language() {
        let locales = locales_dir();
        let english = Catalogs::load(&locales, Language::English);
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

        let chinese = Catalogs::load(&locales, Language::SimplifiedChinese);
        assert_eq!(
            chinese.format("files-uploaded", Some(&args)),
            "已上传 资料/{a}.bin（2 字节）。"
        );
    }
}
