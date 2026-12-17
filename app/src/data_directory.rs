use std::io;
use std::path::{Path, PathBuf};

pub fn database_path(directory: &Path, configured: Option<&str>) -> PathBuf {
    database_path_with(directory, configured, |name| std::env::var(name).ok())
}

fn database_path_with(
    directory: &Path,
    configured: Option<&str>,
    variable: impl Fn(&str) -> Option<String>,
) -> PathBuf {
    let Some(path) = configured.map(str::trim).filter(|path| !path.is_empty()) else {
        return directory.join("history.sqlite3");
    };
    let mut expanded = String::new();
    let mut remaining = path;
    while let Some((prefix, after_percent)) = remaining.split_once('%') {
        expanded.push_str(prefix);
        if let Some((name, rest)) = after_percent.split_once('%') {
            if let Some(value) = (!name.is_empty()).then(|| variable(name)).flatten() {
                expanded.push_str(&value);
            } else {
                expanded.push('%');
                expanded.push_str(name);
                expanded.push('%');
            }
            remaining = rest;
        } else {
            expanded.push('%');
            remaining = after_percent;
            break;
        }
    }
    expanded.push_str(remaining);
    directory.join(expanded)
}

pub fn resolve(
    exe: &Path,
    local_app_data: impl FnOnce() -> Option<PathBuf>,
) -> io::Result<(PathBuf, bool)> {
    let directory = exe
        .parent()
        .ok_or_else(|| io::Error::other("Could not locate the Ditto executable folder"))?;
    match directory.join("portable").metadata() {
        Ok(marker) if marker.is_file() => return Ok((directory.to_path_buf(), true)),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let local = local_app_data().ok_or_else(|| io::Error::other("LOCALAPPDATA is not set"))?;
    Ok((local.join("DittoRust"), false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_paths_expand_windows_variables_and_default_when_blank() {
        let directory = Path::new("data");
        for configured in [None, Some(""), Some("   ")] {
            assert_eq!(
                database_path_with(directory, configured, |_| None),
                directory.join("history.sqlite3")
            );
        }
        let path =
            database_path_with(
                directory,
                Some(r"%LocalAppData%\%DB%\history.db"),
                |key| match key {
                    "LocalAppData" => Some(r"C:\User Data".into()),
                    "DB" => Some("Ditto".into()),
                    _ => None,
                },
            );
        assert_eq!(path, Path::new(r"C:\User Data\Ditto\history.db"));
        assert_eq!(
            database_path_with(directory, Some("unknown%MISSING%-100%"), |_| None),
            directory.join("unknown%MISSING%-100%")
        );
    }

    #[test]
    fn portable_marker_uses_executable_folder_without_appdata() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        std::fs::write(folder.path().join("portable"), b"")?;
        assert_eq!(
            resolve(&folder.path().join("ditto.exe"), || panic!(
                "consulted AppData"
            ))?,
            (folder.path().to_path_buf(), true)
        );
        Ok(())
    }

    #[test]
    fn only_a_marker_file_enables_portable_mode() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let local = folder.path().join("Local AppData");
        let exe = folder.path().join("ditto.exe");
        std::fs::write(folder.path().join("Ditto.Settings"), b"")?;
        for directory_marker in [false, true] {
            if directory_marker {
                std::fs::create_dir(folder.path().join("portable"))?;
            }
            assert_eq!(
                resolve(&exe, || Some(local.clone()))?,
                (local.join("DittoRust"), false)
            );
        }
        Ok(())
    }
}
