use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};

mod locale_files;
pub(crate) use locale_files::LANGUAGES;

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

pub(crate) fn component_locale() -> &'static str {
    match catalogs().tag {
        "zh-Hans" => "zh-CN",
        "zh-Hant" => "zh-TW",
        tag => tag,
    }
}

type Bundle = FluentBundle<FluentResource>;

fn load_bundle(locales: &Path, tag: &str) -> Bundle {
    let mut bundle = Bundle::new_concurrent(vec![tag.parse().expect("valid bundled language tag")]);
    // All supported UI languages are LTR. Keep interpolated paths, fingerprints and diagnostics verbatim.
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
    tag: &'static str,
    english: Bundle,
    selected: Option<Bundle>,
}

impl Catalogs {
    fn load(locales: &Path, tag: &'static str) -> Self {
        Self {
            tag,
            english: load_bundle(locales, "en"),
            selected: (tag != "en").then(|| load_bundle(locales, tag)),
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

static CATALOGS: OnceLock<Catalogs> = OnceLock::new();

pub(crate) fn init(language: Option<&'static str>) {
    let tag = language.unwrap_or_else(iterm_files::ui_locale);
    CATALOGS.get_or_init(|| Catalogs::load(&locales_dir(), tag));
    iterm_files::set_file_localizer(tr_args);
}

fn catalogs() -> &'static Catalogs {
    #[cfg(test)]
    CATALOGS.get_or_init(|| Catalogs::load(&locales_dir(), "en"));
    CATALOGS.get().expect("UI language initialized at startup")
}

pub(crate) fn tr(id: &str) -> String {
    catalogs().format(id, None)
}

pub(crate) fn tr_args(id: &str, args: &[(&str, &str)]) -> String {
    catalogs().format(id, Some(&FluentArgs::from_iter(args.iter().copied())))
}

pub(crate) fn tr_count(id: &str, count: u64, args: &[(&str, &str)]) -> String {
    let mut args = FluentArgs::from_iter(args.iter().copied());
    args.set("count", count);
    catalogs().format(id, Some(&args))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let catalogs = Catalogs::load(&packaged_locales(&executable), "zh-Hans");
        let args = FluentArgs::from_iter([("path", "/资料/{a}.txt")]);
        assert_eq!(catalogs.format("open", Some(&args)), "Open /资料/{a}.txt");
        assert_eq!(catalogs.format("close", None), "关闭");
    }

    #[test]
    fn upload_counts_and_filenames_are_formatted_in_the_selected_language() {
        let locales = locales_dir();
        let english = Catalogs::load(&locales, "en");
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

        let chinese = Catalogs::load(&locales, "zh-Hans");
        assert_eq!(
            chinese.format("files-uploaded", Some(&args)),
            "已上传 资料/{a}.bin（2 字节）。"
        );
    }
}
