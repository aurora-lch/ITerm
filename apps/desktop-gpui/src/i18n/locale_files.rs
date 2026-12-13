pub const CATALOG_FILES: [&str; 4] = [
    "main.ftl",
    "connection.ftl",
    "files.ftl",
    "transfers-backend.ftl",
];

// Keep language names recognizable even when the current UI language is unfamiliar.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("de", "Deutsch"),
    ("en", "English"),
    ("es", "Español"),
    ("fr", "Français"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("zh-Hans", "简体中文"),
    ("zh-Hant", "繁體中文"),
];
