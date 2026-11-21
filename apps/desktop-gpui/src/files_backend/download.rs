use std::{
    io,
    path::{Path, PathBuf},
};

use iterm_core::sftp;
use tempfile::{NamedTempFile, TempPath};

use super::{FilesBackend, operation_error};
use crate::i18n::tr_args;

impl FilesBackend {
    #[cfg(test)]
    pub async fn download(
        &self,
        remote: String,
        directory: PathBuf,
    ) -> Result<(u64, PathBuf), String> {
        let name = remote.rsplit('/').next().unwrap_or_default().to_owned();
        let (_control, paused) = tokio::sync::watch::channel(false);
        self.download_with_progress(remote, name, directory, |_, _| {}, paused)
            .await
    }

    pub async fn download_with_progress(
        &self,
        remote: String,
        name: String,
        directory: PathBuf,
        progress: impl FnMut(u64, Option<u64>) + Send,
        paused: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(u64, PathBuf), String> {
        self.while_connected(async {
            let name = portable_filename(&name);
            let save_error = |error: io::Error| {
                tr_args(
                    "files-save-download-error",
                    &[
                        ("path", &directory.to_string_lossy()),
                        ("error", &error.to_string()),
                    ],
                )
            };
            tokio::fs::create_dir_all(&directory)
                .await
                .map_err(save_error)?;
            let (file, temporary) = NamedTempFile::new_in(&directory)
                .map_err(save_error)?
                .into_parts();
            let channel = self.open_channel().await?;
            let bytes = sftp::download_to_file_with_pause(
                &channel,
                remote,
                tokio::fs::File::from_std(file),
                progress,
                paused,
            )
            .await
            .map_err(|e| operation_error("files-download-failed", e))?;
            let path = save_download(temporary, &directory, name).map_err(save_error)?;
            Ok((bytes, path))
        })
        .await
    }
}

// Publish only a completed download. The exclusive rename decides collisions
// even when two windows download the same remote filename at the same time.
fn save_download(mut temporary: TempPath, directory: &Path, name: &str) -> io::Result<PathBuf> {
    let mut destination = directory.join(name);
    let mut copy = 1u64;
    loop {
        match temporary.persist_noclobber(&destination) {
            Ok(()) => return Ok(destination),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                temporary = error.path;
                destination = directory.join(numbered_filename(name, copy));
                copy += 1;
            }
            Err(error) => return Err(error.error),
        }
    }
}

fn numbered_filename(name: &str, copy: u64) -> String {
    let dot = name.rfind('.').filter(|&dot| dot > 0).unwrap_or(name.len());
    let (stem, extension) = name.split_at(dot);
    let suffix = format!(" ({copy}){extension}");
    if suffix.len() >= 255 {
        return format!("download ({copy})");
    }
    let limit = stem.floor_char_boundary(255 - suffix.len());
    format!("{}{suffix}", &stem[..limit])
}

// Remote names must remain a single, portable local filename.
fn portable_filename(name: &str) -> &str {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let numbered_device = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if name.is_empty()
        || name.len() > 255
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(char::is_control)
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || numbered_device
    {
        "download"
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_copies_fit_even_at_the_filename_length_limit() {
        assert_eq!(numbered_filename(".env", 1), ".env (1)");
        let stem = "界".repeat(83);
        let numbered = numbered_filename(&format!("{stem}.txt"), 1);
        assert_eq!(numbered, format!("{} (1).txt", "界".repeat(82)));
        assert_eq!(
            numbered_filename(&format!("a.{}", "z".repeat(253)), 1),
            "download (1)"
        );
    }

    #[test]
    fn download_name_is_a_portable_basename() {
        for valid in ["hello.bin", "报告 1.txt", ".hidden", "console", "com10.txt"] {
            assert_eq!(portable_filename(valid), valid);
        }
        for invalid in [
            "",
            ".",
            "..",
            "a/b",
            r"a\b",
            "report:",
            "a\nfile",
            "a*b",
            "a?b",
            "ab.",
            "ab ",
            "Nul",
            "cOn .txt",
            "COM1.log",
            "Lpt².txt",
            "CONOUT$",
        ] {
            assert_eq!(portable_filename(invalid), "download", "{invalid:?}");
        }
    }
}
