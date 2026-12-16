//! The app mark keeps its own colors. Interface icons are monochrome masks
//! tinted by the containing GPUI component, including its disabled state.
use gpui_kit::{Image, ImageFormat, Img, component::Icon, img};
use std::sync::{Arc, LazyLock};

pub(crate) fn logo() -> Img {
    static MARK: LazyLock<Arc<Image>> = LazyLock::new(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../assets/app-icon/ITerm.png").to_vec(),
        ))
    });
    img(MARK.clone())
}

macro_rules! glyphs {
    ($($name:ident => $file:literal),+ $(,)?) => {
        #[derive(Clone, Copy)]
        pub(crate) enum Glyph { $($name),+ }

        impl Glyph {
            pub(crate) fn asset_name(self) -> &'static str {
                match self { $(Self::$name => concat!("iterm/", $file, ".svg")),+ }
            }
        }

        impl From<Glyph> for Icon {
            fn from(glyph: Glyph) -> Self {
                let svg: &[u8] = match glyph {
                    $(Glyph::$name => include_bytes!(concat!("../assets/icons/", $file, ".svg"))),+
                };
                Icon::default().data(svg)
            }
        }
    }
}

glyphs! {
    Box => "box", Cloud => "cloud", Database => "database", Drive => "drive", Globe => "globe",
    Archive => "archive", ArrowUp => "up", ArrowDown => "arrowDown", Check => "check", ChevronRight => "right",
    ClipboardPaste => "paste", Close => "close", Code => "code", Copy => "copy",
    Desktop => "desktop", Expand => "expand", Download => "download", File => "file", Folder => "folder",
    FolderPlus => "newFolder", Info => "alert", Key => "key", ListMinus => "remove",
    Lock => "lock", ArrowLeft => "back", ArrowRight => "arrow", ChevronDown => "down", Pause => "pause", Pencil => "edit",
    Plus => "plus", RefreshCw => "refresh", Scissors => "cut",
    Search => "search", Server => "server", Settings => "settings", Sftp => "sftp",
    ShieldCheck => "shield", Sidebar => "sidebar", Split => "split", Stack => "stack",
    More => "more", Terminal => "ssh", Text => "text", Transfer => "transfer",
    Trash => "trash", Upload => "upload",
}

impl Glyph {
    /// Use the same role icon in the picker and quick list without adding
    /// presentation metadata to the saved connection format.
    pub(crate) fn for_profile(name: &str) -> Self {
        name.split(|c: char| !c.is_alphanumeric())
            .find_map(|part| match part.to_ascii_lowercase().as_str() {
                "db" | "database" | "mysql" | "postgres" | "数据库" => Some(Self::Database),
                "nas" | "storage" | "存储" => Some(Self::Drive),
                "build" | "builder" | "ci" | "构建" => Some(Self::Box),
                "cloud" | "云" => Some(Self::Cloud),
                "edge" | "gateway" | "网关" => Some(Self::Globe),
                _ => None,
            })
            .unwrap_or(Self::Server)
    }
}
