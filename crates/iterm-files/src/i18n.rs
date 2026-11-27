// The GPUI host supplies its packaged catalog. Static-library clients use the same
// entries embedded in the binary, including when launched inside an iOS sandbox.
use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};
use std::sync::{LazyLock, OnceLock};
type Localizer = fn(&str, &[(&str, &str)]) -> String;
static HOST: OnceLock<Localizer> = OnceLock::new();

pub fn set_file_localizer(format: Localizer) {
    let _ = HOST.set(format);
}

macro_rules! catalogs {
    ($lang:literal) => {{
        [
            include_str!(concat!(
                "../../../apps/desktop-gpui/locales/",
                $lang,
                "/main.ftl"
            )),
            include_str!(concat!(
                "../../../apps/desktop-gpui/locales/",
                $lang,
                "/files.ftl"
            )),
            include_str!(concat!(
                "../../../apps/desktop-gpui/locales/",
                $lang,
                "/transfers-backend.ftl"
            )),
        ]
    }};
}

static BUNDLE: LazyLock<FluentBundle<FluentResource>> = LazyLock::new(|| {
    let chinese = !cfg!(test)
        && sys_locale::get_locales()
            .find_map(|locale| {
                let tag = locale.to_lowercase().replace('_', "-");
                let chinese = tag == "zh"
                    || tag.starts_with("zh-hans")
                    || tag.starts_with("zh-cn")
                    || tag.starts_with("zh-sg");
                (chinese || tag.starts_with("en")).then_some(chinese)
            })
            .unwrap_or(false);
    let (tag, catalogs) = if chinese {
        ("zh-Hans", catalogs!("zh-Hans"))
    } else {
        ("en", catalogs!("en"))
    };
    let mut bundle = FluentBundle::new_concurrent(vec![tag.parse().unwrap()]);
    bundle.set_use_isolating(false);
    for catalog in catalogs {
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
