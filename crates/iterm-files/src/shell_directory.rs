/// Extract an SFTP path from the rendered line at the shell cursor.
pub fn directory_from_prompt(line: &str) -> Option<String> {
    let prompt = line.trim_end_matches(' ').strip_suffix(['$', '#', '%'])?;
    // Reject a command line whose last argument happens to end in a prompt marker.
    if ["$ ", "# ", "% "]
        .iter()
        .any(|marker| prompt.contains(marker))
    {
        return None;
    }
    directory_from_shell_title(prompt)
}

/// Debian and Ubuntu Bash prompts publish "user@host: cwd" as the xterm title.
/// Only use its path. The SSH session already identifies the SFTP endpoint.
pub fn directory_from_shell_title(title: &str) -> Option<String> {
    let (identity, directory) = title.split_once(':')?;
    let (user, host) = identity.split_once('@')?;
    let valid_name = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    if !valid_name(user) || !valid_name(host) {
        return None;
    }
    let directory = directory.trim_start_matches(' ');
    if directory.is_empty()
        || directory.len() > 16 * 1024
        || directory.chars().any(char::is_control)
        || directory
            .split('/')
            .any(|part| matches!(part, "." | ".." | "..." | "…"))
    {
        return None;
    }
    if directory == "~" {
        return Some(".".into());
    }
    if let Some(relative) = directory.strip_prefix("~/") {
        return Some(format!("./{relative}"));
    }
    directory.starts_with('/').then(|| directory.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_directories_preserve_path_text_and_resolve_home_relative_paths() {
        assert_eq!(
            directory_from_prompt("alice@host:~/日志  files$ ").as_deref(),
            Some("./日志  files")
        );
        assert_eq!(directory_from_prompt("root@host:/# ").as_deref(), Some("/"));
        assert_eq!(
            directory_from_shell_title("alice@host: ~").as_deref(),
            Some(".")
        );
        assert_eq!(
            directory_from_shell_title("alice@host: /tmp/a:b").as_deref(),
            Some("/tmp/a:b")
        );
    }

    #[test]
    fn shell_directories_reject_commands_and_ambiguous_paths() {
        for line in [
            "alice@host:~$ echo /tmp$",
            "alice@host:~$ cd /tmp",
            "alice@host:…/src$",
            "alice@host:~/.../src$",
            "alice@host:relative%",
            "output from server$",
        ] {
            assert_eq!(directory_from_prompt(line), None, "{line:?}");
        }
    }
}
